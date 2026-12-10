//! `brok review` and `brok commit`: the built-in skills applied to your git
//! changes, on your own LLM. `brok review --report` instead writes a
//! deterministic review report ([`super::review_report`]).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::fsutil::is_credential_file;
use brok_sdk::payload::{AskRequest, SkillInvocation};
use brok_skills::Catalog;
use dialoguer::Select;

use super::ask::{self, Output};
use crate::{daemon, ui};

/// Prompt budget: the agent caps prompts at 16k characters.
const PROMPT_BUDGET: usize = 14_000;
/// Space kept for the `--stat` summary of large changes.
const MAX_STAT_CHARS: usize = 2_000;

/// Arguments of `brok review`.
#[derive(Debug, clap::Args)]
#[command(
    args_conflicts_with_subcommands = true,
    after_help = "\
With --report alone, brok reviews deterministically: no model, no network, no credentials, nothing leaves the machine. \
Exit codes: 0 nothing reaches --fail-on, 1 a finding does (or a required check failed, or an error), 2 usage \
error, 3 a required analyzer could not run. In a brok workspace with an index, the report also has the code \
around the change (`context`, from the index of the working tree). It never writes files other than the report, \
commits or pushes.

What is sent where:
  brok review                       the diff (up to 14,000 characters, without files that hold credentials) and \
four matching excerpts of the index to the LLM provider of brok.yml, through brok-agent.
  brok review --report              nothing: no model, no network.
  brok review --report --with-model the diff of the files the review read (no files that hold credentials, no \
binary, generated or large files), numbered, with secret-looking values masked, plus excerpts of the review \
context, at most 14,000 characters in all, to one provider through brok-agent: --provider, else \
llm.roles.reviewer, else llm.default. A provider on this machine (localhost) keeps it on the machine; any other \
receives it, and must be named with --provider or llm.roles.reviewer. Model findings are hypotheses: they never \
fail the run unless --fail-on-hypotheses.

`brok review baseline` keeps the list of accepted findings (made-up credentials in tests) that a review reads from \
the base revision: see `brok review baseline --help`."
)]
pub struct ReviewArgs {
    /// Manage the baseline of accepted findings (`.brokspace/review-baseline.json`).
    #[command(subcommand)]
    pub(crate) command: Option<super::review_baseline::ReviewCommand>,
    /// Review only staged changes.
    #[arg(long)]
    pub(crate) staged: bool,
    /// Review the branch against this ref (e.g. `main`) instead of local changes.
    #[arg(long, conflicts_with = "staged")]
    pub(crate) base: Option<String>,
    /// LLM provider from `llm.providers` in brok.yml (with --report, only with --with-model).
    #[arg(short, long)]
    pub(crate) provider: Option<String>,
    /// Stream JSON events, one per line (see `brok ask --json`).
    #[arg(long)]
    json: bool,
    /// Write a deterministic review report to FILE, or to stdout without one. No model is used.
    #[arg(long, value_name = "FILE", num_args = 0..=1, conflicts_with = "json")]
    pub(crate) report: Option<Option<PathBuf>>,
    /// Format of the report [default: json].
    #[arg(long, value_enum, value_name = "FORMAT", requires = "report")]
    pub(crate) format: Option<super::review_report::Format>,
    /// Review `<base>...<rev>` from git objects, without checking it out (the base defaults to HEAD).
    #[arg(long, value_name = "REV", requires = "report", conflicts_with = "staged")]
    pub(crate) head: Option<String>,
    /// Exit with 1 when a finding has this severity or a higher one [default: error].
    #[arg(long, value_enum, value_name = "SEVERITY", requires = "report")]
    pub(crate) fail_on: Option<super::review_report::FailOn>,
    /// Also run this profile of `validation.profiles` (as `brok verify` does, after approval).
    #[arg(long, value_name = "PROFILE", requires = "report")]
    pub(crate) verify: Option<String>,
    /// Approve the --verify commands for this run only (for CI).
    #[arg(short, long, requires = "verify")]
    pub(crate) yes: bool,
    /// Also ask a model for findings, through brok-agent. Sends the masked diff and context (see below).
    #[arg(long, requires = "report")]
    pub(crate) with_model: bool,
    /// Let model findings (hypotheses) that reach --fail-on fail the run too.
    #[arg(long, requires = "with_model")]
    pub(crate) fail_on_hypotheses: bool,
}

impl ReviewArgs {
    /// Whether this run writes a report: then nothing but the report is written.
    pub fn writes_report(&self) -> bool {
        self.report.is_some()
    }

    /// Whether this run leaves brok's own state alone: a report writes only the
    /// report, and `baseline` writes only the baseline file.
    pub fn is_read_only(&self) -> bool {
        self.writes_report() || self.command.is_some()
    }
}

