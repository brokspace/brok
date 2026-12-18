//! The benchmark scenarios of brokspace/brok#71.
//!
//! Every scenario drives the real `brok` binary against a synthetic
//! workspace in a temporary directory, with an isolated user configuration.
//! Semantic search needs the embedding model (a download), so the default
//! mode is text-only and fully offline; `--semantic` opts in.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::fixture::{self, Fixture, Size};
use crate::measure::{self, Measured, Sandbox, dir_size};
use crate::provider::{Role, StubProvider};
use crate::recall;
use crate::report::{Environment, FixtureInfo, Quality, Report, SCHEMA_VERSION, Scenario, ScenarioKind, Status};
use crate::tokens;

/// Scenario names, in execution order.
pub const ALL: [&str; 20] = [
    "init",
    "index-initial",
    "index-noop",
    "index-incremental",
    "search",
    "idle-daemon",
    "review",
    "timeline",
    "insights",
    "pack-pockets",
    "multi-repo",
    "multi-workspace-idle",
    "model-cache",
    "pack-recall",
    "tokens-large-file",
    "tokens-source-test",
    "tokens-multi-file",
    "tokens-small-file",
    "tokens-debug-control",
    "llm-answer",
];

/// What to run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `brok` binary to benchmark.
    pub brok: PathBuf,
    /// Workspace size.
    pub size: Size,
    /// Include semantic search (downloads the model if it is not cached).
    pub semantic: bool,
    /// Length of the idle measurement window, in seconds.
    pub idle_secs: u64,
    /// Let `brok init` install the default `brok-agent` shard (network).
    pub with_agent: bool,
    /// Run `llm-answer`: needs `with_agent` and an LLM provider (from `config`).
    pub llm: bool,
    /// `brok.yml` keys to set after `init` (`brok config set key value`).
    pub config: Vec<(String, String)>,
    /// Run only these scenarios (empty: all).
    pub only: Vec<String>,
    /// Shared model cache.
    pub models_dir: PathBuf,
    /// A real repository for `pack-recall` instead of the synthetic one
    /// (manual runs only: large repositories are not for CI).
    pub recall_repo: Option<PathBuf>,
    /// Give the `pack-recall` workspace the history up to the split (for
    /// `pack.engine: graph`), instead of one commit.
    pub recall_history: bool,
}

struct Ctx<'a> {
    opts: &'a Options,
    sandbox: Sandbox,
}

impl Ctx<'_> {
    fn brok(&self, ws: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.opts.brok);
        cmd.arg("-C").arg(ws).args(args);
        self.sandbox.apply(&mut cmd);
        cmd
    }

    fn setup(&self, ws: &Path) -> Result<()> {
        let mut args = vec!["init", "-y", "--no-llm", "--no-index", "--no-integrations", "--skip-model"];
        if !self.opts.with_agent {
            args.push("--no-agent");
        }
        self.run_ok(ws, &args)?;
        self.configure(ws)
    }

    /// Settings applied after `init`: the mode, then the user's `--set`s.
    fn configure(&self, ws: &Path) -> Result<()> {
        if !self.opts.semantic {
            self.run_ok(ws, &["config", "set", "embeddings.enabled", "false"])?;
        }
        for (key, value) in &self.opts.config {
            self.run_ok(ws, &["config", "set", key, value])?;
        }
        Ok(())
    }

    fn run_ok(&self, ws: &Path, args: &[&str]) -> Result<()> {
        let status = self.brok(ws, args).output().with_context(|| format!("run brok {}", args.join(" ")))?;
        if !status.status.success() {
            bail!("`brok {}` failed: {}", args.join(" "), String::from_utf8_lossy(&status.stderr).trim());
        }
        Ok(())
    }
}

fn wanted(opts: &Options, name: &str) -> bool {
    opts.only.is_empty() || opts.only.iter().any(|n| n == name)
}

fn fill(s: &mut Scenario, m: &Measured) {
    s.wall_ms = Some(m.wall.as_millis() as u64);
    s.cpu_ms = Some(m.cpu_ms);
    s.cpu_percent = Some((m.cpu_percent() * 10.0).round() / 10.0);
    s.peak_rss_bytes = Some(m.peak_rss);
    s.io_read_bytes = Some(m.read_bytes);
    s.io_write_bytes = Some(m.write_bytes);
}

fn disk(s: &mut Scenario, sandbox: &Sandbox, ws: &Path) {
    let state = sandbox.state_dir(ws);
    let project = ws.join(".brokspace");
    s.index_bytes = Some(dir_size(&state.join("databases")));
    s.workspace_state_bytes = Some(dir_size(&state) + if state == project { 0 } else { dir_size(&project) });
}

fn one_shot(ctx: &Ctx<'_>, name: &str, ws: &Path, args: &[&str]) -> Result<Scenario> {
    let before = ctx.sandbox.git_calls();
    let m = measure::run_to_completion(&mut ctx.brok(ws, args))?;
    let mut s = Scenario::new(name, if m.success { Status::Passed } else { Status::Failed });
    if !m.success {
        s.reason = Some(format!("`brok {}` exited with an error", args.join(" ")));
    }
    fill(&mut s, &m);
    disk(&mut s, &ctx.sandbox, ws);
    s.git_subprocesses = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    Ok(s)
}

