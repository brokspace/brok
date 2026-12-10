//! `brok review baseline`: keeps the list of findings a person accepted, such
//! as made-up credentials in tests
//! ([ADR 0028](https://github.com/brokspace/brok/blob/staging/docs/adr/0028-review-gate-accepted-findings-baseline.md)).
//!
//! The file is `.brokspace/review-baseline.json` at the top of the
//! repository. A review reads it from the base revision, never from the
//! change under review, so what this command writes takes effect once it is
//! merged into the base branch.
//!
//! Acceptance is always a deliberate act: a finding is accepted by naming it
//! (`--accept <id>`) or by choosing it in a terminal, nothing is accepted by
//! default and there is no "accept everything". Nothing is written without
//! `--yes` or a confirmation in a terminal.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use brok_core::review::{
    self, BASELINE_PATH, Baseline, BaselineError, Candidate, Diff, MAX_BASELINE_BYTES, Options, Report, Source, Target,
    TargetKind,
};
use brok_core::verify::visible;
use dialoguer::{Confirm, Input, MultiSelect};

use super::review_report::{commit, diff_args, git, usage};
use crate::ui;

/// Findings listed in a preview before the rest is summarized.
const PREVIEW_ROWS: usize = 200;
/// Hex digits of the id of a finding, as shown and as accepted at least.
const ID_DIGITS: usize = 12;
const MIN_ID_DIGITS: usize = 8;

/// What follows `brok review`.
#[derive(Debug, clap::Subcommand)]
pub enum ReviewCommand {
    /// Keep the accepted findings a review does not count.
    Baseline(BaselineArgs),
}

/// Arguments of `brok review baseline`.
#[derive(Debug, clap::Args)]
#[command(after_help = "\
The baseline is a file of fingerprints, not of values: a fingerprint binds a finding to its rule, its file and the text of its \
line, salted and stretched, so a replaced secret, or the same secret in another file, is a new finding. A review reads \
the baseline from its base revision (the base branch of a pull request), so a change cannot accept its own findings: \
merge the baseline into the base branch first. Only `secrets/secret-value` and `secrets/private-key` findings can be \
accepted. Credential files and model findings never are.

Typical use:
  brok review baseline init                     what would be accepted: a preview, nothing is written
  brok review baseline init --accept 3f9a1c2b4d5e --reason 'made-up token of the auth tests' --yes
  brok review baseline list
  brok review baseline check
  brok review baseline update --remove-stale --yes

Exit codes: 0 done (or a preview), 1 the baseline is invalid or has stale entries (check) or cannot be used, 2 usage error.")]
pub struct BaselineArgs {
    #[command(subcommand)]
    command: BaselineCommand,
}

#[derive(Debug, clap::Subcommand)]
enum BaselineCommand {
    /// Create the baseline from findings you choose. Without --accept, in a terminal you pick them; otherwise it only previews.
    Init(Maintain),
    /// Add findings you choose, and remove entries that are obsolete or that you name.
    Update(Maintain),
    /// Show the accepted findings: fingerprint, rule, path and reason. Never a value.
    List(List),
    /// Validate the baseline and look for stale entries (no finding matches them any more).
    Check(Check),
}

/// Which revision is scanned for findings.
#[derive(Debug, clap::Args)]
struct Scan {
    /// The revision whose files are scanned (the whole tree, as one change from nothing) [default: HEAD].
    #[arg(long, value_name = "REV")]
    rev: Option<String>,
    /// Scan only these paths (git pathspecs relative to the top of the repository). Entries outside them are not judged stale.
    #[arg(long, value_name = "PATH")]
    path: Vec<String>,
}

