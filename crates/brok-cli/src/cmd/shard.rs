//! `brok shard`

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use brok_core::activity::ActivityLog;
use brok_core::config::{LlmConfig, shard_role};
use brok_core::resources::ShardSandbox;
use brok_sdk::{ShardManifest, Topic};
use brok_shard::consent::{ConsentDecision, ConsentRequest};
use brok_shard::os_sandbox::{self as sandbox, Support};
use brok_shard::{AutoApprove, Consent, InstallMethod, InstallOptions, InstallSource, Registry, SYSTEM_AGENT};
use brok_skills::check;
use console::style;
use semver::Version;
use serde_json::json;

use crate::ui;

use super::{shard_hub, shard_template};

/// `brok shard` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Create a new shard project (from brok-shard-template, or skills only).
    New {
        /// Shard name (lowercase, digits and dashes).
        name: String,
        /// A skill shard: only `shard.json` and `skills/`, no code to build.
        #[arg(long, conflicts_with_all = ["template", "contexts_only"])]
        skills_only: bool,
        /// A contexts shard: only `shard.json` and one Pocket Context in `contexts/`, nothing to build (ADR 0045).
        #[arg(long, conflicts_with = "template")]
        contexts_only: bool,
        /// Template to start from (see `brok shard templates`). Default: `rust`, cloned from brok-shard-template.
        #[arg(long)]
        template: Option<String>,
        /// Topic pattern the shard subscribes to (repeatable; embedded Rust templates; default `file:changed`).
        #[arg(long = "subscribe", value_name = "PATTERN")]
        subscribes: Vec<String>,
        /// Topic the shard publishes, with a typed payload (repeatable; embedded Rust templates).
        #[arg(long = "publish", value_name = "TOPIC")]
        publishes: Vec<String>,
        /// Least-privilege grants for `rust-minimal`, each named on purpose (none by default).
        #[command(flatten)]
        grants: shard_template::Grants,
        /// Print the files an embedded template would write, and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Directory to create (default: ./<name>).
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// One line saying what the shard does (asked in a terminal when left out).
        #[arg(long)]
        description: Option<String>,
        /// Print the result, with the checks, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the templates `brok shard new --template` accepts, with their versions.
    Templates {
        /// Print them as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install a shard from the Shard Hub (`namespace/name[@version]`), a git repository or a local directory.
    Install {
        /// `namespace/name[@version]` on the Shard Hub, a git URL (https://, ssh://, git@…) or a path to a shard directory.
        source: String,
        /// Tag or branch to install (git only).
        #[arg(long)]
        tag: Option<String>,
        /// Approve the requested capabilities without asking.
        #[arg(short, long)]
        yes: bool,
        /// Reinstall even if the same version is installed, or replace a shard that came from somewhere else.
        #[arg(long)]
        force: bool,
        /// Install into the user's global registry (`~/.brokspace/shards/`): every workspace sees it, except
        /// isolated ones and those with `workspace.global_shards: false`. Skills, agent profiles and tools only;
        /// a shard with Pocket Contexts is refused. A global tool starts only in workspaces that approved it
        /// (`brok trust`).
        #[arg(long)]
        global: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
        /// Hub only: install although the Hub's policy says `warn` (the package is not verified).
        #[arg(long)]
        allow_unverified: bool,
        /// Hub only: install a package or version the Hub lists as quarantined (its moderators are reviewing it).
        /// brok asks you to type the package name to confirm; with `--yes` the flag must be given as well. It opens
        /// the quarantine and nothing else: a blocked version or another `deny` reason stays refused. Not for
        /// editors (`--consent-stdio`) or links. See docs/shards.md#quarantined-packages.
        #[arg(long)]
        allow_quarantined: bool,
        /// Hub only: let the `build` command of a package with no program for this platform run.
        #[arg(long)]
        allow_build: bool,
        /// Hub only: with `--yes`, also approve a version that asks for more permissions than the one approved.
        #[arg(long)]
        accept_permission_changes: bool,
        /// Ask the calling program, not a terminal, for the consent: events as one JSON object per line on stdout
        /// (`start`, `progress`, `consent`, then `installed` or `error`), the answer as one `decision` line on stdin.
        /// For editors (ADR 0041); a terminal needs neither this nor `--yes`. Not with `--yes`, `--force`,
        /// `--allow-unverified`, `--allow-quarantined`, `--allow-build` or `--accept-permission-changes`.
        #[arg(
            long,
            conflicts_with_all = [
                "yes", "force", "allow_unverified", "allow_build", "accept_permission_changes", "allow_quarantined",
                "global"
            ]
        )]
        consent_stdio: bool,
        /// Hub only, with `namespace/name@X.Y.Z`: install only if the Hub lists exactly this version digest
        /// (`sha256:` and 64 lower case hex digits), checked before the download and again before the install.
        #[arg(long, value_name = "DIGEST", value_parser = shard_hub::parse_pin)]
        expect_digest: Option<String>,
        #[command(flatten)]
        attest: shard_hub::AttestFlags,
    },
    /// Search the Shard Hub.
    Search {
        /// Words to look for (empty: the newest packages).
        query: Vec<String>,
        /// Only these kinds: `shard`, `agent`, `skill`, `context`, `integration` (comma separated; the Hub decides
        /// which it knows).
        #[arg(long = "type", value_delimiter = ',')]
        types: Vec<String>,
        /// How many results (at most 50).
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// The `nextCursor` of a previous page.
        #[arg(long)]
        cursor: Option<String>,
        /// Print the Hub's answer as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// Update shards installed from the Shard Hub to their newest version.
    Update {
        /// Shard name (default: every shard installed from the Hub).
        name: Option<String>,
        /// Only say which updates exist.
        #[arg(long)]
        check: bool,
        /// The user's global registry (`~/.brokspace/shards/`) instead of this workspace's.
        #[arg(long)]
        global: bool,
        /// Approve the requested capabilities without asking.
        #[arg(short, long)]
        yes: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
        /// Install although the Hub's policy says `warn`.
        #[arg(long)]
        allow_unverified: bool,
        /// Let the `build` command of a package with no program for this platform run.
        #[arg(long)]
        allow_build: bool,
        /// With `--yes`, also approve a version that asks for more permissions than the one approved.
        #[arg(long)]
        accept_permission_changes: bool,
        #[command(flatten)]
        attest: shard_hub::AttestFlags,
    },
    /// What shards used while `brok run` supervised them (from the local metrics; nothing leaves the machine).
    Metrics {
        /// How many days back.
        #[arg(long, default_value_t = 7)]
        days: u32,
        /// Print the numbers as JSON (schema 1).
        #[arg(long)]
        json: bool,
    },
    /// Check installed shards against `shards.lock`: files, permissions and, with `--online`, the Hub's current verdict.
    Verify {
        /// Shard name (default: every installed shard).
        name: Option<String>,
        /// Ask the Hub for the current verdict of shards installed from it.
        #[arg(long)]
        online: bool,
        /// The user's global registry (`~/.brokspace/shards/`) instead of this workspace's.
        #[arg(long)]
        global: bool,
        /// Print the findings as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// List a public GitHub repository on the Hub as a Community package. No account, no login, no token.
    ///
    /// The Hub reads the repository itself (it needs the `brokspace-shard` or `brokspace-skill` topic, a manifest
    /// and a GitHub release), checks it and lists it as Community: unverified, not trusted, not official. Only the
    /// repository address is sent. This command never reads or sends a Hub token, not even `BROK_HUB_TOKEN`. To
    /// publish as a verified publisher, with an account, use `brok shard publish`.
    Submit {
        /// The repository: `https://github.com/<owner>/<repository>` (a public repository on github.com).
        repository: String,
        /// Wait until the Hub has listed the repository or says why not (Ctrl-C stops waiting, not the submission).
        #[arg(long)]
        wait: bool,
        /// With `--wait`: give up waiting after this many seconds.
        #[arg(long, value_name = "SECONDS", default_value_t = 300, requires = "wait", value_parser = clap::value_parser!(u64).range(5..=3600))]
        timeout: u64,
        /// Print the Hub's record as JSON (schema 1).
        #[arg(long)]
        json: bool,
        /// Check the address and print what would be sent, without sending anything.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// Publish a version of a shard to the Shard Hub as a signed-in publisher (needs `brok hub login` and the
    /// `publish` scope). The Hub resolves and verifies the artifact from the source you name.
    ///
    /// For a verified, trusted or official publisher, and for sources other than a GitHub release. To list a public
    /// GitHub repository as a Community package without an account, use `brok shard submit <github-url>`.
    Publish {
        /// The shard folder.
        #[arg(default_value = ".")]
        path: std::path::PathBuf,
        /// Your publisher namespace on the Hub.
        #[arg(long)]
        namespace: String,
        /// Where the artifact is: `github:owner/repository` (a release), `npm:package`, `crates:name`, `pypi:name`,
        /// `maven:group:artifact` or `go:module`. Outside GitHub, an install needs a publisher the Hub lists as
        /// verified and trusted.
        #[arg(long)]
        source: String,
        /// First publish: create the package and publish its first version in one step. The Hub checks everything
        /// first and nothing is created if a check fails. Name, type, license and description come from shard.json.
        #[arg(long = "new", alias = "create")]
        new: bool,
        /// With --new: the package type instead of the one derived from shard.json (`shard`, `skill`, `agent`,
        /// `context`, `integration`).
        #[arg(long = "type", value_name = "TYPE", requires = "new")]
        package_type: Option<String>,
        /// With --new: a category slug to suggest (repeatable, at most 3; the Hub's staff approve them).
        #[arg(long = "category", value_name = "SLUG", requires = "new")]
        categories: Vec<String>,
        /// With --new: the SPDX license instead of the one in shard.json.
        #[arg(long, value_name = "SPDX", requires = "new")]
        license: Option<String>,
        /// With --new: accept the three publishing terms (the Hub is in Beta and may change or remove the listing,
        /// a published version cannot be replaced, you have the right to publish it under its license). `--yes`
        /// does not accept them.
        #[arg(long)]
        accept_terms: bool,
        /// Tags for the version: `latest`, `stable`, `beta` (comma separated).
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        /// Check and stop. With --new the Hub runs every check and writes nothing (needs a token); without it, print
        /// what would be sent (needs no token, sends nothing).
        #[arg(long)]
        dry_run: bool,
        /// Publish without asking (does not accept the terms of --new: use --accept-terms).
        #[arg(short, long)]
        yes: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// List the versions of a package on the Shard Hub (`namespace/name`), newest first.
    Versions {
        /// Package, `namespace/name`.
        name: String,
        /// Print the list as JSON (schema 1).
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// Vote on a version you installed from the Shard Hub: `up`, `down`, or `none` to take the vote back. Uses the
    /// receipt the Hub gave when the install was reported (kept in this machine's secret store).
    Vote {
        /// Package and exact version, `namespace/name@X.Y.Z`.
        package: String,
        /// `up`, `down` or `none`.
        #[arg(value_parser = ["up", "down", "none"])]
        vote: String,
        /// Print the result as JSON (schema 1).
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
    },
    /// List installed shards.
    List {
        /// Print them as JSON, with their pockets and whether each applies to this workspace.
        #[arg(long)]
        json: bool,
    },
    /// Show an installed shard's manifest and provenance, or a package of the Shard Hub (`namespace/name[@version]`).
    Info {
        /// Shard name, or `namespace/name[@version]` on the Hub.
        name: String,
        #[command(flatten)]
        hub: shard_hub::HubFlags,
        /// Print an installed shard as JSON, with its pockets, whether each applies to this workspace, why, and its
        /// source files.
        #[arg(long)]
        json: bool,
    },
    /// Uninstall a shard.
    Remove {
        /// Shard name.
        name: String,
        /// The user's global registry (`~/.brokspace/shards/`) instead of this workspace's.
        #[arg(long)]
        global: bool,
    },
}

/// Interactive consent prompt, with what the system would enforce of the
/// permissions under `mode`.
pub(super) struct Prompt {
    pub(super) mode: ShardSandbox,
}

impl Prompt {
    /// The report, then the question the whole install is about.
    fn show_and_ask(&self, manifest: &ShardManifest, report: &[String]) -> bool {
        for line in consent_lines(manifest, report).into_iter().chain(sandbox_lines(manifest, self.mode)) {
            println!("{line}");
        }
        dialoguer::Confirm::new()
            .with_prompt("Grant these capabilities and install?")
            .default(false)
            .interact()
            .unwrap_or(false)
    }
}

impl Consent for Prompt {
    fn approve(&self, manifest: &ShardManifest, report: &[String]) -> bool {
        self.show_and_ask(manifest, report)
    }

    fn decide(&self, request: &ConsentRequest<'_>) -> ConsentDecision {
        // A package the Hub lists as quarantined (`--allow-quarantined`, ADR 0042) is asked about first, on its own,
        // in words that cannot be answered by habit: the person types the package name.
        if let Some(hub) = request.hub.filter(|hub| hub.quarantined) {
            for line in consent_lines(request.manifest, request.report)
                .into_iter()
                .chain(sandbox_lines(request.manifest, self.mode))
            {
                println!("{line}");
            }
            println!();
            println!("{}", style(quarantine_banner(hub.acknowledges_warnings)).red().bold());
            let typed: String = dialoguer::Input::new()
                .with_prompt(quarantine_question(&hub.package, hub.acknowledges_warnings))
                .allow_empty(true)
                .interact_text()
                .unwrap_or_default();
            if !quarantine_confirmed(&typed, &hub.package) {
                return ConsentDecision::default();
            }
            let approve = dialoguer::Confirm::new()
                .with_prompt("Grant these capabilities and install?")
                .default(false)
                .interact()
                .unwrap_or(false);
            return ConsentDecision { approve, ..ConsentDecision::default() };
        }
        ConsentDecision { approve: self.approve(request.manifest, request.report), ..ConsentDecision::default() }
    }
}

/// The line that sets the quarantine question apart from the report above it.
pub(super) fn quarantine_banner(with_warnings: bool) -> &'static str {
    if with_warnings {
        "This version is QUARANTINED on the Hub (moderators are reviewing it) and NOT verified (see the warnings above)."
    } else {
        "This version is QUARANTINED on the Hub: moderators are reviewing it."
    }
}

/// The one typed question. With warnings beside the quarantine, the same answer covers them, and it says so.
pub(super) fn quarantine_question(package: &str, with_warnings: bool) -> String {
    let package = ui::printable(package);
    if with_warnings {
        format!(
            "Type {package} to acknowledge the quarantine and the warnings above and continue, anything else cancels"
        )
    } else {
        format!("Type {package} to install it anyway, anything else cancels")
    }
}

/// Whether what the person typed is the package name (`namespace/name`), ignoring surrounding spaces only.
pub(super) fn quarantine_confirmed(typed: &str, package: &str) -> bool {
    typed.trim() == package
}

/// What the user reads before approving. The description and the report quote
/// `shard.json`, which must not be able to repaint or hide any of it.
pub(super) fn consent_lines(manifest: &ShardManifest, report: &[String]) -> Vec<String> {
    let mut lines =
        vec![format!("{} {} {}", style("Installing").bold(), style(&manifest.name).cyan().bold(), manifest.version)];
    if !manifest.description.is_empty() {
        lines.push(format!("  {}", style(ui::printable(&manifest.description)).dim()));
    }
    for line in report {
        let shown = ui::printable(line);
        let shown = if line.starts_with("warning") { style(shown).yellow().to_string() } else { shown };
        lines.push(format!("  {shown}"));
    }
    lines
}

/// What the system would enforce of the permissions just shown: said before
/// the user decides, so that "declared" is never read as "enforced".
pub(super) fn sandbox_lines(manifest: &ShardManifest, mode: ShardSandbox) -> Vec<String> {
    if !manifest.has_process() {
        return Vec::new();
    }
    let status = sandbox::assess(manifest, mode, &Support::detect());
    status.lines().into_iter().map(|line| format!("  {line}")).collect()
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    // Before anything is read or written.
    if let Command::Install { source, expect_digest: Some(_), .. } = &command {
        shard_hub::check_pin_source(source)?;
    }
    if let Command::New {
        name,
        skills_only,
        contexts_only,
        template,
        subscribes,
        publishes,
        grants,
        dry_run,
        dir,
        description,
        json,
    } = command
    {
        let target = dir.unwrap_or_else(|| cwd.join(&name));
        let options = NewOptions { skills_only, contexts_only, template, subscribes, publishes, grants, dry_run };
        return new_shard(&name, &target, options, description, json).await;
    }
    if let Command::Templates { json } = command {
        return list_templates(json);
    }
    // Its own protocol, errors included: the workspace is looked for after the `start` event.
    if matches!(&command, Command::Install { consent_stdio: true, .. }) {
        return super::consent_stdio::run(cwd, command).await;
    }
    match &command {
        Command::Search { .. } => return shard_hub::search(command).await,
        Command::Publish { .. } => return shard_hub::publish(command).await,
        Command::Submit { .. } => return super::shard_submit::submit(command).await,
        Command::Versions { name, json, hub } => return shard_hub::versions(name, *json, hub).await,
        Command::Vote { package, vote, json, hub } => return shard_hub::vote(package, vote, *json, hub).await,
        Command::Info { name, hub, json } if brok_shard::hub::Coordinate::looks_like(name) => {
            if *json {
                bail!("`--json` is for installed shards; `{name}` names a package of the Shard Hub");
            }
            return shard_hub::info(name, hub).await;
        }
        _ => {}
    }
    let workspace = super::workspace(cwd)?;
    let global = matches!(
        &command,
        Command::Install { global: true, .. }
            | Command::Update { global: true, .. }
            | Command::Verify { global: true, .. }
            | Command::Remove { global: true, .. }
    );
    let registry = if global { Registry::global()? } else { Registry::new(workspace.paths()) };
    let activity = ActivityLog::new(workspace.paths(), workspace.config());
    match command {
        Command::Install {
            source,
            tag,
            yes,
            force,
            global: _,
            hub,
            allow_unverified,
            allow_quarantined,
            allow_build,
            accept_permission_changes,
            expect_digest,
            consent_stdio: _,
            attest,
        } => {
            // `--expect-digest` was checked against the source before the workspace was opened.
            if brok_shard::hub::Coordinate::looks_like(&source) && !Path::new(&source).is_dir() {
                ensure!(tag.is_none(), "--tag is for git sources; for the Hub write namespace/name@version");
                let flags = shard_hub::Flags {
                    yes,
                    force,
                    allow_unverified,
                    allow_quarantined,
                    allow_build,
                    accept_permission_changes,
                    expect_digest,
                    attest,
                };
                return shard_hub::install(&workspace, &registry, &activity, &hub, &source, flags).await;
            }
            for (flag, given) in [
                ("--allow-unverified", allow_unverified),
                ("--allow-quarantined", allow_quarantined),
                ("--allow-build", allow_build),
                ("--accept-permission-changes", accept_permission_changes),
            ] {
                ensure!(!given, "{flag} is for packages of the Shard Hub (namespace/name)");
            }
            let _ = hub;
            attest.refuse_for_other_sources()?;
            let consent: &dyn Consent = if yes {
                &AutoApprove
            } else if ui::interactive() {
                &Prompt { mode: workspace.config().runtime.shard_sandbox }
            } else {
                bail!("not a terminal: pass --yes to approve the shard's capabilities");
            };
            // A local folder is checked before anything is copied; other sources once their manifest is read.
            if registry.is_global() && Path::new(&source).is_dir() {
                registry.check_scope(&brok_shard::manifest::load(Path::new(&source))?.manifest)?;
            }
            let source = InstallSource::parse(&source, tag);
            let approval = if yes { "--yes" } else { "asked" };
            let outcome =
                brok_shard::install(&registry, source, InstallOptions { force }, consent, &|line| ui::step(line))
                    .await
                    .inspect_err(|e| activity.record("install_failed", "", json!({ "error": format!("{e:#}") })))?;
            finish_install(&workspace, &activity, &outcome, approval, json!({}))?;
        }
        Command::Update {
            name,
            check,
            global: _,
            yes,
            hub,
            allow_unverified,
            allow_build,
            accept_permission_changes,
            attest,
        } => {
            let flags = shard_hub::Flags {
                yes,
                force: false,
                allow_unverified,
                // An update never installs a quarantined version (ADR 0042).
                allow_quarantined: false,
                allow_build,
                accept_permission_changes,
                expect_digest: None,
                attest,
            };
            shard_hub::update(&workspace, &registry, &activity, &hub, name.as_deref(), check, flags).await?;
        }
        Command::Verify { name, online, json, hub, global: _ } => {
            shard_hub::verify(&registry, &hub, name.as_deref(), online, json).await?;
        }
        Command::Metrics { days, json } => super::shard_metrics::run(&workspace, days, json)?,
        Command::Search { .. }
        | Command::Publish { .. }
        | Command::Submit { .. }
        | Command::Versions { .. }
        | Command::Vote { .. } => {
            unreachable!("handled above")
        }
        Command::List { json: true } => {
            let shards = Registry::visible(workspace.paths(), workspace.config())?;
            let view = brok_index::workspace_view(workspace.paths());
            let all: Vec<_> = shards.iter().map(|shard| shard_json(&workspace, shard, view.as_ref())).collect();
            println!("{}", serde_json::to_string_pretty(&json!({ "schema": 1, "shards": all }))?);
        }
        Command::Info { name, json: true, .. } => {
            let Some(shard) = visible(&workspace, &name)? else { bail!("shard `{name}` is not installed") };
            let view = brok_index::workspace_view(workspace.paths());
            let mut out = shard_json(&workspace, &shard, view.as_ref());
            out["schema"] = json!(1);
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Command::List { .. } => {
            let shards = Registry::visible(workspace.paths(), workspace.config())?;
            if shards.is_empty() {
                println!("No shards installed.");
            }
            for shard in shards {
                let source = shard.lock.as_ref().map(|l| l.source.to_string()).unwrap_or_default();
                let pockets = shard.lock.as_ref().map_or(0, |l| l.contexts.len());
                let kind = match (shard.manifest.has_process(), shard.manifest.skills.is_empty(), pockets) {
                    (_, _, 0) => String::new(),
                    (false, true, n) => format!("contexts only, {n} pocket(s)  "),
                    (_, _, n) => format!("{n} pocket(s)  "),
                };
                println!(
                    "{:<24} {:<10} {:<9} {kind}{}",
                    style(&shard.manifest.name).cyan(),
                    shard.manifest.version,
                    if shard.global { "global" } else { "workspace" },
                    style(ui::printable(&source)).dim()
                );
            }
        }
        Command::Info { name, .. } => {
            let Some(shard) = visible(&workspace, &name)? else { bail!("shard `{name}` is not installed") };
            println!("{}", ui::printable_json(&shard.manifest.to_json_pretty()));
            if let Some(purpose) = brok_shard::manifest::purpose(&shard.dir) {
                println!();
                println!("purpose: {}", ui::printable(&purpose));
            }
            if let Some(lock) = &shard.lock {
                println!();
                println!("source:  {}", ui::printable(&lock.source.to_string()));
                println!("sha256:  {}", ui::printable(&lock.binary_sha256));
                if let Some(hub) = &lock.hub {
                    shard_hub::print_record(hub);
                }
            }
            match shard.executable() {
                Some(path) if shard.runtime.is_empty() => {
                    println!("binary:  {}", ui::printable(&path.display().to_string()))
                }
                Some(path) => {
                    println!("file:    {}", ui::printable(&path.display().to_string()));
                    println!("runtime: {}", ui::printable(&shard.runtime.join(" ")));
                }
                None if shard.manifest.skills.is_empty() => println!("binary:  none (contexts-only shard)"),
                None => println!("binary:  none (skill-only shard)"),
            }
            if shard.executable().is_some() {
                let mode = workspace.config().shard_sandbox(&name);
                for line in sandbox::assess(&shard.manifest, mode, &Support::detect()).lines() {
                    println!("{}", ui::printable(&line));
                }
                let agent = registry.get(SYSTEM_AGENT)?;
                let approved = super::trust::approved_llm(&workspace);
                let given = agent.as_ref().map(|agent| super::trust::llm_for(agent, &approved));
                let orchestration = workspace.config().shard_settings(SYSTEM_AGENT)["orchestration"]["enabled"] == true;
                if let Some(line) = model_line(
                    &name,
                    can_ask(&shard.manifest),
                    &workspace.config().llm,
                    given.as_ref().unwrap_or(&approved),
                    agent.as_ref().map(|agent| &agent.manifest.version),
                    orchestration,
                ) {
                    println!("model:   {}", ui::printable(&line));
                }
            }
            for dir in shard.skill_dirs() {
                println!("skills:  {}", ui::printable(&dir.display().to_string()));
            }
            for line in pocket_lines(&shard) {
                println!("{}", ui::printable(&line));
            }
        }
        Command::New { .. } | Command::Templates { .. } => unreachable!("handled above"),
        Command::Remove { name, global: _ } => {
            if registry.remove(&name)? {
                activity.record("removed", &name, json!({}));
                // A shard installed again later asks for its secrets again.
                if let Some(trust) = brok_core::trust::Trust::user() {
                    trust.revoke_secret(workspace.root(), &name, None)?;
                }
                ui::success(&format!("Removed {name}"));
            } else {
                bail!("shard `{name}` is not installed");
            }
        }
    }
    Ok(())
}

/// The shard `name` as this workspace sees it: its own, else the global one.
fn visible(workspace: &brok_core::Workspace, name: &str) -> Result<Option<brok_shard::InstalledShard>> {
    Ok(Registry::visible(workspace.paths(), workspace.config())?.into_iter().find(|s| s.manifest.name == name))
}

/// Everything after a shard was installed, from wherever: approve it for this machine, log it, say what happened.
/// `extra` is added to the activity record.
pub(super) fn finish_install(
    workspace: &brok_core::Workspace,
    activity: &ActivityLog,
    outcome: &brok_shard::InstallOutcome,
    approval: &str,
    extra: serde_json::Value,
) -> Result<()> {
    record_install(workspace, activity, outcome, approval, extra)?;
    let manifest = &outcome.shard.manifest;
    let how = match outcome.method {
        InstallMethod::Release => "verified release",
        InstallMethod::Build => "built from source",
        InstallMethod::Prebuilt => "prebuilt",
        InstallMethod::SkillsOnly => "skills",
        InstallMethod::ContextsOnly => "pocket contexts",
    };
    match &outcome.replaced {
        Some(old) if *old == manifest.version => ui::success(&format!("Reinstalled {} {old} ({how})", manifest.name)),
        Some(old) => ui::success(&format!("Upgraded {} {old} → {} ({how})", manifest.name, manifest.version)),
        None => ui::success(&format!("Installed {} {} ({how})", manifest.name, manifest.version)),
    }
    if manifest.has_process() {
        ui::hint("Run `brok restart` to start it.");
    }
    if !manifest.skills.is_empty() {
        ui::hint("Its skills are available now: `brok skill list`; refresh your agents with `brok skill export`.");
    }
    if let Some(lock) = outcome.shard.lock.as_ref().filter(|lock| !lock.contexts.is_empty()) {
        let names: Vec<_> = lock.contexts.iter().map(|p| p.name.as_str()).collect();
        ui::hint(&format!(
            "Pocket contexts installed in this workspace only: {}. See them with `brok shard info {}`.",
            ui::printable(&names.join(", ")),
            manifest.name
        ));
    }
    Ok(())
}

/// An installed shard as `brok shard info --json` and `list --json` print it: name, version, source, kind and each
/// pocket with its `applies_to`, whether it applies to this workspace and why, and its source files (absolute).
fn shard_json(
    workspace: &brok_core::Workspace,
    shard: &brok_shard::InstalledShard,
    view: Option<&brok_pocket::WorkspaceView>,
) -> serde_json::Value {
    let disabled = &workspace.config().pack.pockets.disabled;
    let mut pockets = Vec::new();
    for record in shard.lock.iter().flat_map(|lock| &lock.contexts) {
        let dir = shard.dir.join(&record.path);
        let model_file = dir.join(brok_pocket::MODEL_FILE);
        let model = std::fs::read(&model_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<brok_pocket::Pocket>(&bytes).ok());
        let Some(m) = model else {
            pockets.push(json!({
                "name": record.name, "path": record.path, "dir": dir, "active": false,
                "reasons": ["pocket.json cannot be read: run `brok shard verify`"],
            }));
            continue;
        };
        let (active, reasons) = brok_index::pocket_status(&shard.manifest.name, &m, view, disabled);
        let mut sources = vec![dir.join("POCKET.md")];
        let mut items: Vec<_> = std::fs::read_dir(dir.join("items"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        items.sort();
        sources.extend(items);
        pockets.push(json!({
            "name": m.name,
            "path": record.path,
            "dir": dir,
            "model": model_file,
            "description": m.description,
            "topics": m.topics,
            "applies_to": m.applies_to,
            "budget_tokens": m.budget_tokens,
            "items": m.stats.items,
            "tokens": m.stats.tokens,
            "active": active,
            "reasons": reasons,
            "sources": sources,
        }));
    }
    let manifest = &shard.manifest;
    json!({
        "name": manifest.name,
        "version": manifest.version,
        "description": manifest.description,
        "dir": shard.dir,
        "source": shard.lock.as_ref().map(|l| l.source.to_string()),
        "scope": if shard.global { "global" } else { "workspace" },
        "process": manifest.has_process(),
        "skills": !manifest.skills.is_empty(),
        "pockets": pockets,
    })
}

/// What `brok shard info` shows of each installed pocket: topics, `applies_to` and token budget. A pocket whose
/// `pocket.json` cannot be read is named with the reason.
fn pocket_lines(shard: &brok_shard::InstalledShard) -> Vec<String> {
    let Some(lock) = &shard.lock else { return Vec::new() };
    let mut lines = Vec::new();
    for record in &lock.contexts {
        let file = shard.dir.join(&record.path).join(brok_pocket::MODEL_FILE);
        let model =
            std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice::<brok_pocket::Pocket>(&bytes).ok());
        let Some(m) = model else {
            lines.push(format!(
                "pocket:  {} ({}): pocket.json cannot be read, run `brok shard verify`",
                record.name, record.path
            ));
            continue;
        };
        lines.push(format!(
            "pocket:  {} ({} items, ~{} tokens, budget {}): {}",
            m.name, m.stats.items, m.stats.tokens, m.budget_tokens, m.description
        ));
        if !m.topics.is_empty() {
            lines.push(format!("         topics: {}", m.topics.join(", ")));
        }
        let a = &m.applies_to;
        let applies: Vec<String> = [("languages", &a.languages), ("files", &a.files), ("paths", &a.paths)]
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(key, list)| format!("{key} {}", list.join(", ")))
            .collect();
        lines.push(format!(
            "         applies to: {}",
            if applies.is_empty() { "every workspace".to_owned() } else { applies.join("; ") }
        ));
    }
    lines
}

/// What an install leaves behind besides the shard: the approval of the user's trust file and the activity log. It
/// prints nothing.
pub(super) fn record_install(
    workspace: &brok_core::Workspace,
    activity: &ActivityLog,
    outcome: &brok_shard::InstallOutcome,
    approval: &str,
    extra: serde_json::Value,
) -> Result<()> {
    super::trust::approve_shard(workspace.root(), &outcome.shard)?;
    let manifest = &outcome.shard.manifest;
    let mut detail = json!({
        "version": manifest.version.to_string(),
        "source": outcome.shard.lock.as_ref().map(|l| l.source.to_string()),
        "approval": approval,
        "permissions": manifest.capability_report(),
        "runtime": outcome.shard.runtime,
        "secrets": outcome.shard.secrets,
    });
    if let (Some(detail), serde_json::Value::Object(extra)) = (detail.as_object_mut(), extra) {
        detail.extend(extra);
    }
    activity.record("installed", &manifest.name, detail);
    Ok(())
}

const TEMPLATE_URL: &str = "https://github.com/brokspace/brok-shard-template";

/// The last brok-agent that ignores the `shard:<name>` roles.
const AGENT_IGNORES_SHARD_ROLES: Version = Version::new(0, 10, 0);

/// Whether the manifest lets the shard ask brok-agent a question.
fn can_ask(manifest: &ShardManifest) -> bool {
    ["agent:ask", "agent:run"].iter().any(|topic| {
        Topic::new(*topic).is_ok_and(|topic| manifest.publishes_to.iter().any(|pattern| pattern.matches(&topic)))
    })
}

/// Which provider answers the questions of the shard `name`, for
/// `brok shard info`; nothing for one that asks none and has no model named.
/// `configured` is `llm` as written, `given` what brok-agent receives of it
/// and `agent` its version, if installed. A request that names a provider
/// keeps it, whatever is said here.
fn model_line(
    name: &str,
    asks: bool,
    configured: &LlmConfig,
    given: &LlmConfig,
    agent: Option<&Version>,
    orchestration: bool,
) -> Option<String> {
    let role = shard_role(name);
    let mapped = configured.roles.get(&role);
    if !asks {
        return mapped.map(|_| format!("llm.roles.{role} has no effect: the shard does not publish agent:ask"));
    }
    let default = if given.default.is_empty() { "none" } else { &given.default };
    let rules = if orchestration { ", unless an orchestration rule picks another" } else { "" };
    Some(match (mapped, agent) {
        (None, _) => format!("{default} (llm.default{rules})"),
        (Some(_), Some(version)) if *version <= AGENT_IGNORES_SHARD_ROLES => {
            format!("{default} (llm.default{rules}): brok-agent {version} ignores llm.roles.{role}, upgrade it")
        }
        (Some(provider), None) => format!("{provider} (llm.roles.{role}), once brok-agent is installed"),
        (Some(provider), Some(_)) if !given.providers.contains_key(provider) => format!(
            "{provider} (llm.roles.{role}) waits for your approval (`brok trust`): its questions fail until then"
        ),
        (Some(provider), Some(_)) => format!("{provider} (llm.roles.{role})"),
    })
}

fn check_new_target(name: &str, target: &Path) -> Result<()> {
    if !brok_sdk::manifest::is_valid_name(name) {
        bail!("`{name}` is not a valid shard name (lowercase letters, digits and dashes, 2 to 64 chars)");
    }
    if target.exists() {
        bail!("{} already exists", target.display());
    }
    Ok(())
}

/// The `brok shard new` flags that pick and fill a template.
struct NewOptions {
    skills_only: bool,
    contexts_only: bool,
    template: Option<String>,
    subscribes: Vec<String>,
    publishes: Vec<String>,
    grants: shard_template::Grants,
    dry_run: bool,
}

fn list_templates(json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(shard_template::TEMPLATES)?);
        return Ok(());
    }
    for t in shard_template::TEMPLATES {
        println!("{:<14} v{}  {}", t.id, t.version, t.description);
    }
    Ok(())
}

/// Creates a shard, then checks what was created (brokspace/brok#417).
async fn new_shard(name: &str, target: &Path, options: NewOptions, given: Option<String>, json: bool) -> Result<()> {
    let template = match (&options.template, options.skills_only, options.contexts_only) {
        (Some(id), _, _) => shard_template::find(id)?,
        (None, true, _) => shard_template::find("skills")?,
        (None, _, true) => shard_template::find("contexts")?,
        (None, false, false) => &shard_template::TEMPLATES[0],
    };
    let minimal = template.id == "rust-minimal";
    if !minimal && !options.grants.is_empty() {
        bail!("--read, --write, --network, --process and --env fill the `rust-minimal` template");
    }
    if !minimal && (!options.subscribes.is_empty() || !options.publishes.is_empty()) {
        bail!(
            "--subscribe and --publish fill the `rust-minimal` template; `{}` declares its topics itself",
            template.id
        );
    }
    if options.dry_run && !minimal {
        bail!("--dry-run previews `rust-minimal`; for `{}`, create it in a scratch folder instead", template.id);
    }
    if !options.dry_run {
        check_new_target(name, target)?;
    } else if !brok_sdk::manifest::is_valid_name(name) {
        bail!("`{name}` is not a valid shard name (lowercase letters, digits and dashes, 2 to 64 chars)");
    }
    if minimal {
        return new_minimal_shard(name, target, options, given, json);
    }
    let skills_only = template.id == "skills";
    let contexts_only = template.id == "contexts";
    let description = match given {
        Some(text) => {
            if let Some(why) = check::description_problem(&text, name, None) {
                bail!("{why}: pass --description with one line saying what `{name}` does");
            }
            Some(text)
        }
        None if !json && ui::interactive() => {
            let text: String = dialoguer::Input::new()
                .with_prompt("One line: what does this shard do?")
                .allow_empty(true)
                .interact_text()?;
            Some(text).filter(|text| !text.trim().is_empty())
        }
        None => None,
    };
    let description = description.as_deref().map(str::trim);
    let template = if skills_only {
        new_skill_shard(name, target, description)?;
        None
    } else if contexts_only {
        shard_template::contexts(name, target, description)?;
        None
    } else {
        new_process_shard(name, target, description, json).await?
    };
    let report = check::shard(target, template.as_deref());
    if json {
        let result = json!({ "name": name, "dir": target, "validation": report });
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        let kind = if skills_only {
            "skill shard"
        } else if contexts_only {
            "contexts shard"
        } else {
            "shard"
        };
        ui::success(&format!("Created {kind} {}", target.display()));
        ui::validation("the new shard", &report);
    }
    if !report.ok {
        let next: Vec<_> = report.checks.iter().filter_map(|c| c.next_step.as_deref()).collect();
        bail!("{} was created but did not pass its checks. {}", target.display(), ui::printable(&next.join(". ")));
    }
    if !json {
        if contexts_only {
            ui::hint("Edit contexts/example/POCKET.md and its items, then: brok pocket build");
            ui::hint(&format!("brok pocket check {0}   &&   brok shard install {0}", target.display()));
        } else if skills_only {
            ui::hint(&format!("Edit skills/example/SKILL.md, then: brok shard install {}", target.display()));
        } else {
            ui::hint("Implement your handler in src/main.rs, declare topics and permissions in shard.json, then:");
            ui::hint(&format!("brok shard install {}   &&   brok restart   &&   brok bus tail", target.display()));
        }
    }
    Ok(())
}

/// The `rust-minimal` template: rendered offline from named slots only.
fn new_minimal_shard(name: &str, target: &Path, options: NewOptions, given: Option<String>, json: bool) -> Result<()> {
    let Some(description) = given.map(|d| d.trim().to_owned()) else {
        bail!("pass --description with one line saying what `{name}` does");
    };
    if let Some(why) = check::description_problem(&description, name, None) {
        bail!("{why}: pass --description with one line saying what `{name}` does");
    }
    let subscribes = if options.subscribes.is_empty() {
        vec![brok_sdk::payload::topics::FILE_CHANGED.to_owned()]
    } else {
        options.subscribes
    };
    let slots = shard_template::Slots {
        name: name.to_owned(),
        description,
        subscribes,
        publishes: options.publishes,
        grants: options.grants,
    };
    let files = shard_template::rust_minimal(&slots)?;
    if options.dry_run {
        if json {
            let result = json!({ "name": name, "template": "rust-minimal", "files": files });
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else {
            for file in &files {
                println!("==> {} <==\n{}", file.path, file.content);
            }
        }
        return Ok(());
    }
    shard_template::write(target, &files)?;
    let report = check::shard(target, None);
    if json {
        let result = json!({ "name": name, "dir": target, "template": "rust-minimal", "validation": report });
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        ui::success(&format!("Created shard {}", target.display()));
        ui::validation("the new shard", &report);
    }
    if !report.ok {
        bail!("{} was created but did not pass its checks", target.display());
    }
    if !json {
        ui::hint("Write your handler in src/main.rs (`handle`), then:");
        ui::hint(&format!("cargo test   &&   brok shard install {}", target.display()));
    }
    Ok(())
}

/// A shard that only ships agent skills: no build, no process.
fn new_skill_shard(name: &str, target: &Path, description: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(target)?;
    let manifest = serde_json::json!({
        "$schema": "https://raw.githubusercontent.com/brokspace/brok-sdk/main/shard.schema.json",
        "name": name,
        "version": "0.1.0",
        "description": description.map_or_else(|| check::default_skill_shard_description(name), str::to_owned),
        "license": "MIT",
        "brok": ">=0.1.0",
        "skills": ["skills"],
    });
    let json = serde_json::to_string_pretty(&manifest)?
        + "
";
    ShardManifest::from_json(&json)?;
    std::fs::write(target.join("shard.json"), json)?;
    brok_skills::scaffold(&target.join("skills"), "example", false)?;
    std::fs::write(
        target.join("README.md"),
        format!(
            "# {name}

Agent skills for [Brokspace](https://github.com/brokspace/brok), installable as a skill shard.

             ## Use

```sh
brok shard install https://github.com/<you>/{name}
brok skill list
             brok skill export          # into Claude Code, Cursor, Codex, Copilot...
```

             ## Develop

```sh
brok skill new my-skill --dir skills   # add a skill
             brok shard install ./ --force           # install your working copy
             brok skill run example \"...\"           # try it on the local LLM
```

             Each folder in `skills/` is one skill: a `SKILL.md` with `name` and `description` frontmatter.
             Guide: https://github.com/brokspace/brok/blob/main/docs/skills.md
"
        ),
    )?;
    Ok(())
}

/// A shard with a process, copied from the official template. Returns the
/// template's own description, which is not one for the new shard.
async fn new_process_shard(name: &str, target: &Path, description: Option<&str>, json: bool) -> Result<Option<String>> {
    if !json {
        ui::step(&format!("Cloning {TEMPLATE_URL}"));
    }
    let output = tokio::process::Command::new("git")
        .args(["clone", "--depth", "1", "--quiet", TEMPLATE_URL])
        .arg(target)
        .output()
        .await
        .context("cannot run git")?;
    if !output.status.success() {
        bail!(
            "cloning the template failed: {}
Offline? `brok shard new {name} --skills-only` needs no network.",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    std::fs::remove_dir_all(target.join(".git"))?;
    let _ = std::fs::remove_file(target.join(".github").join("CODEOWNERS"));
    strip_variants(target)?;
    rename_in_tree(target, name)?;
    let template = brok_shard::manifest::load(target).ok().map(|declared| declared.manifest.description);
    if let (Some(new), Some(old)) = (description, template.as_deref()) {
        set_description(target, old, new)?;
    }
    let _ = tokio::process::Command::new("git").arg("init").arg("--quiet").arg(target).status().await;
    Ok(template)
}

/// Removes from the fresh copy what the template ships for its Python,
/// TypeScript and Java variants (brokspace/brok#462): the new shard is Rust.
fn strip_variants(target: &Path) -> Result<()> {
    let workflow = target.join(".github").join("workflows").join("variants.yml");
    for (path, removed) in [
        (target.join("variants"), std::fs::remove_dir_all(target.join("variants"))),
        (workflow.clone(), std::fs::remove_file(&workflow)),
    ] {
        match removed {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", path.display()));
            }
            _ => {}
        }
    }
    // What the docs say about them would point at nothing.
    edit_if_present(&target.join("README.md"), without_variant_docs)?;
    edit_if_present(&target.join("AGENTS.md"), |text| {
        text.split_inclusive('\n')
            .filter(|line| !line.starts_with("variants/") && !line.starts_with("python3 variants/"))
            .collect()
    })
}

/// The template's README without its "Pick a language" section and the
/// paragraph that links to it.
fn without_variant_docs(readme: &str) -> String {
    // Git may check the file out with either line ending.
    let blank_line = if readme.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let mut in_section = false;
    let kept = readme.split(blank_line).filter(|block| {
        if block.starts_with("## ") {
            in_section = block.starts_with("## Pick a language");
        }
        !in_section && !block.contains("](#pick-a-language)")
    });
    kept.collect::<Vec<_>>().join(blank_line)
}

/// Rewrites a text file of the copy, if it is there and `edit` changes it.
fn edit_if_present(path: &Path, edit: impl FnOnce(&str) -> String) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(()) };
    let edited = edit(&text);
    if edited != text {
        std::fs::write(path, edited).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Writes `new` over the description of the copied `shard.json`, leaving the
/// rest of the file as it is.
fn set_description(target: &Path, old: &str, new: &str) -> Result<()> {
    let path = target.join(brok_sdk::manifest::MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let field = format!("\"description\": {}", serde_json::to_string(old)?);
    if text.contains(&field) {
        let field_new = format!("\"description\": {}", serde_json::to_string(new)?);
        std::fs::write(&path, text.replacen(&field, &field_new, 1))?;
    }
    Ok(())
}

/// Replaces the template's name everywhere (text files only).
fn rename_in_tree(dir: &Path, name: &str) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target" || n == ".git") {
                continue;
            }
            rename_in_tree(&path, name)?;
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            let renamed = text
                .replace("brokspace/brok-shard-template", &format!("OWNER/{name}"))
                .replace("brok-shard-template", name)
                .replace("brok_shard_template", &name.replace('-', "_"));
            if renamed != text {
                std::fs::write(&path, renamed)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use brok_core::config::LlmProvider;

    use super::*;

    #[test]
    fn only_the_variant_docs_leave_the_readme_whatever_its_line_ending() {
        let readme = "# a\n\n## Pick a language\n\nPython.\n\n## Build\n\nSee [it](#pick-a-language).\n\nStart.\n";
        let expected = "# a\n\n## Build\n\nStart.\n";
        for eol in ["\n", "\r\n"] {
            assert_eq!(without_variant_docs(&readme.replace('\n', eol)), expected.replace('\n', eol));
        }
    }

    #[test]
    fn the_quarantine_question_is_answered_only_by_the_package_name() {
        assert!(quarantine_confirmed("acme/demo-shard", "acme/demo-shard"));
        assert!(quarantine_confirmed("  acme/demo-shard \n", "acme/demo-shard"));
        for wrong in
            ["", "y", "yes", "Y", "acme", "ACME/demo-shard", "acme/demo-shard2", "acme/demo-shard acme/demo-shard"]
        {
            assert!(!quarantine_confirmed(wrong, "acme/demo-shard"), "{wrong:?}");
        }
    }

    #[test]
    fn shard_info_names_the_model_a_shard_gets() {
        let mut llm = LlmConfig::default();
        llm.providers.insert("hosted".into(), LlmProvider::openai("https://llm.example.com/v1", "m"));
        llm.roles.insert(shard_role("acme"), "hosted".into());
        let new = Version::new(0, 11, 0);
        let line = |name: &str, given: &LlmConfig, agent: Option<&Version>, rules: bool| {
            model_line(name, true, &llm, given, agent, rules).unwrap()
        };

        assert_eq!(line("acme", &llm, Some(&new), false), "hosted (llm.roles.shard:acme)");
        assert_eq!(line("billing", &llm, Some(&new), false), "ollama (llm.default)");
        assert!(line("billing", &llm, Some(&new), true).contains("orchestration rule"));

        let old = line("acme", &llm, Some(&Version::new(0, 10, 0)), false);
        assert!(old.starts_with("ollama (llm.default)") && old.contains("upgrade"), "{old}");
        let mut given = llm.clone();
        given.providers.remove("hosted");
        let waiting = line("acme", &given, Some(&new), false);
        assert!(waiting.starts_with("hosted ") && waiting.contains("brok trust"), "{waiting}");
        assert!(line("acme", &llm, None, false).contains("once brok-agent is installed"));

        // A shard that cannot ask, brok-agent among them.
        assert_eq!(model_line("quiet", false, &llm, &llm, Some(&new), false), None);
        let unused = model_line("acme", false, &llm, &llm, Some(&new), false).unwrap();
        assert!(unused.contains("no effect"), "{unused}");
        let manifest = |publishes: &str| {
            let json = serde_json::json!({
                "name": "acme", "version": "1.0.0", "entrypoint": "bin/x", "publishes_to": [publishes]
            });
            ShardManifest::from_json(&json.to_string()).unwrap()
        };
        for asking in ["agent:ask", "agent:run", "agent:*"] {
            assert!(can_ask(&manifest(asking)), "{asking}");
        }
        assert!(!can_ask(&manifest("agent:ask.*")), "answering is not asking");
    }

    #[test]
    fn the_consent_prompt_cannot_be_repainted_by_the_manifest() {
        let json = serde_json::json!({
            "name": "acme",
            "version": "1.0.0",
            "description": "A helper\u{1b}[8m\nsecond line\u{202e}",
            "entrypoint": "bin/x",
            "permissions": {
                "filesystem": { "read": ["src\r  read files:      none"], "write": ["."] },
                "process": ["sh\u{1b}[1A\u{1b}[2Knothing", "x\u{9b}2J"],
                "network": true
            },
            "skills": ["skills\u{1b}]0;title\u{7}"],
            "build": { "command": ["make", "\u{1b}[3A"], "artifact": "bin/x" }
        });
        let manifest = ShardManifest::from_json(&json.to_string()).unwrap();
        let mut report = manifest.capability_report();
        report.push("will run:        make \u{1b}[3A (in /tmp)".to_owned());
        let lines = consent_lines(&manifest, &report);
        assert_eq!(lines.len(), 2 + report.len(), "one line each, whatever the values hold");
        for line in &lines {
            // Without colors, brok adds no control character of its own.
            let line = console::strip_ansi_codes(line);
            assert!(!line.chars().any(|c| c.is_control() || c == '\u{202e}'), "{line:?}");
        }
        let all = lines.join("\n");
        for kept in ["network access:  yes", "\\u{1b}[1A", "\\u{9b}2J", "\\u{1b}[8m second line\\u{202e}"] {
            assert!(all.contains(kept), "{kept} missing from {all}");
        }
    }
}