/// Runs the scenarios and returns the report.
pub fn run(opts: &Options) -> Result<Report> {
    let version = Command::new(&opts.brok)
        .arg("--version")
        .output()
        .with_context(|| format!("run {} --version", opts.brok.display()))?;
    let brok_version = String::from_utf8_lossy(&version.stdout).trim().to_owned();

    let base = tempfile::tempdir().context("create the benchmark directory")?;
    std::fs::create_dir_all(&opts.models_dir)?;
    let sandbox = Sandbox::create(base.path(), opts.models_dir.clone())?;
    let ctx = Ctx { opts, sandbox };

    let ws = base.path().join("ws");
    let fixture = fixture::generate(&ws, opts.size, 0)?;
    let mut scenarios: Vec<Scenario> = Vec::new();

    // 1. Fresh installation and initialization.
    let init_ok;
    {
        let mut args = vec!["init", "-y", "--no-llm", "--no-index", "--no-integrations", "--skip-model"];
        if !opts.with_agent {
            args.push("--no-agent");
        }
        let s = one_shot(&ctx, "init", &ws, &args)?;
        init_ok = s.status == Status::Passed;
        if init_ok {
            ctx.configure(&ws)?;
        }
        if opts.semantic && init_ok {
            // Not measured: a network download, and shared between runs.
            ctx.run_ok(&ws, &["model", "download"])
                .context("download the embedding model (use --models-dir to reuse one)")?;
        }
        if wanted(opts, "init") {
            scenarios.push(s);
        }
    }
    // Picking a later scenario alone still needs an index to measure.
    let index_dependents = ["index-noop", "index-incremental", "search", "idle-daemon", "review", "insights"];
    if init_ok && !wanted(opts, "index-initial") && index_dependents.iter().any(|n| wanted(opts, n)) {
        ctx.run_ok(&ws, &["index"])?;
    }
    let skip_rest = |name: &str| Scenario::skipped(name, "init failed, so nothing else could run");

    let in_the_workspace = [
        "index-initial",
        "index-noop",
        "index-incremental",
        "search",
        "idle-daemon",
        "review",
        "timeline",
        "insights",
        "pack-pockets",
    ];
    for name in in_the_workspace {
        if !wanted(opts, name) {
            continue;
        }
        if !init_ok {
            scenarios.push(skip_rest(name));
            continue;
        }
        let s = match name {
            "index-initial" => one_shot(&ctx, name, &ws, &["index"])?,
            "index-noop" => one_shot(&ctx, name, &ws, &["index"])?,
            "index-incremental" => {
                fixture::touch_one_file(&ws)?;
                one_shot(&ctx, name, &ws, &["index"])?
            }
            "search" => search(&ctx, &ws, &fixture)?,
            "review" => review(&ctx, &ws, base.path())?,
            "timeline" => timeline(&ctx, &ws, opts.size)?,
            "insights" => insights(&ctx, &ws)?,
            "pack-pockets" => pack_pockets(&ctx, &ws, &fixture, base.path())?,
            _ => idle_daemon(&ctx, &ws)?,
        };
        scenarios.push(s);
    }

    if wanted(opts, "multi-repo") {
        scenarios.push(multi_repo(&ctx, base.path())?);
    }
    if wanted(opts, "multi-workspace-idle") {
        scenarios.push(multi_workspace(&ctx, base.path())?);
    }
    if wanted(opts, "model-cache") {
        scenarios.push(if init_ok { model_cache(&ctx, &ws)? } else { skip_rest("model-cache") });
    }
    if wanted(opts, "pack-recall") {
        scenarios.push(pack_recall(&ctx, base.path())?);
    }
    if tokens::NAMES.iter().any(|n| wanted(opts, n)) {
        scenarios.extend(token_scenarios(&ctx, base.path())?.into_iter().filter(|s| wanted(opts, &s.name)));
    }
    if wanted(opts, "llm-answer") {
        scenarios.push(if !opts.llm {
            Scenario::skipped("llm-answer", "needs a configured LLM provider (`--llm`)")
        } else if !opts.with_agent {
            Scenario::skipped("llm-answer", "needs brok-agent (`--with-agent`)")
        } else if !init_ok {
            skip_rest("llm-answer")
        } else {
            llm_answer(&ctx, &ws, base.path())?
        });
    }

    let mut system = sysinfo::System::new();
    system.refresh_memory();
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        brok_version,
        environment: Environment {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            total_memory_mb: system.total_memory() / (1024 * 1024),
        },
        fixture: FixtureInfo {
            size: opts.size.as_str().to_owned(),
            files: fixture.files,
            bytes: fixture.bytes,
            repositories: fixture.repositories,
        },
        mode: if opts.semantic { "semantic" } else { "text" }.to_owned(),
        scenarios,
    })
}

