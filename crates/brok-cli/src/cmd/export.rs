//! `brok workspace export`: what the next engineer needs to know about a
//! workspace, as one document. It reads only, and it is made to be given to
//! someone else: nothing personal unless asked for, secrets masked, and
//! paths of this machine rewritten.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use brok_core::knowledge::{Standing, Status};
use brok_core::links::Link;
use brok_core::members::Member;
use brok_core::memory::{Kind, Scope, mask_secrets, now_rfc3339};
use brok_core::{MemoryDirs, Workspace};
use brok_shard::Registry;
use brok_skills::{Catalog, SkillSource};
use serde::Serialize;

use crate::ui;

/// Arguments of `brok workspace export`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Document format.
    #[arg(long, value_enum, default_value = "md")]
    format: Format,
    /// Write to this file instead of standard output.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Replace the output file if it exists.
    #[arg(long, requires = "output")]
    force: bool,
    /// Also your private memories of this workspace (chat sessions never).
    #[arg(long)]
    include_private: bool,
    /// Also your global memories, which belong to no single workspace.
    #[arg(long)]
    include_global: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Format {
    Md,
    Json,
}

#[derive(Debug, Serialize)]
struct Document {
    schema_version: u32,
    workspace: String,
    generated: String,
    brok: &'static str,
    /// Which memory scopes are in the document.
    memory_scopes: Vec<&'static str>,
    members: Vec<Source>,
    relationships: Vec<Edge>,
    links: Vec<Source>,
    memories: Vec<Note>,
    skills: Vec<SkillEntry>,
    shards: Vec<ShardEntry>,
}

/// A member or a link: what it is and where it comes from.
#[derive(Debug, Serialize)]
struct Source {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// A git URL, or a folder relative to the workspace.
    source: String,
}

#[derive(Debug, Serialize)]
struct Edge {
    from: String,
    kind: &'static str,
    to: String,
}

#[derive(Debug, Serialize)]
struct Note {
    title: String,
    kind: &'static str,
    scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    standing: Option<Standing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status>,
    /// What asks for caution, as the Markdown shows it.
    #[serde(skip)]
    cautions: Vec<&'static str>,
    updated: String,
    tags: Vec<String>,
    body: String,
}

#[derive(Debug, Serialize)]
struct SkillEntry {
    name: String,
    source: String,
    description: String,
}

#[derive(Debug, Serialize)]
struct ShardEntry {
    name: String,
    version: String,
    description: String,
    /// As declared in its manifest, and shown when it was installed.
    permissions: Vec<String>,
}

