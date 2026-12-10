//! `brok review --report`: the deterministic review of a change, written as
//! a report ([ADR 0024](https://github.com/brokspace/brok/blob/staging/docs/adr/0024-pr-intelligence-boundaries.md)).
//!
//! No model, no network, no credentials. The diff and, with `--head`, the
//! files come from git objects: nothing is checked out. `brok.yml` and its
//! validation profiles come from the working tree, never from the reviewed
//! head. Nothing is written but the report.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::review::{
    self, Checks, ContextBasis, ContextStatus, Diff, Options, Report, ReviewContext, RunStatus, Severity, Source,
    Target, TargetKind, Verification,
};
use brok_core::verify::{Approvals, Changes, display_command, visible};
use brok_index::{ChangedFile, ContextRequest};

use super::git_assist::ReviewArgs;
use crate::ui;

/// Format of a review report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// The review report contract (docs/pr-intelligence/report.md).
    Json,
    /// For people: a terminal, a file, a pull request comment.
    Markdown,
    /// SARIF 2.1.0, for code scanning tools.
    Sarif,
}

/// The lowest severity that fails a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum FailOn {
    /// Any finding.
    Note,
    /// Warnings and errors.
    Warning,
    /// Errors only.
    Error,
}

impl From<FailOn> for Severity {
    fn from(value: FailOn) -> Self {
        match value {
            FailOn::Note => Self::Note,
            FailOn::Warning => Self::Warning,
            FailOn::Error => Self::Error,
        }
    }
}

/// Exit code of a usage error, as clap's.
const USAGE: u8 = 2;

pub(super) fn usage(message: &str) -> Result<ExitCode> {
    ui::error(message);
    Ok(ExitCode::from(USAGE))
}

/// The arguments of the `git diff` that reads `range` (one or two revisions),
/// with every setting of the user's that could change its format overridden,
/// ending with `--` for the caller's pathspecs.
pub(super) fn diff_args(range: &[String]) -> Vec<String> {
    let mut command: Vec<String> = [
        "-c",
        "core.quotePath=true",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-M",
    ]
    .map(str::to_owned)
    .to_vec();
    command.extend(range.iter().cloned());
    command.push("--".to_owned());
    command
}

/// What is reviewed: the `git diff` arguments, the report's target and where
/// the new side of the files is read.
struct Plan {
    diff: Vec<String>,
    target: Target,
    source: Source,
}

pub async fn run(cwd: &Path, args: ReviewArgs) -> Result<ExitCode> {
    let Ok(top) = git(cwd, &["rev-parse", "--show-toplevel"]) else {
        bail!(
            "`brok review` reviews git changes, and this folder is not in a git repository (start one with `git init`)"
        );
    };
    let top = PathBuf::from(top.trim_end_matches(['\n', '\r']));
    let plan = match plan(&top, &args) {
        Ok(plan) => plan,
        Err(message) => return usage(&message),
    };
    if args.provider.is_some() && !args.with_model {
        return usage("--provider with --report names the model of --with-model: add --with-model");
    }
    if let (Some(name), Ok(workspace)) = (&args.provider, Workspace::discover(cwd))
        && !workspace.config().llm.providers.contains_key(name)
    {
        let known = workspace.config().llm.providers.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
        return usage(&format!("no provider `{}` in llm.providers (there is: {known})", visible(name)));
    }

    let command = diff_args(&plan.diff);
    let text = git(&top, &command.iter().map(String::as_str).collect::<Vec<_>>())?;
    let diff = Diff::parse(&text).context("git printed a diff brok cannot read")?;

    let checks = match &args.verify {
        None => None,
        Some(profile) => match checks(cwd, &top, profile, args.yes, &plan, &diff).await? {
            Ok(checks) => Some(checks),
            Err(message) => return usage(&message),
        },
    };

    let mut report = review::analyze(&diff, &plan.source, plan.target.clone(), Options { checks });
    // The baseline comes from the base revision's git objects: never the head, never the working tree.
    review::apply_trusted(&mut report, &diff, &top, plan.target.base.as_deref());
    report.context = Some(context(cwd, &top, &plan, &report).await);
    if args.with_model {
        super::review_model::run(cwd, args.provider.as_deref(), &text, &diff, &mut report).await;
    }
    report.validate().context("brok wrote a report that breaks its own contract; please report this bug")?;
    let body = match args.format.unwrap_or(Format::Json) {
        Format::Json => serde_json::to_string_pretty(&report)? + "\n",
        Format::Markdown => review::to_markdown(&report),
        Format::Sarif => serde_json::to_string_pretty(&review::to_sarif(&report))? + "\n",
    };
    let destination = args.report.clone().flatten();
    match &destination {
        Some(path) => std::fs::write(path, body).with_context(|| format!("cannot write {}", path.display()))?,
        // A closed pipe is not an error. The report quotes the diff and the files, so on
        // a terminal what it would act on is written as escapes; a file or a pipe gets it as it is.
        None if std::io::IsTerminal::is_terminal(&std::io::stdout()) => {
            drop(std::io::stdout().write_all(crate::ui::printable_block(&body).as_bytes()));
        }
        None => drop(std::io::stdout().write_all(body.as_bytes())),
    }
    summarize(&report, destination.as_deref());
    let fail_on = args.fail_on.map_or(Severity::Error, Severity::from);
    Ok(ExitCode::from(report.exit_code_with(fail_on, args.fail_on_hypotheses)))
}