fn search(ctx: &Ctx<'_>, ws: &Path, fixture: &Fixture) -> Result<Scenario> {
    let before = ctx.sandbox.git_calls();
    let mut times: Vec<u64> = Vec::new();
    let (mut cpu, mut peak, mut read, mut write) = (0, 0, 0, 0);
    let mut failed = false;
    for query in &fixture.queries {
        let mut cmd = ctx.brok(ws, &["search", "--json", "-n", "8", query]);
        let m = measure::run_to_completion(&mut cmd)?;
        failed |= !m.success;
        times.push(m.wall.as_millis() as u64);
        cpu += m.cpu_ms;
        peak = peak.max(m.peak_rss);
        read += m.read_bytes;
        write += m.write_bytes;
    }
    times.sort_unstable();
    let total: u64 = times.iter().sum();
    let mut s = Scenario::new("search", if failed { Status::Failed } else { Status::Passed });
    s.wall_ms = Some(total);
    s.cpu_ms = Some(cpu);
    s.cpu_percent = Some(if total == 0 { 0.0 } else { (cpu as f64 / total as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(peak);
    s.io_read_bytes = Some(read);
    s.io_write_bytes = Some(write);
    s.git_subprocesses = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    s.extra.insert("runs".into(), times.len() as f64);
    s.extra.insert("p50_ms".into(), percentile(&times, 50) as f64);
    s.extra.insert("p95_ms".into(), percentile(&times, 95) as f64);
    s.reason = failed.then(|| "a search exited with an error".to_owned());
    Ok(s)
}

/// Runs of `brok review --report` in the review scenario.
const REVIEW_RUNS: usize = 10;

/// `brok review --report` on a change to one function, with a current index:
/// the deterministic analyzers and the review context (brokspace/brok#170).
/// The change is undone afterwards.
fn review(ctx: &Ctx<'_>, ws: &Path, out: &Path) -> Result<Scenario> {
    let restore = fixture::change_for_review(ws)?;
    ctx.run_ok(ws, &["index"])?;
    let report = out.join("review.json");
    let report_arg = report.to_string_lossy().into_owned();
    let before = ctx.sandbox.git_calls();
    let mut times: Vec<u64> = Vec::new();
    let (mut cpu, mut peak, mut read, mut write) = (0, 0, 0, 0);
    let mut failed = false;
    for _ in 0..REVIEW_RUNS {
        let m = measure::run_to_completion(&mut ctx.brok(ws, &["review", "--report", &report_arg]))?;
        failed |= !m.success;
        times.push(m.wall.as_millis() as u64);
        cpu += m.cpu_ms;
        peak = peak.max(m.peak_rss);
        read += m.read_bytes;
        write += m.write_bytes;
    }
    let git_calls = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    restore()?;
    ctx.run_ok(ws, &["index"])?;
    times.sort_unstable();
    let total: u64 = times.iter().sum();
    let mut s = Scenario::new("review", if failed { Status::Failed } else { Status::Passed });
    s.wall_ms = Some(total);
    s.cpu_ms = Some(cpu);
    s.cpu_percent = Some(if total == 0 { 0.0 } else { (cpu as f64 / total as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(peak);
    s.io_read_bytes = Some(read);
    s.io_write_bytes = Some(write);
    s.git_subprocesses = git_calls;
    s.extra.insert("runs".into(), times.len() as f64);
    s.extra.insert("p50_ms".into(), percentile(&times, 50) as f64);
    s.extra.insert("p95_ms".into(), percentile(&times, 95) as f64);
    s.reason = failed.then(|| "a review exited with an error".to_owned());
    Ok(s)
}

/// Runs of `brok timeline` in the timeline scenario.
const TIMELINE_RUNS: usize = 10;

/// `brok timeline` on a history longer than it looks at (but for the small
/// size), with decisions whose evidence names files that history changes
/// (brokspace/brok#374).
fn timeline(ctx: &Ctx<'_>, ws: &Path, size: Size) -> Result<Scenario> {
    let commits = match size {
        Size::Small => 500,
        Size::Medium => 5_000,
        Size::Large => 25_000,
    };
    fixture::add_history(ws, commits)?;
    let shared = ws.join(".brokspace-memory");
    std::fs::create_dir_all(&shared)?;
    for n in 0..10 {
        let memory = format!(
            "---\ntitle: Decision {n}\nkind: decision\ncreated: 2023-11-15T00:00:00Z\n\
             brok_evidence:\n- file:history/file_{n}.txt\n---\n\nWhy {n}.\n"
        );
        std::fs::write(shared.join(format!("decision-{n}.md")), memory)?;
    }
    let before = ctx.sandbox.git_calls();
    let mut times: Vec<u64> = Vec::new();
    let (mut cpu, mut peak, mut read, mut write) = (0, 0, 0, 0);
    let mut failed = false;
    for _ in 0..TIMELINE_RUNS {
        let m = measure::run_to_completion(&mut ctx.brok(ws, &["timeline", "--json"]))?;
        failed |= !m.success;
        times.push(m.wall.as_millis() as u64);
        cpu += m.cpu_ms;
        peak = peak.max(m.peak_rss);
        read += m.read_bytes;
        write += m.write_bytes;
    }
    let git_calls = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    std::fs::remove_dir_all(&shared)?;
    times.sort_unstable();
    let total: u64 = times.iter().sum();
    let mut s = Scenario::new("timeline", if failed { Status::Failed } else { Status::Passed });
    s.wall_ms = Some(total);
    s.cpu_ms = Some(cpu);
    s.cpu_percent = Some(if total == 0 { 0.0 } else { (cpu as f64 / total as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(peak);
    s.io_read_bytes = Some(read);
    s.io_write_bytes = Some(write);
    s.git_subprocesses = git_calls;
    s.extra.insert("runs".into(), times.len() as f64);
    s.extra.insert("commits".into(), commits as f64);
    s.extra.insert("p50_ms".into(), percentile(&times, 50) as f64);
    s.extra.insert("p95_ms".into(), percentile(&times, 95) as f64);
    s.reason = failed.then(|| "a timeline exited with an error".to_owned());
    Ok(s)
}

/// Runs of `brok insights` in the insights scenario.
const INSIGHTS_RUNS: usize = 10;

/// `brok insights` over the indexed workspace and its history, with decisions
/// linked to some of its modules (brokspace/brok#375).
fn insights(ctx: &Ctx<'_>, ws: &Path) -> Result<Scenario> {
    ctx.run_ok(ws, &["insights", "enable"])?;
    let shared = ws.join(".brokspace-memory");
    std::fs::create_dir_all(&shared)?;
    for n in 0..10 {
        let memory = format!(
            "---\ntitle: Module {n}\nkind: decision\nbrok_evidence:\n- file:src/module_{n}/file_0.rs\n---\n\nWhy {n}.\n"
        );
        std::fs::write(shared.join(format!("module-{n}.md")), memory)?;
    }
    let before = ctx.sandbox.git_calls();
    let mut times: Vec<u64> = Vec::new();
    let (mut cpu, mut peak, mut read, mut write) = (0, 0, 0, 0);
    let mut failed = false;
    for _ in 0..INSIGHTS_RUNS {
        let m = measure::run_to_completion(&mut ctx.brok(ws, &["insights", "--json"]))?;
        failed |= !m.success;
        times.push(m.wall.as_millis() as u64);
        cpu += m.cpu_ms;
        peak = peak.max(m.peak_rss);
        read += m.read_bytes;
        write += m.write_bytes;
    }
    let git_calls = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    std::fs::remove_dir_all(&shared)?;
    ctx.run_ok(ws, &["insights", "disable"])?;
    times.sort_unstable();
    let total: u64 = times.iter().sum();
    let mut s = Scenario::new("insights", if failed { Status::Failed } else { Status::Passed });
    s.wall_ms = Some(total);
    s.cpu_ms = Some(cpu);
    s.cpu_percent = Some(if total == 0 { 0.0 } else { (cpu as f64 / total as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(peak);
    s.io_read_bytes = Some(read);
    s.io_write_bytes = Some(write);
    s.git_subprocesses = git_calls;
    s.extra.insert("runs".into(), times.len() as f64);
    s.extra.insert("p50_ms".into(), percentile(&times, 50) as f64);
    s.extra.insert("p95_ms".into(), percentile(&times, 95) as f64);
    s.reason = failed.then(|| "an insights run exited with an error".to_owned());
    Ok(s)
}

/// Pockets in the shard of `pack-pockets`: the most one shard may have (ADR 0045).
const POCKETS: usize = 10;
/// Items in each of them.
const POCKET_ITEMS: usize = 20;

/// `brok pack --json` for every fixture query, first with no pocket installed, then with a contexts shard of
/// [`POCKETS`] pockets that all apply (brokspace/brok#616). Reports both: `wall_ms` and `peak_rss_bytes` with the
/// pockets, the times and memory without them in `extra`, and the bytes the shard takes once installed.
fn pack_pockets(ctx: &Ctx<'_>, ws: &Path, fixture: &Fixture, out: &Path) -> Result<Scenario> {
    let run = |label: &str| -> Result<(Vec<u64>, u64, u64, bool)> {
        let (mut times, mut cpu, mut peak, mut failed) = (Vec::new(), 0, 0, false);
        for query in &fixture.queries {
            let m = measure::run_to_completion(&mut ctx.brok(ws, &["pack", "--json", "--", query]))
                .with_context(|| format!("brok pack, {label}"))?;
            failed |= !m.success;
            times.push(m.wall.as_millis() as u64);
            cpu += m.cpu_ms;
            peak = peak.max(m.peak_rss);
        }
        times.sort_unstable();
        Ok((times, cpu, peak, failed))
    };
    let (without, _, peak_without, failed_without) = run("no pockets")?;
    let shard = out.join("bench-pockets");
    let shard_arg = shard.to_string_lossy().into_owned();
    ctx.run_ok(
        ws,
        &["shard", "new", "bench-pockets", "--contexts-only", "--description", "Bench", "--dir", &shard_arg],
    )?;
    let contexts = shard.join("contexts");
    std::fs::remove_dir_all(&contexts)?;
    for p in 0..POCKETS {
        let pocket = contexts.join(format!("pocket-{p}"));
        std::fs::create_dir_all(pocket.join("items"))?;
        std::fs::write(
            pocket.join("POCKET.md"),
            format!(
                "---\nname: pocket-{p}\ndescription: Bench pocket {p}.\ntopics: [bench]\napplies_to:\n  languages: []\nbudget_tokens: 4000\n---\n\nBench.\n"
            ),
        )?;
        for i in 0..POCKET_ITEMS {
            let query = &fixture.queries[(p + i) % fixture.queries.len().max(1)];
            std::fs::write(
                pocket.join("items").join(format!("item-{i}.md")),
                format!(
                    "---\ntitle: Rule {i} of pocket {p}\nkind: note\n---\n\nWhen working on {query}, follow rule {i}.\n"
                ),
            )?;
        }
    }
    ctx.run_ok(ws, &["pocket", "build", &shard_arg])?;
    ctx.run_ok(ws, &["shard", "install", &shard_arg, "--yes"])?;
    let installed = ctx.sandbox.state_dir(ws).join("shards").join("bench-pockets");
    let before = ctx.sandbox.git_calls();
    let (with, cpu, peak, failed_with) = run("10 pockets")?;
    let git_calls = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    let shard_bytes = dir_size(&installed);
    ctx.run_ok(ws, &["shard", "remove", "bench-pockets"])?;
    let failed = failed_without || failed_with;
    let total: u64 = with.iter().sum();
    let mut s = Scenario::new("pack-pockets", if failed { Status::Failed } else { Status::Passed });
    s.wall_ms = Some(total);
    s.cpu_ms = Some(cpu);
    s.cpu_percent = Some(if total == 0 { 0.0 } else { (cpu as f64 / total as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(peak);
    s.git_subprocesses = git_calls;
    s.extra.insert("runs".into(), with.len() as f64);
    s.extra.insert("pockets".into(), POCKETS as f64);
    s.extra.insert("p50_ms".into(), percentile(&with, 50) as f64);
    s.extra.insert("p95_ms".into(), percentile(&with, 95) as f64);
    s.extra.insert("p50_ms_without".into(), percentile(&without, 50) as f64);
    s.extra.insert("p95_ms_without".into(), percentile(&without, 95) as f64);
    s.extra.insert("wall_ms_without".into(), without.iter().sum::<u64>() as f64);
    s.extra.insert("peak_rss_bytes_without".into(), peak_without as f64);
    s.extra.insert("shard_bytes".into(), shard_bytes as f64);
    s.reason = failed.then(|| "a pack exited with an error".to_owned());
    Ok(s)
}

/// `pack-recall`: a workspace made from a repository at a split commit,
/// indexed, then one `brok pack --json` per task taken from the commits after
/// it; the code files of each pack are scored against the files the commit
/// changed (see [`recall`]). A quality scenario: the scores are gated, the
/// time is shown.
fn pack_recall(ctx: &Ctx<'_>, base: &Path) -> Result<Scenario> {
    const NAME: &str = "pack-recall";
    let repo = match &ctx.opts.recall_repo {
        Some(repo) => repo.clone(),
        None => {
            let repo = base.join("recall.git");
            recall::synthetic_repo(&repo)?;
            repo
        }
    };
    let split = recall::default_split(&repo)?;
    let ws = base.join("recall");
    let existing = recall::snapshot(&repo, &split, &ws)?;
    let tasks = recall::tasks(&repo, &split, &existing)?;
    if tasks.is_empty() {
        return Ok(Scenario::skipped(NAME, "no usable commits after the split"));
    }
    if ctx.opts.recall_history {
        recall::with_history(&repo, &split, &ws)?;
    } else {
        fixture::git_init(&ws)?;
    }
    ctx.setup(&ws)?;
    ctx.run_ok(&ws, &["index"])?;
    let budget = recall::PACK_TOKENS.to_string();
    let stub = StubProvider::default();
    let before = ctx.sandbox.git_calls();
    let (mut wall, mut cpu, mut peak) = (0, 0, 0);
    let mut failed = 0;
    let mut scores: Vec<Quality> = Vec::new();
    for task in &tasks {
        let mut cmd = ctx.brok(&ws, &["pack", "--json", "--max-tokens", &budget, "--", &task.text]);
        let output = base.join("pack.json");
        let m = measure::run_to_completion_into(&mut cmd, Some(&output))?;
        wall += m.wall.as_millis() as u64;
        cpu += m.cpu_ms;
        peak = peak.max(m.peak_rss);
        let json = std::fs::read_to_string(&output).unwrap_or_default();
        let _ = std::fs::remove_file(&output);
        let (files, text) = match (m.success, recall::pack_files(&json)) {
            (true, Ok(found)) => found,
            _ => {
                failed += 1;
                (Vec::new(), String::new())
            }
        };
        let mut score = recall::score(&files, &task.truth);
        score.pack_tokens = stub.complete(Role::Primary, &text).input_tokens as f64;
        scores.push(score);
    }
    let mut s = Scenario::new(NAME, if failed == 0 { Status::Passed } else { Status::Failed });
    if failed > 0 {
        s.reason = Some(format!("{failed} `brok pack` runs failed"));
    }
    s.kind = Some(ScenarioKind::Quality);
    s.quality = Some(recall::mean(&scores));
    s.wall_ms = Some(wall);
    s.cpu_ms = Some(cpu);
    s.peak_rss_bytes = Some(peak);
    s.git_subprocesses = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    s.extra.insert("files".into(), existing.len() as f64);
    match pocket_recall(ctx, &ws, base, &tasks) {
        Ok((lexical, graph, noise, cases)) => {
            s.extra.insert("pocket_recall_tasks".into(), cases as f64);
            s.extra.insert("pocket_recall_noise".into(), noise);
            s.extra.insert("pocket_recall_lexical".into(), lexical);
            s.extra.insert("pocket_recall_graph".into(), graph);
        }
        Err(e) => eprintln!("pocket-recall did not run: {e:#}"),
    }
    Ok(s)
}

/// The token scenarios (brokspace/brok#628): each task asks
/// `brok context read-policy`; a redirected read becomes `brok pack --focus`
/// (with the task's files and symbols), an allowed one stays a full read. See
/// [`tokens`] for what is counted.
fn token_scenarios(ctx: &Ctx<'_>, base: &Path) -> Result<Vec<Scenario>> {
    let ws = base.join("tokens");
    tokens::generate(&ws)?;
    fixture::git_init(&ws)?;
    ctx.setup(&ws)?;
    ctx.run_ok(&ws, &["index"])?;
    let mut out = Vec::new();
    for task in tokens::tasks() {
        let full: String = task
            .files
            .iter()
            .map(|f| std::fs::read_to_string(ws.join(f)))
            .collect::<std::io::Result<Vec<_>>>()?
            .join("\n");
        let mode = match task.read_as {
            tokens::ReadAs::Full => "full",
            tokens::ReadAs::Edit => "edit",
        };
        let mut redirected = false;
        for file in &task.files {
            let o = ctx.brok(&ws, &["context", "read-policy", "--json", "--mode", mode, "--path", file]).output()?;
            let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
            redirected |= v["decision"].as_str().is_some_and(|d| d != "allow");
        }
        let mut s = Scenario::new(task.name, Status::Passed);
        s.kind = Some(ScenarioKind::Tokens);
        let routed = if redirected {
            let mut args = vec!["pack", "--json", "--focus"];
            for f in &task.files {
                args.extend(["--path", f]);
            }
            for sym in &task.symbols {
                args.extend(["--symbol", sym]);
            }
            args.extend(["--", task.prompt]);
            let output = base.join("tokens-pack.json");
            let m = measure::run_to_completion_into(&mut ctx.brok(&ws, &args), Some(&output))?;
            let json = std::fs::read_to_string(&output).unwrap_or_default();
            let _ = std::fs::remove_file(&output);
            s.wall_ms = Some(m.wall.as_millis() as u64);
            s.cpu_ms = Some(m.cpu_ms);
            s.peak_rss_bytes = Some(m.peak_rss);
            match (m.success, recall::pack_files(&json)) {
                (true, Ok((_, text))) => text,
                _ => {
                    s.status = Status::Failed;
                    s.reason = Some("`brok pack --focus` failed".into());
                    String::new()
                }
            }
        } else {
            full.clone()
        };
        s.tokens = Some(tokens::measure(&task, &full, &routed, redirected));
        s.extra.insert("files".into(), task.files.len() as f64);
        s.extra.insert("fixture_version".into(), f64::from(tokens::FIXTURE_VERSION));
        out.push(s);
    }
    Ok(out)
}

/// Tasks of the `pocket-recall` case of `pack-recall`.
const POCKET_RECALL_TASKS: usize = 20;

/// The `pocket-recall` case of `pack-recall` (brokspace/brok#619): a curated pocket with one item per task whose
/// `relates_to.paths` are the files the task changed and whose words share nothing with the task (`expected_items`:
/// that item), plus one item linked to it by `relates_to.items` that no task expects. Each task is packed with the
/// lexical and the graph engine; returns the share of expected items each pack holds, the mean number of items of
/// other tasks in a graph pack (noise), and the number of tasks.
fn pocket_recall(ctx: &Ctx<'_>, ws: &Path, base: &Path, tasks: &[recall::Task]) -> Result<(f64, f64, f64, usize)> {
    let usable = |path: &&String| !path.contains(['[', ']', '{', '}', '*', '?', '"', '\\', '!', ',']);
    let cases: Vec<(usize, Vec<&String>)> = tasks
        .iter()
        .enumerate()
        .map(|(n, task)| (n, task.truth.iter().filter(usable).take(3).collect::<Vec<_>>()))
        .filter(|(_, paths)| !paths.is_empty())
        .take(POCKET_RECALL_TASKS)
        .collect();
    if cases.is_empty() {
        bail!("no task with a usable path");
    }
    let shard = base.join("bench-pocket-recall");
    let shard_arg = shard.to_string_lossy().into_owned();
    ctx.run_ok(
        ws,
        &["shard", "new", "bench-pocket-recall", "--contexts-only", "--description", "Bench", "--dir", &shard_arg],
    )?;
    let contexts = shard.join("contexts");
    std::fs::remove_dir_all(&contexts)?;
    let pocket = contexts.join("curated");
    std::fs::create_dir_all(pocket.join("items"))?;
    std::fs::write(
        pocket.join("POCKET.md"),
        "---\nname: curated\ndescription: Bench.\ntopics: [bench]\napplies_to:\n  languages: []\nbudget_tokens: 4000\n---\n\nBench.\n",
    )?;
    for (n, paths) in &cases {
        let list = paths.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(", ");
        std::fs::write(
            pocket.join("items").join(format!("expected-{n}.md")),
            format!("---\ntitle: Qzx{n} vyk\nkind: fact\nrelates_to:\n  paths: [{list}]\n---\n\nWqv{n} jyx.\n"),
        )?;
        std::fs::write(
            pocket.join("items").join(format!("linked-{n}.md")),
            format!("---\ntitle: Kqz{n} vyw\nkind: note\nrelates_to:\n  items: [expected-{n}]\n---\n\nXqv{n} jyz.\n"),
        )?;
    }
    ctx.run_ok(ws, &["pocket", "build", &shard_arg])?;
    ctx.run_ok(ws, &["shard", "install", &shard_arg, "--yes"])?;
    let budget = recall::PACK_TOKENS.to_string();
    let mut found = [0usize; 2];
    let mut noise = 0usize;
    for (n, _) in &cases {
        let expected = format!("pocket:bench-pocket-recall/curated/expected-{n}");
        let linked = format!("pocket:bench-pocket-recall/curated/linked-{n}");
        for (slot, engine) in ["lexical", "graph"].into_iter().enumerate() {
            let out = ctx
                .brok(ws, &["pack", "--json", "--engine", engine, "--max-tokens", &budget, "--", &tasks[*n].text])
                .output()?;
            let pack: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
            let items = pack["items"].as_array().map(Vec::as_slice).unwrap_or_default();
            if items.iter().any(|item| item["ref"] == expected.as_str()) {
                found[slot] += 1;
            }
            if engine == "graph" {
                noise += items
                    .iter()
                    .filter_map(|item| item["ref"].as_str())
                    .filter(|r| r.starts_with("pocket:bench-pocket-recall/") && *r != expected && *r != linked)
                    .count();
            }
        }
    }
    ctx.run_ok(ws, &["shard", "remove", "bench-pocket-recall"])?;
    let share = |k: usize| (k as f64 / cases.len() as f64 * 1000.0).round() / 1000.0;
    Ok((share(found[0]), share(found[1]), share(noise), cases.len()))
}

/// The question of `llm-answer`: fixed, so runs compare.
const LLM_QUESTION: &str = "Which function handles the request, and what does it return?";

/// One `brok ask --json` with the token usage its provider reported. Only
/// the counts go into the report, never the question or the answer.
fn llm_answer(ctx: &Ctx<'_>, ws: &Path, out: &Path) -> Result<Scenario> {
    let events = out.join("llm-answer.jsonl");
    let before = ctx.sandbox.git_calls();
    let m = measure::run_to_completion_into(&mut ctx.brok(ws, &["ask", "--json", LLM_QUESTION]), Some(&events))?;
    let git_calls = ctx.sandbox.git_calls().zip(before).map(|(a, b)| a - b);
    let text = std::fs::read_to_string(&events).unwrap_or_default();
    let _ = std::fs::remove_file(&events);
    let mut s = Scenario::new("llm-answer", if m.success { Status::Passed } else { Status::Failed });
    let wall = m.wall.as_millis() as u64;
    s.wall_ms = Some(wall);
    s.cpu_ms = Some(m.cpu_ms);
    s.cpu_percent = Some(if wall == 0 { 0.0 } else { (m.cpu_ms as f64 / wall as f64 * 1000.0).round() / 10.0 });
    s.peak_rss_bytes = Some(m.peak_rss);
    s.io_read_bytes = Some(m.read_bytes);
    s.io_write_bytes = Some(m.write_bytes);
    s.git_subprocesses = git_calls;
    if !m.success {
        s.reason = Some("`brok ask --json` exited with an error".into());
    } else if let Some((input, output)) = token_usage(&text) {
        s.extra.insert("input_tokens".into(), input as f64);
        s.extra.insert("output_tokens".into(), output as f64);
    } else {
        s.reason = Some("the provider reported no token usage".into());
    }
    Ok(s)
}

/// `usage` of the `done` event in `brok ask --json` output, as
/// `(input_tokens, output_tokens)`.
fn token_usage(events: &str) -> Option<(u64, u64)> {
    events.lines().rev().find_map(|line| {
        let event: serde_json::Value = serde_json::from_str(line).ok()?;
        if event.get("type")?.as_str()? != "done" {
            return None;
        }
        let usage = event.get("usage")?;
        Some((usage.get("input_tokens")?.as_u64()?, usage.get("output_tokens")?.as_u64()?))
    })
}

fn percentile(sorted: &[u64], p: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() * p).div_ceil(100)).clamp(1, sorted.len()) - 1]
}

fn idle_daemon(ctx: &Ctx<'_>, ws: &Path) -> Result<Scenario> {
    let mut args = vec!["run"];
    if !ctx.opts.with_agent {
        args.push("--no-shards");
    }
    let mut cmd = ctx.brok(ws, &args);
    let mut at_start = None;
    let (m, exited) =
        measure::run_for(&mut cmd, Duration::from_secs(3), Duration::from_secs(ctx.opts.idle_secs), &mut || {
            at_start = ctx.sandbox.git_calls();
        })?;
    let mut s = Scenario::new("idle-daemon", if exited.is_none() { Status::Passed } else { Status::Failed });
    if exited.is_some() {
        s.reason = Some("`brok run` exited by itself during the idle window".into());
    }
    fill(&mut s, &m);
    disk(&mut s, &ctx.sandbox, ws);
    s.git_subprocesses = ctx.sandbox.git_calls().zip(at_start).map(|(a, b)| a - b);
    s.extra.insert("window_secs".into(), ctx.opts.idle_secs as f64);
    // `peak_rss_bytes` includes the startup scan; this is what it settles at.
    s.extra.insert("steady_rss_bytes".into(), m.final_rss as f64);
    Ok(s)
}

fn multi_repo(ctx: &Ctx<'_>, base: &Path) -> Result<Scenario> {
    let ws = base.join("multi");
    let fx = fixture::generate(&ws, ctx.opts.size, 3)?;
    ctx.setup(&ws)?;
    let mut s = one_shot(ctx, "multi-repo", &ws, &["index"])?;
    s.extra.insert("repositories".into(), fx.repositories as f64);
    s.extra.insert("files".into(), fx.files as f64);
    Ok(s)
}

fn multi_workspace(ctx: &Ctx<'_>, base: &Path) -> Result<Scenario> {
    const COUNT: usize = 3;
    let mut cmds = Vec::new();
    for n in 0..COUNT {
        let ws = base.join(format!("many-{n}"));
        fixture::generate(&ws, Size::Small, 0)?;
        ctx.setup(&ws)?;
        ctx.run_ok(&ws, &["index"])?;
        let mut args = vec!["run"];
        if !ctx.opts.with_agent {
            args.push("--no-shards");
        }
        cmds.push(ctx.brok(&ws, &args));
    }
    let m = measure::run_many_for(&mut cmds, Duration::from_secs(3), Duration::from_secs(ctx.opts.idle_secs))?;
    let mut s = Scenario::new("multi-workspace-idle", if m.success { Status::Passed } else { Status::Failed });
    if !m.success {
        s.reason = Some("a daemon exited by itself during the idle window".into());
    }
    fill(&mut s, &m);
    s.extra.insert("workspaces".into(), COUNT as f64);
    s.extra.insert("steady_rss_bytes".into(), m.final_rss as f64);
    s.extra.insert("window_secs".into(), ctx.opts.idle_secs as f64);
    Ok(s)
}

/// The shared embedding model cache, as `brok storage --json` accounts it
/// (`shared_models`): the same number a user sees. Text mode downloads no
/// model, so it is 0 there; `--semantic` measures the configured model.
fn model_cache(ctx: &Ctx<'_>, ws: &Path) -> Result<Scenario> {
    let output = ctx.brok(ws, &["storage", "--json"]).output().context("run brok storage --json")?;
    if !output.status.success() {
        let mut s = Scenario::new("model-cache", Status::Failed);
        s.reason = Some("`brok storage --json` exited with an error".into());
        return Ok(s);
    }
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("parse the output of brok storage --json")?;
    Ok(match shared_model_bytes(&report) {
        Some(bytes) => {
            let mut s = Scenario::new("model-cache", Status::Passed);
            s.model_cache_bytes = Some(bytes);
            s
        }
        None => Scenario::skipped("model-cache", "this brok does not report the shared model cache"),
    })
}

/// `shared_models.bytes` of a `brok storage --json` report: `null` means no
/// model is downloaded (0), a missing key a brok without that accounting.
fn shared_model_bytes(report: &serde_json::Value) -> Option<u64> {
    match report.get("shared_models")? {
        serde_json::Value::Null => Some(0),
        models => models.get("bytes")?.as_u64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        assert_eq!(percentile(&[], 95), 0);
        assert_eq!(percentile(&[5], 50), 5);
        let v: Vec<u64> = (1..=20).collect();
        assert_eq!(percentile(&v, 50), 10);
        assert_eq!(percentile(&v, 95), 19);
    }

    #[test]
    fn token_usage_comes_from_the_done_event() {
        let events = concat!(
            "{\"type\":\"chunk\",\"text\":\"usage\"}\n",
            "{\"type\":\"done\",\"provider\":\"p\",\"model\":\"m\",\"sources\":[],",
            "\"usage\":{\"input_tokens\":120,\"output_tokens\":30}}\n",
        );
        assert_eq!(token_usage(events), Some((120, 30)));
        assert_eq!(token_usage("{\"type\":\"done\",\"provider\":\"p\"}"), None, "not reported");
        assert_eq!(token_usage(""), None);
    }

    #[test]
    fn the_model_cache_comes_from_brok_storage() {
        use serde_json::json;
        assert_eq!(shared_model_bytes(&json!({ "shared_models": { "path": "/m", "bytes": 42 } })), Some(42));
        assert_eq!(shared_model_bytes(&json!({ "shared_models": null })), Some(0), "nothing downloaded");
        assert_eq!(shared_model_bytes(&json!({ "total_bytes": 1 })), None, "an older brok");
    }

    #[test]
    fn scenario_names_are_unique() {
        let mut names = ALL.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
    }
}