pub fn run(workspace: &Workspace, args: &Args) -> Result<()> {
    let document = collect(workspace, args)?;
    // Descriptions of shards and skills are in it, and it goes to a terminal.
    let text = match args.format {
        Format::Md => ui::printable_block(&markdown(&document)),
        Format::Json => ui::printable_json(&serde_json::to_string_pretty(&document)?) + "\n",
    };
    let Some(path) = &args.output else {
        // A closed pipe is not an error.
        let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
        return Ok(());
    };
    if path.exists() && !args.force {
        bail!("{} exists: pass --force to replace it", path.display());
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    ui::success(&format!("Wrote {}", path.display()));
    ui::hint("read it before you share it: masking and path rewriting cannot know every secret");
    Ok(())
}

fn collect(workspace: &Workspace, args: &Args) -> Result<Document> {
    let config = workspace.config();
    let clean = Redactor::of(workspace);
    let text = |value: &str| clean.text(value);
    let source = |git: Option<&str>, path: &str| match git {
        Some(url) => text(url),
        // A folder outside this machine's layout is only its name.
        None if Path::new(path).is_absolute() => {
            Path::new(path).file_name().map_or_else(String::new, |n| text(&n.to_string_lossy()))
        }
        None => text(path),
    };

    let members = Member::all(workspace)
        .into_iter()
        .map(|m| Source {
            description: m.config.description.as_deref().map(text),
            source: source(m.config.git.as_deref(), &m.config.path),
            id: m.id,
        })
        .collect();
    let relationships = config
        .workspace
        .relationships
        .iter()
        .map(|r| Edge { from: r.from.clone(), kind: r.kind.as_str(), to: r.to.clone() })
        .collect();
    let links = Link::all(workspace)
        .into_iter()
        .map(|l| Source {
            description: l.config.description.as_deref().map(text),
            source: source(l.config.git.as_deref(), l.config.path.as_deref().unwrap_or_default()),
            id: l.name,
        })
        .collect();

    let mut scopes = vec![Scope::Shared];
    if args.include_private {
        scopes.push(Scope::Private);
    }
    if args.include_global {
        scopes.push(Scope::Global);
    }
    let memories = if config.memory.enabled {
        MemoryDirs::of(workspace.paths(), config)
            .list()
            .into_iter()
            // Chat transcripts are not knowledge to hand over.
            .filter(|m| scopes.contains(&m.scope) && m.kind != Kind::Session)
            .map(|m| Note {
                title: text(&m.title),
                kind: m.kind.as_str(),
                scope: m.scope.as_str(),
                standing: m.knowledge.standing,
                status: m.knowledge.status,
                cautions: m.knowledge.cautions(),
                updated: m.updated,
                tags: m.tags.iter().map(|t| text(t)).collect(),
                body: text(&m.body),
            })
            .collect()
    } else {
        Vec::new()
    };

    let catalog = Catalog::load(workspace);
    let skills = catalog
        .iter()
        // The built-in ones come with every brok.
        .filter(|s| s.source != SkillSource::Builtin)
        .map(|s| SkillEntry { name: s.name.clone(), source: s.source.to_string(), description: text(&s.description) })
        .collect();
    let shards = Registry::new(workspace.paths())
        .list()?
        .into_iter()
        .map(|s| ShardEntry {
            version: s.manifest.version.to_string(),
            description: text(&s.manifest.description),
            permissions: s
                .manifest
                .capability_report()
                .iter()
                .chain(&brok_shard::launch::runs_with(&s.runtime))
                .map(|line| text(line))
                .collect(),
            name: s.manifest.name,
        })
        .collect();

    Ok(Document {
        schema_version: 1,
        workspace: text(&workspace.name()),
        generated: now_rfc3339(),
        brok: env!("CARGO_PKG_VERSION"),
        memory_scopes: scopes.iter().map(|s| s.as_str()).collect(),
        members,
        relationships,
        links,
        memories,
        skills,
        shards,
    })
}

/// Rewrites this machine's paths and masks secrets.
struct Redactor {
    /// Longest first, so a folder inside the home folder is named before it.
    replacements: Vec<(String, String)>,
}

impl Redactor {
    fn of(workspace: &Workspace) -> Self {
        let mut folders = vec![(workspace.root().to_path_buf(), ".".to_owned())];
        folders.extend(Member::all(workspace).into_iter().map(|m| (m.root, format!("<{}>", m.id))));
        folders.extend(Link::all(workspace).into_iter().map(|l| (l.root, format!("<{}>", l.name))));
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        folders.extend(home.map(|home| (PathBuf::from(home), "~".to_owned())));
        let mut replacements: Vec<(String, String)> = Vec::new();
        for (folder, name) in folders {
            // As configured and as resolved (`../x`, symbolic links).
            let resolved = brok_core::workspace::dunce_canonicalize(&folder).ok();
            for path in std::iter::once(folder).chain(resolved) {
                let path = path.to_string_lossy().into_owned();
                if path.len() > 3 && Path::new(&path).is_absolute() {
                    // Both separators: Windows paths appear with either.
                    replacements.push((path.replace('\\', "/"), name.clone()));
                    replacements.push((path, name.clone()));
                }
            }
        }
        replacements.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
        Self { replacements }
    }

    fn text(&self, value: &str) -> String {
        let mut text = value.to_owned();
        for (path, name) in &self.replacements {
            text = text.replace(path, name);
        }
        mask_secrets(&other_homes(&text))
    }
}

/// Home folders of other people and machines (`/home/ana`, `/Users/ana`,
/// `C:\Users\ana`), which a note may quote.
fn other_homes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let found = ["/home/", "/Users/", r"\Users\"]
            .iter()
            .filter_map(|marker| rest.find(marker).map(|at| (at, marker.len())))
            .min();
        let Some((at, length)) = found else { break };
        // A path starts a word, or follows a drive letter. `/api/home/x` is a route.
        let before = &rest[..at];
        let drive =
            before.len() >= 2 && before.ends_with(':') && before.as_bytes()[before.len() - 2].is_ascii_alphabetic();
        let starts = drive || before.chars().next_back().is_none_or(|c| c.is_whitespace() || "\"'`(=[<".contains(c));
        let user = rest[at + length..]
            .find(|c: char| c == '/' || c == '\\' || c.is_whitespace() || "\"'`)]>,;".contains(c))
            .unwrap_or(rest.len() - at - length);
        if starts && user > 0 {
            out.push_str(if drive { &before[..before.len() - 2] } else { before });
            out.push('~');
        } else {
            out.push_str(&rest[..at + length + user]);
        }
        rest = &rest[at + length + user..];
    }
    out.push_str(rest);
    out
}