/// The diff to review, or a usage error.
fn plan(top: &Path, args: &ReviewArgs) -> Result<Plan, String> {
    let current = commit(top, "HEAD").ok();
    let target = |kind, base: Option<&String>, head: Option<&String>| Target {
        kind,
        base: base.cloned(),
        head: head.cloned(),
        repository: None,
        pull_request: None,
    };
    if args.head.is_some() || args.base.is_some() {
        let base = match (&args.base, &current) {
            (Some(base), _) => commit(top, base)?,
            (None, Some(current)) => current.clone(),
            (None, None) => return Err("this repository has no commits yet: pass --base <rev> with --head".into()),
        };
        let head = match (&args.head, &current) {
            (Some(head), _) => commit(top, head)?,
            (None, Some(current)) => current.clone(),
            (None, None) => return Err("this repository has no commits yet, so there is no branch to review".into()),
        };
        return Ok(Plan {
            diff: vec![format!("{base}...{head}")],
            target: target(TargetKind::Range, Some(&base), Some(&head)),
            source: Source::Commit { root: top.to_path_buf(), commit: head.clone() },
        });
    }
    if args.staged || current.is_none() {
        // Before the first commit only what is staged can be shown as a change.
        return Ok(Plan {
            diff: vec!["--cached".into()],
            target: target(TargetKind::Staged, current.as_ref(), None),
            source: Source::Index(top.to_path_buf()),
        });
    }
    let base = current.expect("checked above");
    Ok(Plan {
        diff: vec![base.clone()],
        target: target(TargetKind::WorkingTree, Some(&base), None),
        source: Source::WorkingTree(top.to_path_buf()),
    })
}