/// Arguments of `brok commit`.
#[derive(Debug, clap::Args)]
pub struct CommitArgs {
    /// Commit without asking.
    #[arg(short, long)]
    yes: bool,
    /// Only print the suggested message.
    #[arg(long, conflicts_with = "yes")]
    print: bool,
    /// LLM provider from `llm.providers` in brok.yml.
    #[arg(short, long)]
    provider: Option<String>,
}

pub async fn review(cwd: &Path, mut args: ReviewArgs) -> Result<ExitCode> {
    if let Some(command) = args.command.take() {
        return super::review_baseline::run(cwd, command);
    }
    if args.writes_report() {
        return super::review_report::run(cwd, args).await;
    }
    ask_model(cwd, args).await.map(|()| ExitCode::SUCCESS)
}

/// `brok review` without `--report`: the diff to the `code-review` skill.
async fn ask_model(cwd: &Path, args: ReviewArgs) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let (diff_args, what) = review_target(cwd, args.base.as_deref(), args.staged)?;
    let (diff_args, left_out) = without_credentials(cwd, diff_args)?;
    report_left_out(&left_out);
    let diff = git(cwd, &diff_args)?;
    if diff.trim().is_empty() {
        let message = if left_out.is_empty() {
            format!("Nothing to review: {what} are empty.")
        } else {
            format!("Nothing to review: {what} are only in files that hold credentials, which are not sent.")
        };
        if args.json {
            println!("{}", ui::printable_json(&serde_json::json!({ "type": "chunk", "text": message }).to_string()));
            println!("{}", serde_json::json!({ "type": "done", "sources": [] }));
        } else {
            ui::step(&message);
        }
        return Ok(());
    }
    let (diff, truncated) = truncate(&diff, PROMPT_BUDGET - 600);
    let prompt = review_prompt(&what, diff, truncated);

    let skill = skill(&workspace, "code-review")?;
    let (client, _inbox) = daemon::connect_or_start(&workspace).await?;
    let request = AskRequest {
        prompt,
        provider: args.provider,
        context_chunks: Some(4),
        skill: Some(skill),
        history: Vec::new(),
        workflow: None,
    };
    ask::answer(&client, &request, Output::text_or_json(args.json), &workspace).await.map(drop)
}

/// The `git diff` to review and how to call it, or what to do first when
/// there is nothing git can compare.
fn review_target(cwd: &Path, base: Option<&str>, staged: bool) -> Result<(Vec<String>, String)> {
    let succeeds = |args: &[&str]| git(cwd, &args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>());
    if succeeds(&["rev-parse", "--is-inside-work-tree"]).is_err() {
        bail!(
            "`brok review` reviews git changes, and this folder is not in a git repository (start one with `git init`)"
        );
    }
    let has_commits = succeeds(&["rev-parse", "--quiet", "--verify", "HEAD"]).is_ok();
    let cached = || vec!["diff".into(), "--cached".into()];
    Ok(match base {
        Some(base) if has_commits => {
            (vec!["diff".into(), format!("{base}...HEAD")], format!("this branch against {base}"))
        }
        _ if has_commits && !staged => (vec!["diff".into(), "HEAD".into()], "the uncommitted changes".into()),
        _ if has_commits => (cached(), "the staged changes".into()),
        // Before the first commit only what is staged can be shown as a change.
        None if succeeds(&["diff", "--cached", "--name-only"])?.trim().is_empty() => {
            bail!("this repository has no commits yet: `git add` the files to review, then run `brok review` again")
        }
        None => (cached(), "the staged files of a repository without commits".into()),
        Some(base) => bail!(
            "this repository has no commits yet, so there is nothing to compare with {base}: run `brok review` after `git add`"
        ),
    })
}