/// One line, whatever the text holds: it goes into a heading or a list.
fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn markdown(d: &Document) -> String {
    let mut out = format!(
        "# Handover: {}\n\nGenerated by brok {} on {}. Memories included: {}.\n",
        line(&d.workspace),
        d.brok,
        d.generated,
        d.memory_scopes.join(", ")
    );
    let sources = |out: &mut String, title: &str, list: &[Source]| {
        if list.is_empty() {
            return;
        }
        out.push_str(&format!("\n## {title}\n\n"));
        for s in list {
            out.push_str(&format!("- **{}** (`{}`)", s.id, line(&s.source)));
            if let Some(description) = &s.description {
                out.push_str(&format!(": {}", line(description)));
            }
            out.push('\n');
        }
    };
    sources(&mut out, "Repositories", &d.members);
    if !d.relationships.is_empty() {
        out.push_str("\n## Relationships\n\n");
        for r in &d.relationships {
            out.push_str(&format!("- {} `{}` {}\n", r.from, r.kind, r.to));
        }
    }
    sources(&mut out, "Linked workspaces", &d.links);
    out.push_str("\n## Knowledge\n");
    if d.memories.is_empty() {
        out.push_str("\nNo memories in the included scopes.\n");
    }
    for m in &d.memories {
        let cautions: String = m.cautions.iter().map(|c| format!(", {c}")).collect();
        out.push_str(&format!(
            "\n### {}\n\n{}, {}, updated {}{cautions}",
            line(&m.title),
            m.kind,
            m.scope,
            line(&m.updated)
        ));
        if !m.tags.is_empty() {
            out.push_str(&format!(", tags: {}", line(&m.tags.join(", "))));
        }
        out.push('\n');
        if !m.body.trim().is_empty() {
            // Quoted, so a note's own headings stay inside it.
            out.push('\n');
            for body_line in m.body.trim_end().lines() {
                out.push_str(if body_line.is_empty() { ">" } else { "> " });
                out.push_str(body_line);
                out.push('\n');
            }
        }
    }
    if !d.skills.is_empty() {
        out.push_str("\n## Skills of this workspace\n\n");
        for s in &d.skills {
            out.push_str(&format!("- **{}** ({}): {}\n", s.name, s.source, line(&s.description)));
        }
    }
    if !d.shards.is_empty() {
        out.push_str("\n## Shards\n");
        for s in &d.shards {
            out.push_str(&format!("\n### {} {}\n\n{}\n\n```text\n", s.name, s.version, line(&s.description)));
            for permission in &s.permissions {
                out.push_str(permission);
                out.push('\n');
            }
            out.push_str("```\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::other_homes;

    #[test]
    fn home_folders_are_hidden_and_routes_are_kept() {
        for (input, expected) in [
            ("see /home/ana/work/api.rs", "see ~/work/api.rs"),
            ("`/Users/bob` and (/home/li/x)", "`~` and (~/x)"),
            (r"open C:\Users\Ana\repo\a.cs now", r"open ~\repo\a.cs now"),
            ("GET /api/home/list returns the home page", "GET /api/home/list returns the home page"),
            ("/home/ and nothing", "/home/ and nothing"),
        ] {
            assert_eq!(other_homes(input), expected, "{input}");
        }
    }
}