#[derive(Debug, clap::Args)]
struct Maintain {
    #[command(flatten)]
    scan: Scan,
    /// Accept the new finding with this id (the first 8 to 12 digits the preview shows). Repeatable.
    #[arg(long, value_name = "ID", conflicts_with = "json")]
    accept: Vec<String>,
    /// Remove the entry with this fingerprint (or its first 8 to 12 digits). Repeatable.
    #[arg(long, value_name = "ID", conflicts_with = "json")]
    remove: Vec<String>,
    /// Remove every entry that no finding matches any more.
    #[arg(long, conflicts_with = "json")]
    remove_stale: bool,
    /// Why the findings of --accept are accepted (one line, no secrets).
    #[arg(long, value_name = "TEXT", requires = "accept")]
    reason: Option<String>,
    /// Write without asking. Only what --accept, --remove and --remove-stale name is changed.
    #[arg(short, long, conflicts_with = "json")]
    yes: bool,
    /// Print the preview as JSON (for scripts and reviews) and write nothing.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, clap::Args)]
struct List {
    /// Read the baseline as committed in this revision instead of the working tree.
    #[arg(long, value_name = "REV")]
    at: Option<String>,
}

#[derive(Debug, clap::Args)]
struct Check {
    #[command(flatten)]
    scan: Scan,
    /// Read the baseline as committed in this revision (what a review of it would trust) instead of the working tree.
    #[arg(long, value_name = "REV")]
    at: Option<String>,
    /// Do not scan for stale entries (large repositories).
    #[arg(long, conflicts_with = "allow_stale")]
    no_stale: bool,
    /// Stale entries are reported but do not fail the check.
    #[arg(long)]
    allow_stale: bool,
}

pub fn run(cwd: &Path, command: ReviewCommand) -> Result<ExitCode> {
    let top = toplevel(cwd)?;
    let ReviewCommand::Baseline(args) = command;
    match args.command {
        BaselineCommand::Init(args) => maintain(&top, args, true),
        BaselineCommand::Update(args) => maintain(&top, args, false),
        BaselineCommand::List(args) => list(&top, &args),
        BaselineCommand::Check(args) => check(&top, args),
    }
}

fn toplevel(cwd: &Path) -> Result<PathBuf> {
    let Ok(top) = git(cwd, &["rev-parse", "--show-toplevel"]) else {
        bail!("the review baseline belongs to a git repository, and this folder is not in one");
    };
    Ok(PathBuf::from(top.trim_end_matches(['\n', '\r'])))
}

// ---------------------------------------------------------------------------
// Reading.

/// What the baseline file holds.
enum Loaded {
    Missing,
    Found(Baseline, String),
    Invalid(BaselineError),
}

/// The baseline in the working tree, or in `at`.
fn load(top: &Path, at: Option<&str>) -> Result<Loaded, String> {
    if let Some(rev) = at {
        let id = commit(top, rev)?;
        return Ok(match Baseline::read_committed(top, &id) {
            Ok(None) => Loaded::Missing,
            Ok(Some(baseline)) => {
                let text = baseline.to_json();
                Loaded::Found(baseline, text)
            }
            Err(e) => Loaded::Invalid(e),
        });
    }
    let path = top.join(BASELINE_PATH);
    match brok_core::fsutil::not_a_link(&path).and_then(|()| std::fs::metadata(&path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(e) => return Ok(Loaded::Invalid(BaselineError::Read(format!("{BASELINE_PATH}: {e}")))),
        Ok(meta) if !meta.is_file() => {
            return Ok(Loaded::Invalid(BaselineError::Read(format!("{BASELINE_PATH} is not a regular file"))));
        }
        Ok(meta) if meta.len() > MAX_BASELINE_BYTES => {
            return Ok(Loaded::Invalid(BaselineError::Invalid(format!("larger than {MAX_BASELINE_BYTES} bytes"))));
        }
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {BASELINE_PATH}: {e}"))?;
    Ok(match Baseline::parse(&text) {
        Ok(baseline) => Loaded::Found(baseline, text),
        Err(e) => Loaded::Invalid(e),
    })
}

/// The empty tree of this repository's hash algorithm.
fn empty_tree(top: &Path) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(top)
        .args(["hash-object", "-t", "tree", "--stdin"])
        .stdin(std::process::Stdio::null())
        .output()
        .context("cannot run git")?;
    if !output.status.success() {
        bail!("git hash-object failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The deterministic findings of every file of `rev` (or of `paths`), as one
/// change from nothing, with the diff they are about.
fn scan(top: &Path, scan: &Scan) -> Result<Result<(Report, Diff), String>> {
    let rev = scan.rev.as_deref().unwrap_or("HEAD");
    let id = match commit(top, rev) {
        Ok(id) => id,
        Err(message) => return Ok(Err(message)),
    };
    for path in &scan.path {
        if path.is_empty() || path.starts_with('-') || path.chars().any(char::is_control) {
            return Ok(Err(format!("not a path: {:?}", visible(path))));
        }
    }
    let mut command = diff_args(&[empty_tree(top)?, id.clone()]);
    command.extend(scan.path.iter().map(|p| format!(":(top){p}")));
    let text = git(top, &command.iter().map(String::as_str).collect::<Vec<_>>())?;
    let diff = Diff::parse(&text).context("git printed a diff brok cannot read")?;
    let target =
        Target { kind: TargetKind::Range, base: None, head: Some(id.clone()), repository: None, pull_request: None };
    let source = Source::Commit { root: top.to_path_buf(), commit: id };
    let report = review::analyze(&diff, &source, target, Options::default());
    Ok(Ok((report, diff)))
}

// ---------------------------------------------------------------------------
// init and update.

fn short(fingerprint: &str) -> &str {
    let digits = fingerprint.strip_prefix("sha256:").unwrap_or(fingerprint);
    &digits[..digits.len().min(ID_DIGITS)]
}

/// The one of `fingerprints` that starts with `id`.
fn resolve<'a>(id: &str, fingerprints: &[&'a str], what: &str) -> Result<&'a str, String> {
    let digits = id.strip_prefix("sha256:").unwrap_or(id).to_ascii_lowercase();
    if digits.len() < MIN_ID_DIGITS || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "`{}` is not an id: use the first {MIN_ID_DIGITS} to {ID_DIGITS} digits the preview shows",
            visible(id)
        ));
    }
    let found: Vec<&str> = fingerprints
        .iter()
        .copied()
        .filter(|f| f.strip_prefix("sha256:").unwrap_or(f).starts_with(digits.as_str()))
        .collect();
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no {what} has the id `{}`", visible(id))),
        _ => Err(format!("the id `{}` is ambiguous: use more digits", visible(id))),
    }
}