/// The full id of the commit `rev` names, or why it names none.
pub(super) fn commit(top: &Path, rev: &str) -> Result<String, String> {
    if rev.is_empty() || rev.starts_with('-') || rev.chars().any(char::is_control) {
        return Err(format!("not a revision: {:?}", visible(rev)));
    }
    git(top, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .map(|id| id.trim().to_owned())
        .map_err(|_| format!("`{}` is not a commit in this repository (fetch it first?)", visible(rev)))
}

/// Runs the `--verify` profile with the approval rules of `brok verify`.
/// `Err` is a usage error.
async fn checks(
    cwd: &Path,
    top: &Path,
    name: &str,
    yes: bool,
    plan: &Plan,
    diff: &Diff,
) -> Result<Result<Checks, String>> {
    let Ok(workspace) = Workspace::discover(cwd) else {
        return Ok(Err(
            "--verify runs a profile of validation.profiles in brok.yml, and this folder has no brok workspace: run `brok init`"
                .into(),
        ));
    };
    let profiles = &workspace.config().validation.profiles;
    let Some(profile) = profiles.get(name) else {
        let known = profiles.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
        let known = if known.is_empty() { "none".to_owned() } else { known };
        return Ok(Err(format!("no profile `{}` in validation.profiles (there is: {known})", visible(name))));
    };
    let root = workspace.root();
    // The checks run on the files on disk: they must be the reviewed ones.
    if let Some(head) = &plan.target.head
        && commit(top, "HEAD").ok().as_ref() != Some(head)
    {
        return Ok(Ok(Checks::Unavailable(format!(
            "the checks run on the files on disk, which are not the reviewed head {}: check it out to verify it",
            &head[..head.len().min(12)]
        ))));
    }

    let prefix = git(root, &["rev-parse", "--show-prefix"]).unwrap_or_default();
    let prefix = prefix.trim();
    let changes = Changes {
        paths: diff
            .files
            .iter()
            .flat_map(|f| std::iter::once(&f.path).chain(f.old_path.as_ref()))
            .filter_map(|path| path.strip_prefix(prefix))
            .map(str::to_owned)
            .collect(),
        directory: false,
        unstaged: false,
    };
    let selected: Vec<bool> = profile.steps.iter().map(|step| changes.select(step)).collect();
    let needed = selected.contains(&true);
    let approvals = Approvals::user();
    let remembered = approvals.as_ref().is_some_and(|a| a.approved(root, name, profile));
    let mut approved = !needed || yes || remembered;
    let shown = visible(name);
    let confiner = std::sync::Arc::new(super::verify::confiner(root, profile, false, false)?);
    if needed {
        eprintln!("Checks of profile `{shown}` (from brok.yml in this folder):");
        for (step, &applies) in profile.steps.iter().zip(&selected) {
            let skipped = if applies { "" } else { "  (skipped: no matching change)" };
            eprintln!("  {}  {}{skipped}", visible(&step.name), display_command(step));
        }
        for line in confiner.describe(&profile.steps) {
            ui::note(&line);
        }
    }
    if !approved && console::user_attended_stderr() && console::Term::stderr().is_term() {
        approved = dialoguer::Confirm::new()
            .with_prompt(if confiner.describe(&profile.steps).is_empty() {
                "They run with your permissions. Run them?"
            } else {
                "They run as described above. Run them?"
            })
            .default(false)
            .interact_on(&console::Term::stderr())?;
        if approved && let Some(approvals) = &approvals {
            approvals.approve(root, name, profile).context("saving the approval")?;
        }
    }
    let started = Instant::now();
    let results = if approved {
        super::verify::execute(profile, &selected, true, confiner).await
    } else {
        profile.steps.iter().zip(&selected).map(|(step, &applies)| super::verify::waiting(step, applies)).collect()
    };
    Ok(Ok(Checks::Ran {
        verification: Verification::from_steps(name, approved, &results),
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }))
}

/// The code around the change, from the index of the brok workspace this
/// repository is in (brokspace/brok#170). Only the working tree's index is
/// read: with `--head`, that is the base, and the context says so.
async fn context(cwd: &Path, top: &Path, plan: &Plan, report: &Report) -> ReviewContext {
    let basis =
        if matches!(plan.source, Source::WorkingTree(_)) { ContextBasis::WorkingTree } else { ContextBasis::Base };
    let Ok(workspace) = Workspace::discover(cwd) else {
        let limits = brok_core::config::ReviewContextConfig::default();
        let note = "this repository is not in a brok workspace: run `brok init` and `brok index` for review context";
        return brok_index::unavailable_context(basis, &limits, vec![note.into()]);
    };
    let limits = workspace.config().review.context.clone();
    let Some(map) = PathMap::new(top, workspace.root()) else {
        let note = "the brok workspace and the git repository do not contain one another";
        return brok_index::unavailable_context(basis, &limits, vec![note.into()]);
    };
    let mut outside = 0;
    let files = report
        .files
        .iter()
        .filter_map(|file| {
            let path = map.to_workspace(&file.path);
            if path.is_none() {
                outside += 1;
            }
            Some(ChangedFile {
                path: path?,
                old_path: file.old_path.as_deref().and_then(|old| map.to_workspace(old)),
                deleted: file.change == review::ChangeKind::Deleted,
                binary: file.binary,
                symbols: file.symbols.clone(),
            })
        })
        .collect();
    let mut context = brok_index::review_context(&workspace, &ContextRequest { files, basis, limits }).await;
    let before = context.items.len();
    context.items.retain_mut(|item| match map.to_repository(&item.location.path) {
        Some(path) => {
            item.location.path = path;
            true
        }
        None => false,
    });
    let left = before - context.items.len();
    if left > 0 {
        context.omitted += u32::try_from(left).unwrap_or(u32::MAX);
        context.bytes = context.items.iter().map(|i| i.excerpt.len() as u64).sum();
        context.notes.push(format!("{left} item(s) outside this repository left out"));
    }
    if outside > 0 && context.status != ContextStatus::Unavailable {
        context.status = ContextStatus::Partial;
        context
            .notes
            .push(format!("{outside} changed file(s) outside the brok workspace, which its index does not cover"));
    }
    if let Some(head) = &plan.target.head
        && basis == ContextBasis::Base
        && plan.target.kind == TargetKind::Range
    {
        context.notes.insert(
            0,
            format!(
                "context comes from the index of the working tree (the base), not from the reviewed head {}: the \
                 head's changes are only in the diff, and lines in changed files are left out",
                &head[..head.len().min(12)]
            ),
        );
    } else if basis == ContextBasis::Base {
        context.notes.insert(
            0,
            "context comes from the index of the working tree, which is not the reviewed side: lines in changed \
             files are left out"
                .into(),
        );
    }
    context
}

/// Paths of the repository (diff and report) and of the workspace (index),
/// when one folder holds the other.
struct PathMap {
    /// Where the workspace root is in the repository (`""`: the same folder).
    workspace_in_repository: Option<String>,
    /// Where the repository is in the workspace, when the workspace is above it.
    repository_in_workspace: Option<String>,
}

impl PathMap {
    fn new(top: &Path, root: &Path) -> Option<Self> {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let (top, root) = (canonical(top), canonical(root));
        let relative = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if let Ok(inside) = root.strip_prefix(&top) {
            return Some(Self { workspace_in_repository: Some(relative(inside)), repository_in_workspace: None });
        }
        let above = top.strip_prefix(&root).ok()?;
        Some(Self { workspace_in_repository: None, repository_in_workspace: Some(relative(above)) })
    }

    fn to_workspace(&self, path: &str) -> Option<String> {
        match (&self.workspace_in_repository, &self.repository_in_workspace) {
            (Some(prefix), _) if prefix.is_empty() => Some(path.to_owned()),
            (Some(prefix), _) => path.strip_prefix(prefix.as_str())?.strip_prefix('/').map(str::to_owned),
            (None, Some(prefix)) => Some(format!("{prefix}/{path}")),
            (None, None) => None,
        }
    }

    fn to_repository(&self, path: &str) -> Option<String> {
        match (&self.workspace_in_repository, &self.repository_in_workspace) {
            (Some(prefix), _) if prefix.is_empty() => Some(path.to_owned()),
            (Some(prefix), _) => Some(format!("{prefix}/{path}")),
            (None, Some(prefix)) => path.strip_prefix(prefix.as_str())?.strip_prefix('/').map(str::to_owned),
            (None, None) => None,
        }
    }
}

/// One line on stderr: stdout may be the report.
fn summarize(report: &Report, written: Option<&Path>) {
    let counts = &report.summary.findings;
    let status = match report.status {
        RunStatus::Complete => "complete",
        RunStatus::Partial => "partial",
        RunStatus::Incomplete => "incomplete",
        RunStatus::Other => "other",
    };
    let place = written.map(|p| format!("; report in {}", p.display())).unwrap_or_default();
    ui::note(&format!(
        "Review {status}: {} error(s), {} warning(s), {} note(s){place}",
        counts.error, counts.warning, counts.note
    ));
    let accepted = report.findings.iter().filter(|f| f.suppression.is_some()).count();
    if accepted > 0 {
        ui::note(&format!("{accepted} finding(s) accepted by the baseline: kept in the report, not counted"));
    }
    if let Some(context) = &report.context {
        let status = match context.status {
            ContextStatus::Complete => "complete",
            ContextStatus::Partial => "partial",
            ContextStatus::Unavailable => "unavailable",
            ContextStatus::Other => "other",
        };
        let why = match context.status {
            ContextStatus::Unavailable => context.notes.last().map(|n| format!(": {n}")).unwrap_or_default(),
            ContextStatus::Partial => " (the report's context notes say why)".to_owned(),
            _ => String::new(),
        };
        ui::note(&format!("Context {status}, {} item(s){why}", context.items.len()));
    }
    for analyzer in
        report.analyzers.iter().filter(|a| (a.required || a.id == review::MODEL_ANALYZER) && a.message.is_some())
    {
        ui::warn(&format!("{}: {}", analyzer.id, analyzer.message.as_deref().unwrap_or_default()));
    }
    if let Some(checks) = &report.verification {
        for step in checks.steps.iter().filter(|s| s.status == "failed") {
            let optional = if step.required { "" } else { " (optional)" };
            ui::warn(&format!(
                "check `{}`{optional} of profile `{}` failed",
                visible(&step.name),
                visible(&checks.profile)
            ));
        }
    }
}

/// `git -C <dir> <args>`, stdout as text.
pub(super) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().context("cannot run git")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
