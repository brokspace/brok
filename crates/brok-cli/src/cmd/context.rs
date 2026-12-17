//! `brok context`: advice for coding agents about how to take context.
//!
//! `brok context read-policy` says whether a full read of a file should go
//! ahead or take a targeted path (ADR 0046). Advisory only: it reads metadata,
//! sends nothing and writes nothing, and fails open.

use std::io::Read;
use std::path::Path;

use anyhow::Result;
use brok_core::Workspace;
use brok_core::read_policy::{self, Decision, ReadMode, ReadRequest, Thresholds};

/// Arguments of `brok context`.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Debug, clap::Subcommand)]
enum Sub {
    /// Whether to read a file in full or take a targeted read, search or Context Pack instead (advisory).
    ReadPolicy(ReadPolicyArgs),
}

/// Arguments of `brok context read-policy`.
#[derive(Debug, clap::Args)]
pub struct ReadPolicyArgs {
    /// File to judge, relative to the workspace root or absolute.
    #[arg(long, required_unless_present = "stdin")]
    path: Option<String>,
    /// How the client reads it.
    #[arg(long, value_enum, default_value_t = Mode::Full)]
    mode: Mode,
    /// First line of a targeted read.
    #[arg(long)]
    offset: Option<u64>,
    /// Lines of a targeted read.
    #[arg(long)]
    limit: Option<u64>,
    /// Read the request as JSON from standard input: {"path", "mode", "offset", "limit"}.
    #[arg(long, conflicts_with_all = ["path", "offset", "limit"])]
    stdin: bool,
    /// Full reads above this many bytes are redirected.
    #[arg(long, default_value_t = read_policy::DEFAULT_MAX_BYTES)]
    max_bytes: u64,
    /// Full reads above this many lines are redirected.
    #[arg(long, default_value_t = read_policy::DEFAULT_MAX_LINES)]
    max_lines: u64,
    /// Print JSON (schema 1).
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Mode {
    Full,
    Range,
    Edit,
}

/// Runs `brok context`.
pub fn run(cwd: &Path, args: Args) -> Result<()> {
    match args.command {
        Sub::ReadPolicy(a) => read_policy_cmd(cwd, a),
    }
}

fn read_policy_cmd(cwd: &Path, a: ReadPolicyArgs) -> Result<()> {
    let request = if a.stdin {
        let mut text = String::new();
        // Malformed input fails open: an empty path is judged `allow`.
        let _ = std::io::stdin().read_to_string(&mut text);
        serde_json::from_str(&text).unwrap_or_default()
    } else {
        ReadRequest {
            path: a.path.unwrap_or_default(),
            mode: match a.mode {
                Mode::Full => ReadMode::Full,
                Mode::Range => ReadMode::Range,
                Mode::Edit => ReadMode::Edit,
            },
            offset: a.offset,
            limit: a.limit,
        }
    };
    // Paths are judged against the workspace root; outside a workspace, against the directory.
    let root = Workspace::discover(cwd).map_or_else(
        |_| brok_core::workspace::dunce_canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
        |ws| ws.root().to_path_buf(),
    );
    let thresholds = Thresholds { max_bytes: a.max_bytes, max_lines: a.max_lines };
    let policy = read_policy::evaluate(&root, &request, thresholds, !read_policy::disabled_by_env());
    if a.json {
        println!("{}", serde_json::to_string_pretty(&policy)?);
    } else {
        let word = match policy.decision {
            Decision::Allow => "allow",
            Decision::SuggestTargetedRead => "suggest targeted read",
            Decision::SuggestBulkRead => "suggest bulk read",
        };
        println!("{word}: {}", policy.message);
        println!("Next: {}", policy.next_action);
    }
    Ok(())
}