fn place(path: &str, line: Option<u32>) -> String {
    ui::printable(&match line {
        Some(line) => format!("{path}:{line}"),
        None => path.to_owned(),
    })
}

fn maintain(top: &Path, args: Maintain, init: bool) -> Result<ExitCode> {
    let loaded = match load(top, None) {
        Ok(loaded) => loaded,
        Err(message) => return usage(&message),
    };
    let mut baseline = match loaded {
        Loaded::Missing => Baseline::new()?,
        Loaded::Found(_, _) if init => {
            return usage(&format!("{BASELINE_PATH} exists already: add to it with `brok review baseline update`"));
        }
        Loaded::Found(baseline, _) => baseline,
        Loaded::Invalid(e) => {
            ui::error(&format!(
                "{e}. Fix it (`brok review baseline check` says what is wrong) or restore it from git before changing it."
            ));
            return Ok(ExitCode::FAILURE);
        }
    };
    let exists = top.join(BASELINE_PATH).exists();
    let (report, diff) = match scan(top, &args.scan)? {
        Ok(scanned) => scanned,
        Err(message) => return usage(&message),
    };
    let candidates = baseline.candidates(&report, &diff);
    let new: Vec<&Candidate> = candidates.iter().filter(|c| !c.accepted).collect();
    let held: BTreeSet<&str> = candidates.iter().filter(|c| c.accepted).map(|c| c.fingerprint.as_str()).collect();
    // With a narrower scan an entry may be fine and simply out of sight.
    let stale: Vec<&review::Entry> = if args.scan.path.is_empty() {
        baseline.findings.iter().filter(|e| !held.contains(e.fingerprint.as_str())).collect()
    } else {
        Vec::new()
    };

    if args.json {
        println!("{}", ui::printable_json(&preview_json(&report, &new, held.len(), &stale)));
        return Ok(ExitCode::SUCCESS);
    }

    show_preview(&new, held.len(), &stale, new.len() > PREVIEW_ROWS);

    // What was asked for, by id.
    let new_ids: Vec<&str> = new.iter().map(|c| c.id.as_str()).collect();
    let entry_ids: Vec<&str> = baseline.findings.iter().map(|e| e.fingerprint.as_str()).collect();
    let mut accept: Vec<&Candidate> = Vec::new();
    for id in &args.accept {
        match resolve(id, &new_ids, "new finding") {
            Ok(found) => {
                if let Some(c) = new.iter().find(|c| c.id == found)
                    && !accept.iter().any(|a| a.id == found)
                {
                    accept.push(c);
                }
            }
            Err(message) => return usage(&format!("{message} (run without --accept to see the new findings)")),
        }
    }
    let mut remove: BTreeSet<String> = BTreeSet::new();
    for id in &args.remove {
        match resolve(id, &entry_ids, "entry") {
            Ok(fingerprint) => {
                remove.insert(fingerprint.to_owned());
            }
            Err(message) => return usage(&message),
        }
    }
    if args.remove_stale {
        remove.extend(stale.iter().map(|e| e.fingerprint.clone()));
    }
    let mut reason = args.reason.clone();

    let asked = !args.accept.is_empty() || !args.remove.is_empty() || args.remove_stale;
    let mut confirmed = args.yes;
    if !asked {
        if !ui::interactive() {
            ui::hint(
                "Nothing is changed without a choice. Accept a finding with `--accept <id> --yes`, remove obsolete entries with `--remove-stale --yes`, or run this in a terminal to choose.",
            );
            return Ok(ExitCode::SUCCESS);
        }
        let (chosen, why) = choose(&new)?;
        accept = chosen;
        reason = why;
        if !stale.is_empty() {
            let prompt =
                format!("Remove the {} stale entr{}?", stale.len(), if stale.len() == 1 { "y" } else { "ies" });
            if Confirm::new().with_prompt(prompt).default(false).interact()? {
                remove.extend(stale.iter().map(|e| e.fingerprint.clone()));
            }
        }
    }

    if accept.is_empty() && remove.is_empty() {
        ui::step("Nothing to change.");
        return Ok(ExitCode::SUCCESS);
    }

    println!();
    ui::header("Changes");
    for c in &accept {
        println!("  + {}  {}  {}", c.id, c.rule_id, place(&c.path, c.line));
    }
    for fingerprint in &remove {
        if let Some(e) = baseline.findings.iter().find(|e| &e.fingerprint == fingerprint) {
            println!("  - {}  {}  {}", short(&e.fingerprint), e.rule, place(&e.path, None));
        }
    }
    if let Some(reason) = &reason {
        println!("  reason: {}", ui::printable(reason));
    }
    if !confirmed {
        if !ui::interactive() {
            return usage("not a terminal: pass --yes to write these changes");
        }
        let prompt = format!("Write {} change(s) to {BASELINE_PATH}?", accept.len() + remove.len());
        confirmed = Confirm::new().with_prompt(prompt).default(false).interact()?;
    }
    if !confirmed {
        ui::step("Cancelled: nothing was written.");
        return Ok(ExitCode::SUCCESS);
    }

    for fingerprint in &remove {
        baseline.remove(fingerprint);
    }
    for c in &accept {
        if let Err(e) = baseline.add(c, reason.as_deref()) {
            return usage(&e.to_string());
        }
    }
    baseline.validate().context("the changed baseline breaks its own rules; please report this bug")?;
    let path = top.join(BASELINE_PATH);
    brok_core::fsutil::write_atomic(&path, baseline.to_json().as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    ui::success(&format!(
        "{} {BASELINE_PATH}: {} accepted finding(s), {} added, {} removed",
        if exists { "Updated" } else { "Wrote" },
        baseline.findings.len(),
        accept.len(),
        remove.len()
    ));
    if git(top, &["check-ignore", "-q", BASELINE_PATH]).is_ok() {
        ui::warn(&format!(
            "git ignores {BASELINE_PATH}: a review reads it from the base revision, so it must be committed"
        ));
    }
    ui::hint(
        "Commit it and merge it into the base branch. A review reads the baseline from its base revision, so a pull request cannot accept its own findings.",
    );
    Ok(ExitCode::SUCCESS)
}

/// In a terminal: the findings to accept (none are chosen to begin with) and why.
fn choose<'a>(new: &[&'a Candidate]) -> Result<(Vec<&'a Candidate>, Option<String>)> {
    if new.is_empty() {
        return Ok((Vec::new(), None));
    }
    let labels: Vec<String> = new
        .iter()
        .map(|c| {
            let evidence = c.evidence.first().map(|e| ui::printable(e)).unwrap_or_default();
            format!("{}  {}  {}", c.id, place(&c.path, c.line), evidence)
        })
        .collect();
    let picked = MultiSelect::new()
        .with_prompt("Accept which findings? (space selects, enter confirms; look at each one first)")
        .items(&labels)
        .interact()?;
    if picked.is_empty() {
        return Ok((Vec::new(), None));
    }
    let reason: String = Input::new()
        .with_prompt("Why are they accepted (a made-up value, not a real secret)?")
        .allow_empty(true)
        .interact_text()?;
    let reason = Some(reason.trim().to_owned()).filter(|r| !r.is_empty());
    Ok((picked.into_iter().map(|i| new[i]).collect(), reason))
}