pub async fn commit(cwd: &Path, args: CommitArgs) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let (diff_args, left_out) = without_credentials(cwd, vec!["diff".into(), "--cached".into()])?;
    report_left_out(&left_out);
    let diff = git(cwd, &diff_args)?;
    if diff.trim().is_empty() {
        if left_out.is_empty() {
            bail!("nothing is staged: `git add <files>` (or `git add -A`) first");
        }
        bail!("only files that hold credentials are staged, and they are not sent: write this message yourself");
    }
    let mut stat_args = diff_args.clone();
    stat_args.insert(1, "--stat".into());
    let stat = git(cwd, &stat_args)?;
    let (stat, _) = truncate(&stat, MAX_STAT_CHARS);
    let (diff, _) = truncate(&diff, PROMPT_BUDGET - stat.len() - 200);
    let prompt = format!("Write the commit message for this staged change.\n\n{stat}\n\n```diff\n{diff}\n```");

    let skill = skill(&workspace, "commit-message")?;
    let (client, _inbox) = daemon::connect_or_start(&workspace).await?;
    let request = AskRequest {
        prompt,
        provider: args.provider,
        context_chunks: Some(0),
        skill: Some(skill),
        history: Vec::new(),
        workflow: None,
    };
    let spinner = ui::spinner("Writing the commit message");
    let answer = ask::answer(&client, &request, Output::Silent, &workspace).await;
    spinner.finish_and_clear();
    let message = clean_message(&answer?);
    if message.is_empty() {
        bail!("the model returned an empty message");
    }

    println!("{}\n", console::style(&message).bold());
    if args.print {
        return Ok(());
    }
    let action = if args.yes {
        0
    } else if ui::interactive() {
        Select::new()
            .with_prompt("Commit with this message?")
            .items(["Commit", "Edit in your git editor, then commit", "Cancel"])
            .default(0)
            .interact()?
    } else {
        bail!("not a terminal: pass --yes to commit or --print to only print the message");
    };
    if action == 2 {
        ui::step("Cancelled");
        return Ok(());
    }

    let file = tempfile_path(&workspace);
    brok_core::fsutil::create_replacing(&file)
        .and_then(|mut created| std::io::Write::write_all(&mut created, format!("{message}\n").as_bytes()))
        .with_context(|| format!("writing {}", file.display()))?;
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(cwd).arg("commit").arg("-F").arg(&file);
    if action == 1 {
        command.arg("--edit");
    }
    let status = command.status().context("cannot run git")?;
    let _ = std::fs::remove_file(&file);
    if !status.success() {
        bail!("git commit failed");
    }
    Ok(())
}

/// `diff_args` limited so that no file holding credentials
/// ([`is_credential_file`]) reaches the model, and the files left out.
fn without_credentials(cwd: &Path, mut diff_args: Vec<String>) -> Result<(Vec<String>, Vec<String>)> {
    // Without rename detection both names of a renamed file are listed.
    let mut list = diff_args.clone();
    list.splice(1..1, ["--no-renames".into(), "--name-only".into(), "-z".into()]);
    let left_out: Vec<String> =
        git(cwd, &list)?.split('\0').filter(|path| is_credential_file(path)).map(str::to_owned).collect();
    if !left_out.is_empty() {
        diff_args.insert(1, "--no-renames".into());
        diff_args.extend(["--".into(), ":(top)".into()]);
        diff_args.extend(left_out.iter().map(|path| format!(":(top,exclude,literal){path}")));
    }
    Ok((diff_args, left_out))
}

/// On stderr, so that `--json` and `--print` output stay as they are.
fn report_left_out(files: &[String]) {
    if !files.is_empty() {
        eprintln!("Not sent to the model, because it holds credentials: {}", files.join(", "));
    }
}

/// The diff first and the instruction last: small local models follow the
/// end of a prompt best, and without "you have everything" they tend to ask
/// for the spec the skill mentions instead of reviewing.
fn review_prompt(what: &str, diff: &str, truncated: bool) -> String {
    let mut prompt = format!("These are {what}:\n\n```diff\n{diff}\n```\n\n");
    if truncated {
        prompt.push_str("The diff was truncated; say which parts you could not see.\n\n");
    }
    prompt.push_str(
        "Review this diff now. You have what you need: the diff and the workspace context. There is no \
         separate spec, so judge the code itself and check that the change is complete and consistent \
         with the code around it (for example, every place that must change together). Answer in the \
         skill's report format: findings with path:line, most severe first, then the one-line verdict. \
         Do not ask questions.",
    );
    prompt
}

fn skill(workspace: &Workspace, name: &str) -> Result<SkillInvocation> {
    let catalog = Catalog::load(workspace);
    let skill = catalog.require(name)?;
    Ok(SkillInvocation { name: skill.name.clone(), instructions: skill.instructions_with_references()? })
}