fn show_preview(new: &[&Candidate], held: usize, stale: &[&review::Entry], cut: bool) {
    ui::header(&format!("New findings, not accepted ({})", new.len()));
    for c in new.iter().take(PREVIEW_ROWS) {
        let evidence = c.evidence.first().map(|e| ui::printable(e)).unwrap_or_default();
        println!("  {}  {}  {}  {evidence}", c.id, c.rule_id, place(&c.path, c.line));
    }
    if cut {
        println!("  ... and {} more: narrow the scan with --path", new.len() - PREVIEW_ROWS);
    }
    println!("Already accepted and still found: {held}");
    if !stale.is_empty() {
        ui::header(&format!("Stale entries ({}): no finding matches them", stale.len()));
        for e in stale {
            println!("  {}  {}  {}", short(&e.fingerprint), e.rule, place(&e.path, None));
        }
    }
}

fn preview_json(report: &Report, new: &[&Candidate], held: usize, stale: &[&review::Entry]) -> String {
    let revision = report.target.head.clone();
    serde_json::json!({
        "baseline": BASELINE_PATH,
        "revision": revision,
        "accepted_and_found": held,
        "new": new.iter().map(|c| serde_json::json!({
            "id": c.id,
            "fingerprint": c.fingerprint,
            "rule": c.rule_id,
            "path": c.path,
            "line": c.line,
            "evidence": c.evidence,
        })).collect::<Vec<_>>(),
        "stale": stale.iter().map(|e| serde_json::json!({
            "fingerprint": e.fingerprint,
            "rule": e.rule,
            "path": e.path,
            "reason": e.reason,
        })).collect::<Vec<_>>(),
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// list and check.

fn list(top: &Path, args: &List) -> Result<ExitCode> {
    match load(top, args.at.as_deref()) {
        Err(message) => usage(&message),
        Ok(Loaded::Missing) => {
            ui::step(&format!("No baseline ({BASELINE_PATH}): no finding is accepted."));
            Ok(ExitCode::SUCCESS)
        }
        Ok(Loaded::Invalid(e)) => {
            ui::error(&format!("{e}. `brok review baseline check` says more."));
            Ok(ExitCode::FAILURE)
        }
        Ok(Loaded::Found(baseline, _)) => {
            let mut entries: Vec<_> = baseline.findings.iter().collect();
            entries.sort_by(|a, b| (&a.path, &a.rule, &a.fingerprint).cmp(&(&b.path, &b.rule, &b.fingerprint)));
            ui::header(&format!("{} accepted finding(s)", entries.len()));
            for e in entries {
                let reason = e.reason.as_deref().map(|r| format!("  {}", ui::printable(r))).unwrap_or_default();
                println!("{}  {}  {}{reason}", e.fingerprint, e.rule, place(&e.path, None));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn check(top: &Path, args: Check) -> Result<ExitCode> {
    let (baseline, _) = match load(top, args.at.as_deref()) {
        Err(message) => return usage(&message),
        Ok(Loaded::Missing) => {
            ui::step(&format!("No baseline ({BASELINE_PATH}): no finding is accepted. Nothing to check."));
            return Ok(ExitCode::SUCCESS);
        }
        Ok(Loaded::Invalid(e)) => {
            ui::error(&format!("{e}"));
            ui::hint(
                "A review with this baseline accepts no finding and is incomplete. Restore the file from git, or fix the entry named above.",
            );
            return Ok(ExitCode::FAILURE);
        }
        Ok(Loaded::Found(baseline, text)) => (baseline, text),
    };
    if args.no_stale {
        ui::success(&format!(
            "{BASELINE_PATH} is valid: {} entr{}.",
            baseline.findings.len(),
            plural(baseline.findings.len())
        ));
        return Ok(ExitCode::SUCCESS);
    }
    let (report, diff) = match scan(top, &args.scan)? {
        Ok(scanned) => scanned,
        Err(message) => return usage(&message),
    };
    let held: BTreeSet<String> =
        baseline.candidates(&report, &diff).into_iter().filter(|c| c.accepted).map(|c| c.fingerprint).collect();
    let stale: Vec<_> = if args.scan.path.is_empty() {
        baseline.findings.iter().filter(|e| !held.contains(&e.fingerprint)).collect()
    } else {
        Vec::new()
    };
    if stale.is_empty() {
        ui::success(&format!(
            "{BASELINE_PATH} is valid: {} entr{}, none stale.",
            baseline.findings.len(),
            plural(baseline.findings.len())
        ));
        return Ok(ExitCode::SUCCESS);
    }
    let rev = args.scan.rev.as_deref().unwrap_or("HEAD");
    ui::header(&format!("{} stale entr{}: no finding of {} matches", stale.len(), plural(stale.len()), visible(rev)));
    for e in &stale {
        println!("  {}  {}  {}", short(&e.fingerprint), e.rule, place(&e.path, None));
    }
    ui::hint(
        "Remove them with `brok review baseline update --remove-stale --yes`. An entry also looks stale when the line changed (accept it again) or the file is generated, binary or too large to be read.",
    );
    if args.allow_stale {
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::FAILURE)
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "y" } else { "ies" }
}