fn git(dir: &Path, args: &[String]) -> Result<String> {
    let output = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().context("cannot run git")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Cuts at a line boundary so the model never sees half a hunk header.
fn truncate(diff: &str, max: usize) -> (&str, bool) {
    if diff.len() <= max {
        return (diff, false);
    }
    let mut cut = max;
    while !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    let cut = diff[..cut].rfind('\n').unwrap_or(cut);
    (&diff[..cut], true)
}

/// Strips what small models like to add around the message, and writes what a
/// terminal would act on as escapes: it is shown, and then committed, as it is.
fn clean_message(answer: &str) -> String {
    ui::printable_block(&strip_wrapping(answer))
}

fn strip_wrapping(answer: &str) -> String {
    let mut text = answer.trim();
    if let Some(inner) = text.strip_prefix("```") {
        let inner = inner.split_once('\n').map_or(inner, |(_, rest)| rest);
        text = inner.strip_suffix("```").unwrap_or(inner).trim();
    }
    text.trim_matches(['"', '\'', '`']).trim().to_owned()
}

fn tempfile_path(workspace: &Workspace) -> std::path::PathBuf {
    workspace.paths().run.join(format!("commit-message-{}.txt", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_explains_repositories_without_commits() {
        let dir = tempfile::tempdir().unwrap();
        let error = |base, staged| format!("{:#}", review_target(dir.path(), base, staged).unwrap_err());
        // A temporary directory is not inside a repository.
        assert!(error(None, false).contains("not in a git repository"), "{}", error(None, false));
        let run = |args: &[&str]| brok_core::git::run(dir.path(), args).unwrap();
        run(&["init", "-q"]);
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
        assert!(error(None, false).contains("no commits yet: `git add`"));
        assert!(error(None, true).contains("no commits yet"));
        run(&["add", "a.rs"]);
        assert!(error(Some("main"), false).contains("nothing to compare with main"));
        for staged in [false, true] {
            let (args, what) = review_target(dir.path(), None, staged).unwrap();
            assert!(what.contains("without commits"), "{what}");
            assert!(git(dir.path(), &args).unwrap().contains("+fn a() {}"));
        }
        run(&["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "first"]);
        assert_eq!(review_target(dir.path(), None, false).unwrap().1, "the uncommitted changes");
        assert_eq!(review_target(dir.path(), None, true).unwrap().1, "the staged changes");
        assert_eq!(review_target(dir.path(), Some("HEAD"), false).unwrap().1, "this branch against HEAD");
    }

    #[test]
    fn credential_files_stay_out_of_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| brok_core::git::run(dir.path(), args).unwrap();
        run(&["init", "-q"]);
        std::fs::create_dir_all(dir.path().join("app/config")).unwrap();
        std::fs::write(dir.path().join(".env"), "TOKEN=zebra-root\n").unwrap();
        std::fs::write(dir.path().join("app/config/secrets.yml"), "token: zebra-nested\n").unwrap();
        std::fs::write(dir.path().join("app/main.rs"), "fn main() {}\n").unwrap();
        run(&["add", "-A"]);
        let staged = || vec!["diff".to_owned(), "--cached".to_owned()];
        // Also from a subdirectory: the whole change is still described.
        for from in [dir.path().to_path_buf(), dir.path().join("app/config")] {
            let (args, left_out) = without_credentials(&from, staged()).unwrap();
            assert_eq!(left_out, [".env", "app/config/secrets.yml"]);
            let diff = git(&from, &args).unwrap();
            assert!(diff.contains("+fn main() {}") && !diff.contains("zebra"), "{diff}");
            let mut stat = args.clone();
            stat.insert(1, "--stat".into());
            assert!(!git(&from, &stat).unwrap().contains(".env"));
        }
        run(&["reset", "-q", "app/main.rs"]);
        let (args, _) = without_credentials(dir.path(), staged()).unwrap();
        assert_eq!(git(dir.path(), &args).unwrap(), "");
        // Nothing to leave out: the command is the plain one.
        run(&["reset", "-q"]);
        run(&["add", "app/main.rs"]);
        assert_eq!(without_credentials(dir.path(), staged()).unwrap(), (staged(), Vec::new()));
    }

    #[test]
    fn cleans_model_noise() {
        assert_eq!(clean_message("```\nfeat(cli): add chat\n```"), "feat(cli): add chat");
        assert_eq!(clean_message("```text\nfix: x\n\nbody\n```\n"), "fix: x\n\nbody");
        assert_eq!(clean_message("\"docs: readme\""), "docs: readme");
        assert_eq!(clean_message("  chore: tidy  "), "chore: tidy");
    }

    #[test]
    fn review_prompt_ends_with_the_instruction() {
        let prompt = review_prompt("the staged changes", "+x", true);
        assert!(prompt.starts_with("These are the staged changes:\n\n```diff\n+x\n```"));
        assert!(prompt.contains("truncated"));
        assert!(prompt.ends_with("Do not ask questions."));
        // `review` reserves 600 characters of the budget for everything but the diff.
        assert!(review_prompt("this branch against origin/main", "", true).len() < 600);
    }

    #[test]
    fn truncates_at_line_boundaries() {
        let diff = "+line\n".repeat(5_000);
        let (cut, truncated) = truncate(&diff, PROMPT_BUDGET);
        assert!(truncated);
        assert!(cut.len() <= PROMPT_BUDGET);
        assert!(cut.ends_with("+line"));
        assert_eq!(truncate("small", 10), ("small", false));
    }
}
