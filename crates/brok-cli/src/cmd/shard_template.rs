//! Versioned templates for `brok shard new` (brokspace/brok#625).
//!
//! Code that can be produced deterministically should not cost an LLM call.
//! Each template has an id and a version; the embedded ones are rendered
//! here from named slots only (name, description, topics), offline and byte
//! for byte the same on every run. With no `--template`, `brok shard new`
//! keeps its old behaviour: `rust` clones brokspace/brok-shard-template and
//! `--skills-only` is the `skills` template.
//!
//! A new kind of project is a new entry in [`TEMPLATES`], not a second
//! scaffolder (the `contexts` template of brokspace/brok#613 lands here).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use brok_sdk::{Topic, TopicPattern};
use serde::Serialize;

/// A template `brok shard new --template` accepts.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Template {
    /// What `--template` takes.
    pub id: &'static str,
    /// Bumped whenever the files it writes change.
    pub version: u32,
    /// One line for `brok shard templates`.
    pub description: &'static str,
    /// Rendered by brok itself: no network, and `--dry-run` can show it.
    pub embedded: bool,
}

/// Every template, the default first.
pub const TEMPLATES: &[Template] = &[
    Template {
        id: "rust",
        version: 1,
        description: "Rust shard cloned from brokspace/brok-shard-template (the default, needs git and network)",
        embedded: false,
    },
    Template {
        id: "skills",
        version: 1,
        description: "Skill shard: shard.json and skills/ only, nothing to build (same as --skills-only)",
        embedded: true,
    },
    Template {
        id: "rust-minimal",
        version: 1,
        description: "Smallest Rust shard on brok-sdk: one handler, typed payloads, tests, no permissions",
        embedded: true,
    },
    Template {
        id: "contexts",
        version: 1,
        description: "Contexts shard: shard.json and one Pocket Context, nothing to build (same as --contexts-only)",
        embedded: true,
    },
];

/// The template called `id`, or an error listing the known ones.
pub fn find(id: &str) -> Result<&'static Template> {
    TEMPLATES.iter().find(|t| t.id == id).with_context(|| {
        let known: Vec<_> = TEMPLATES.iter().map(|t| t.id).collect();
        format!("no template `{id}`; pick one of: {} (see `brok shard templates`)", known.join(", "))
    })
}

/// The `brok-sdk` version requirement generated Rust shards build against:
/// the one brok itself uses.
pub const SDK_REQUIREMENT: &str = "0.6";

/// The named slots a template is filled from. Nothing else reaches it.
#[derive(Debug, Clone)]
pub struct Slots {
    pub name: String,
    pub description: String,
    /// Topic patterns the shard subscribes to.
    pub subscribes: Vec<String>,
    /// Topics the shard publishes; each gets a typed payload.
    pub publishes: Vec<String>,
    /// Permissions asked for by name. Empty: none at all.
    pub grants: Grants,
}

/// The permissions a `rust-minimal` shard asks for, each given on purpose. Broad grants (the whole workspace, paths
/// outside it, every variable) are refused: write them in `shard.json` by hand if a shard really needs them.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Grants {
    /// Workspace-relative path the shard may read (repeatable).
    #[arg(long = "read", value_name = "PATH")]
    pub read: Vec<String>,
    /// Workspace-relative path the shard may write (repeatable).
    #[arg(long = "write", value_name = "PATH")]
    pub write: Vec<String>,
    /// Let the shard open network connections.
    #[arg(long)]
    pub network: bool,
    /// Executable the shard may spawn, by name, e.g. `git` (repeatable).
    #[arg(long = "process", value_name = "PROGRAM")]
    pub process: Vec<String>,
    /// Environment variable passed to the shard (repeatable; `PREFIX_*` allowed, `*` alone is not).
    #[arg(long = "env", value_name = "VAR")]
    pub env: Vec<String>,
}

impl Grants {
    /// Whether nothing is granted.
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty() && !self.network && self.process.is_empty() && self.env.is_empty()
    }

    fn validate(&self) -> Result<()> {
        for (flag, paths) in [("--read", &self.read), ("--write", &self.write)] {
            for path in paths {
                let p = Path::new(path);
                let broad = path.is_empty()
                    || matches!(path.trim_end_matches('/'), "" | "." | "*" | "**")
                    || p.is_absolute()
                    || path.starts_with('/')
                    || path.starts_with('~')
                    || p.components().any(|c| matches!(c, std::path::Component::ParentDir));
                if broad {
                    bail!("{flag} `{path}`: give a path inside the workspace, not the whole of it or one outside");
                }
            }
        }
        for program in &self.process {
            if program.is_empty() || program.contains(['/', '\\', ' ']) {
                bail!("--process `{program}`: give the program's name, as found on PATH (e.g. `git`)");
            }
        }
        for var in &self.env {
            let name = var.trim_start_matches('*').trim_end_matches('*');
            let both_ends = var.starts_with('*') && var.ends_with('*');
            let ok = !(name.is_empty() || both_ends) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !ok {
                bail!("--env `{var}`: give a variable name, or one prefix or suffix wildcard (`ACME_*`)");
            }
        }
        Ok(())
    }
}

impl Slots {
    /// Checks the topics before anything is written.
    pub fn validate(&self) -> Result<()> {
        if self.subscribes.is_empty() {
            bail!("a shard needs at least one --subscribe topic");
        }
        for pattern in &self.subscribes {
            TopicPattern::new(pattern.as_str()).with_context(|| format!("--subscribe `{pattern}`"))?;
        }
        let mut types = Vec::new();
        for topic in &self.publishes {
            Topic::new(topic.as_str()).with_context(|| format!("--publish `{topic}`"))?;
            let ty = type_name(topic);
            if types.contains(&ty) {
                bail!("--publish `{topic}` gives the payload type `{ty}` twice; rename one of the topics");
            }
            types.push(ty);
        }
        self.grants.validate()
    }
}

/// A file a template writes, relative to the new shard's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct File {
    pub path: String,
    pub content: String,
}

/// Writes the `contexts` template into `target` (which must not exist): a `shard.json` with `contexts`, a README and
/// the pocket `contexts/example` from `brok pocket new`, with its `pocket.json` built. Nothing to build or run.
pub fn contexts(name: &str, target: &Path, description: Option<&str>) -> Result<()> {
    let description = description.map_or_else(
        || format!("Pocket Contexts of {name}: curated notes, decisions and facts for coding agents"),
        str::to_owned,
    );
    let manifest = serde_json::json!({
        "$schema": "https://raw.githubusercontent.com/brokspace/brok-sdk/main/shard.schema.json",
        "name": name,
        "version": "0.1.0",
        "description": description,
        "license": "MIT",
        "contexts": ["contexts"],
    });
    let manifest = serde_json::to_string_pretty(&manifest)? + "\n";
    brok_sdk::ShardManifest::from_json(&manifest).context("the rendered shard.json is not valid")?;
    std::fs::create_dir_all(target).with_context(|| format!("creating {}", target.display()))?;
    std::fs::write(target.join("shard.json"), manifest)?;
    std::fs::write(
        target.join("README.md"),
        format!(
            "# {name}\n\nPocket Contexts for [Brokspace](https://github.com/brokspace/brok): small, curated notes an agent \
             reads in the workspace they are installed in.\n\n## Develop\n\n```sh\nbrok pocket new my-pocket   # add a \
             pocket in contexts/\nbrok pocket check .         # limits and format\nbrok pocket build .         # writes \
             each pocket.json\nbrok shard install ./ --force\n```\n\nFormat: \
             https://github.com/brokspace/brok/blob/main/docs/shards.md#context-shards\n"
        ),
    )?;
    brok_pocket::scaffold(target, "example").map_err(|e| anyhow::anyhow!("{e}"))?;
    let report = brok_pocket::build_dir(target)?;
    if !report.is_ok() {
        bail!("the example pocket does not pass its checks: this is a bug in brok, please report it");
    }
    Ok(())
}

/// Renders the `rust-minimal` template. Deterministic: the same slots give
/// the same bytes.
pub fn rust_minimal(slots: &Slots) -> Result<Vec<File>> {
    slots.validate()?;
    let name = &slots.name;
    let manifest = serde_json::json!({
        "$schema": "https://raw.githubusercontent.com/brokspace/brok-sdk/main/shard.schema.json",
        "name": name,
        "version": "0.1.0",
        "description": slots.description,
        "license": "MIT OR Apache-2.0",
        "brok": ">=0.8.0, <1.0.0",
        "entrypoint": format!("bin/{name}"),
        "runtime": "native",
        // Least privilege: ask for more in shard.json when the shard needs it.
        "permissions": permissions(&slots.grants),
        "subscribes_to": slots.subscribes,
        "publishes_to": slots.publishes,
        "build": {
            "command": ["cargo", "build", "--release"],
            "artifact": format!("target/release/{name}"),
        },
    });
    let manifest = serde_json::to_string_pretty(&manifest)? + "\n";
    brok_sdk::ShardManifest::from_json(&manifest).context("the rendered shard.json is not valid")?;

    let cargo = format!(
        "[package]\n\
         name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         edition = \"2024\"\n\
         rust-version = \"1.88\"\n\
         description = {description}\n\
         license = \"MIT OR Apache-2.0\"\n\
         publish = false\n\
         \n\
         [dependencies]\n\
         anyhow = \"1.0\"\n\
         brok-sdk = \"{SDK_REQUIREMENT}\"\n\
         serde = {{ version = \"1.0\", features = [\"derive\"] }}\n\
         tokio = {{ version = \"1.47\", features = [\"macros\", \"rt-multi-thread\", \"signal\"] }}\n\
         \n\
         [lints.rust]\n\
         unsafe_code = \"forbid\"\n",
        description = toml_string(&slots.description),
    );

    Ok(vec![
        File { path: ".gitignore".into(), content: "/target\n/bin\n".into() },
        File { path: "Cargo.toml".into(), content: cargo },
        File { path: "README.md".into(), content: readme(slots) },
        File { path: "rustfmt.toml".into(), content: "max_width = 120\nuse_small_heuristics = \"Max\"\n".into() },
        File { path: "shard.json".into(), content: manifest },
        File { path: "src/main.rs".into(), content: main_rs(slots) },
        File { path: "src/payload.rs".into(), content: payload_rs(slots) },
        File { path: "tests/manifest.rs".into(), content: manifest_test(slots) },
    ])
}

/// The `permissions` of `shard.json`: what `grants` names, sorted and once each. With no grant, exactly the
/// least-privilege block of template version 1, so its output does not change.
fn permissions(grants: &Grants) -> serde_json::Value {
    let sorted = |list: &[String]| -> Vec<String> {
        let mut list = list.to_vec();
        list.sort();
        list.dedup();
        list
    };
    let mut value = serde_json::json!({
        "filesystem": { "read": sorted(&grants.read), "write": sorted(&grants.write) },
        "network": grants.network,
    });
    if !grants.process.is_empty() {
        value["process"] = serde_json::json!(sorted(&grants.process));
    }
    if !grants.env.is_empty() {
        value["env"] = serde_json::json!(sorted(&grants.env));
    }
    value
}

/// Writes `files` under `target`, which must not exist yet.
pub fn write(target: &Path, files: &[File]) -> Result<()> {
    for file in files {
        let path: PathBuf = file.path.split('/').fold(target.to_path_buf(), |path, part| path.join(part));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&path, &file.content).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// `todo:found` -> `TodoFound`, `ci:build.done` -> `CiBuildDone`.
fn type_name(topic: &str) -> String {
    topic
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
        })
        .collect()
}

fn toml_string(text: &str) -> String {
    // A JSON string is a valid TOML basic string for the characters a one-line description holds.
    serde_json::to_string(text).expect("a string serializes")
}

fn readme(slots: &Slots) -> String {
    let name = &slots.name;
    format!(
        "# {name}\n\
         \n\
         {description}\n\
         \n\
         A [Brokspace](https://github.com/brokspace/brok) shard, created by `brok shard new --template rust-minimal`.\n\
         \n\
         ## Develop\n\
         \n\
         ```sh\n\
         cargo test\n\
         brok shard install ./ --force   # builds it and asks you to approve its permissions\n\
         brok restart && brok bus tail\n\
         ```\n\
         \n\
         | File | What to change |\n\
         | --- | --- |\n\
         | `src/main.rs` | `handle`: what the shard does with each event |\n\
         | `src/payload.rs` | the events it publishes, one type per topic |\n\
         | `shard.json` | topics and permissions; it starts with none |\n",
        description = slots.description,
    )
}

fn main_rs(slots: &Slots) -> String {
    let file_changed = slots.subscribes.iter().any(|p| {
        TopicPattern::new(p.as_str())
            .is_ok_and(|p| Topic::new(brok_sdk::payload::topics::FILE_CHANGED).is_ok_and(|t| p.matches(&t)))
    });
    let patterns: Vec<String> = slots.subscribes.iter().map(|p| rust_str(p)).collect();
    let patterns = patterns.join(", ");
    let mut handle = String::new();
    if file_changed {
        handle.push_str(
            "    if event.is::<FileChanged>() {\n\
             \x20       let change: FileChanged = event.decode()?;\n\
             \x20       eprintln!(\"{NAME}: {}\", summary(&change));\n\
             \x20   }\n",
        );
    }
    for topic in &slots.publishes {
        let ty = type_name(topic);
        handle.push_str(&format!("    client.emit(&{ty} {{ source: event.topic.to_string() }}).await?;\n",));
    }
    if slots.publishes.is_empty() {
        handle.insert_str(0, "    let _ = client;\n");
    }
    if !file_changed && slots.publishes.is_empty() {
        handle.push_str("    eprintln!(\"{NAME}: {}\", event.topic);\n");
    }
    let payloads = if slots.publishes.is_empty() {
        String::new()
    } else {
        let types: Vec<_> = slots.publishes.iter().map(|t| type_name(t)).collect();
        if types.len() == 1 {
            format!("use crate::payload::{};\n\n", types[0])
        } else {
            format!("use crate::payload::{{{}}};\n\n", types.join(", "))
        }
    };
    let summary = if file_changed {
        "\n/// One line about a change. Pure, so it is tested without a bus.\n\
         fn summary(change: &FileChanged) -> String {\n\
         \x20   format!(\"{} changed, {} deleted\", change.changed.len(), change.deleted.len())\n\
         }\n\
         \n\
         #[cfg(test)]\n\
         mod tests {\n\
         \x20   use super::*;\n\
         \n\
         \x20   #[test]\n\
         \x20   fn summary_counts_the_paths() {\n\
         \x20       let change = FileChanged { changed: vec![\"a.rs\".into(), \"b.rs\".into()], ..Default::default() };\n\
         \x20       assert_eq!(summary(&change), \"2 changed, 0 deleted\");\n\
         \x20   }\n\
         }\n"
    } else {
        ""
    };
    format!(
        "//! {description}\n\
         //!\n\
         //! Connects with the credentials `brok run` injects, subscribes to the\n\
         //! topics declared in `shard.json`, handles each event, and stops on\n\
         //! `system:shutdown` or when the bus closes.\n\
         \n\
         mod payload;\n\
         \n\
         use std::process::ExitCode;\n\
         \n\
         use anyhow::Context;\n\
         use brok_sdk::prelude::*;\n\
         \n\
         {payloads}\
         /// Must match `name` in shard.json.\n\
         const NAME: &str = env!(\"CARGO_PKG_NAME\");\n\
         \n\
         /// Keep this list and `subscribes_to` in shard.json the same.\n\
         const SUBSCRIBES: &[&str] = &[{patterns}];\n\
         \n\
         #[tokio::main]\n\
         async fn main() -> ExitCode {{\n\
         \x20   match run().await {{\n\
         \x20       Ok(()) => ExitCode::SUCCESS,\n\
         \x20       Err(e) => {{\n\
         \x20           eprintln!(\"{{NAME}}: {{e:#}}\");\n\
         \x20           ExitCode::FAILURE\n\
         \x20       }}\n\
         \x20   }}\n\
         }}\n\
         \n\
         async fn run() -> anyhow::Result<()> {{\n\
         \x20   let (client, mut inbox) =\n\
         \x20       BrokClient::connect_from_env(NAME, env!(\"CARGO_PKG_VERSION\")).await.context(\"cannot join the brok bus\")?;\n\
         \x20   let patterns = SUBSCRIBES.iter().map(|p| TopicPattern::new(*p)).collect::<Result<Vec<_>, _>>()?;\n\
         \x20   client.subscribe(patterns).await?;\n\
         \x20   loop {{\n\
         \x20       tokio::select! {{\n\
         \x20           event = inbox.recv() => match event {{\n\
         \x20               None => break,\n\
         \x20               Some(event) if event.is::<Shutdown>() => break,\n\
         \x20               Some(event) => handle(&client, &event).await?,\n\
         \x20           }},\n\
         \x20           _ = tokio::signal::ctrl_c() => break,\n\
         \x20       }}\n\
         \x20   }}\n\
         \x20   Ok(())\n\
         }}\n\
         \n\
         /// What the shard does with one event.\n\
         async fn handle(client: &BrokClient, event: &Event) -> anyhow::Result<()> {{\n\
         {handle}\
         \x20   Ok(())\n\
         }}\n\
         {summary}",
        description = slots.description,
    )
}

fn payload_rs(slots: &Slots) -> String {
    let mut text = String::from(
        "//! Events this shard publishes: one type per topic in `publishes_to`.\n\
         //! [`Payload`] binds each to its topic, so `emit` and `decode` stay typed.\n",
    );
    if slots.publishes.is_empty() {
        text.push_str(
            "//!\n\
             //! It publishes none yet. To add one, list the topic in shard.json and write:\n\
             //!\n\
             //! ```ignore\n\
             //! #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]\n\
             //! pub struct Found { pub source: String }\n\
             //! impl Payload for Found { const TOPIC: &'static str = \"example:found\"; }\n\
             //! ```\n",
        );
        return text;
    }
    text.push_str("\nuse brok_sdk::Payload;\nuse serde::{Deserialize, Serialize};\n");
    for topic in &slots.publishes {
        let ty = type_name(topic);
        text.push_str(&format!(
            "\n/// Published on `{topic}`.\n\
             #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]\n\
             pub struct {ty} {{\n\
             \x20   /// The topic of the event it answers.\n\
             \x20   pub source: String,\n\
             }}\n\
             \n\
             impl Payload for {ty} {{\n\
             \x20   const TOPIC: &'static str = {topic_str};\n\
             }}\n",
            topic_str = rust_str(topic),
        ));
    }
    text
}

fn manifest_test(slots: &Slots) -> String {
    let _ = slots;
    "//! shard.json and Cargo.toml must agree, or `brok shard install` refuses the shard.\n\
     \n\
     #[test]\n\
     fn the_manifest_is_valid_and_names_this_crate() {\n\
     \x20   let json = std::fs::read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/shard.json\")).unwrap();\n\
     \x20   let manifest = brok_sdk::ShardManifest::from_json(&json).expect(\"shard.json is valid\");\n\
     \x20   assert_eq!(manifest.name, env!(\"CARGO_PKG_NAME\"));\n\
     \x20   assert_eq!(manifest.version.to_string(), env!(\"CARGO_PKG_VERSION\"));\n\
     \x20   assert!(!manifest.subscribes_to.is_empty(), \"a shard that subscribes to nothing never runs\");\n\
     }\n"
    .to_owned()
}

fn rust_str(text: &str) -> String {
    format!("{text:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(subscribes: &[&str], publishes: &[&str]) -> Slots {
        Slots {
            name: "my-shard".into(),
            description: "Watches the build".into(),
            subscribes: subscribes.iter().map(|s| (*s).to_owned()).collect(),
            publishes: publishes.iter().map(|s| (*s).to_owned()).collect(),
            grants: Grants::default(),
        }
    }

    #[test]
    fn grants_are_named_and_never_broad() {
        let mut s = slots(&["file:changed"], &[]);
        s.grants = Grants {
            read: vec!["src".into(), "docs/notes.md".into(), "src".into()],
            write: vec!["reports".into()],
            network: true,
            process: vec!["git".into()],
            env: vec!["ACME_*".into()],
        };
        let files = rust_minimal(&s).unwrap();
        let manifest = &files.iter().find(|f| f.path == "shard.json").unwrap().content;
        let parsed = brok_sdk::ShardManifest::from_json(manifest).unwrap();
        assert_eq!(parsed.permissions.filesystem.read, ["docs/notes.md", "src"]);
        assert_eq!(parsed.permissions.filesystem.write, ["reports"]);
        assert!(parsed.permissions.network);
        assert_eq!(parsed.permissions.process, ["git"]);
        assert_eq!(parsed.permissions.env, ["ACME_*"]);
        assert_eq!(files, rust_minimal(&s).unwrap(), "deterministic");

        for bad in [
            Grants { read: vec![".".into()], ..Grants::default() },
            Grants { read: vec!["/etc".into()], ..Grants::default() },
            Grants { write: vec!["../x".into()], ..Grants::default() },
            Grants { write: vec!["~/.ssh".into()], ..Grants::default() },
            Grants { process: vec!["/bin/sh".into()], ..Grants::default() },
            Grants { env: vec!["*".into()], ..Grants::default() },
            Grants { env: vec!["*KEY*".into()], ..Grants::default() },
        ] {
            let mut s = slots(&["file:changed"], &[]);
            s.grants = bad.clone();
            assert!(rust_minimal(&s).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rendering_is_deterministic_and_least_privilege() {
        let s = slots(&["file:changed"], &["todo:found"]);
        let first = rust_minimal(&s).unwrap();
        assert_eq!(first, rust_minimal(&s).unwrap());
        let manifest = &first.iter().find(|f| f.path == "shard.json").unwrap().content;
        let parsed = brok_sdk::ShardManifest::from_json(manifest).unwrap();
        assert!(!parsed.permissions.network);
        assert!(parsed.permissions.process.is_empty());
        assert!(parsed.permissions.filesystem.read.is_empty() && parsed.permissions.filesystem.write.is_empty());
        let main = &first.iter().find(|f| f.path == "src/main.rs").unwrap().content;
        assert!(main.contains("TodoFound") && main.contains("FileChanged"), "{main}");
    }

    #[test]
    fn bad_topics_are_refused_before_rendering() {
        assert!(rust_minimal(&slots(&[], &[])).is_err());
        assert!(rust_minimal(&slots(&["not a topic"], &[])).is_err());
        assert!(rust_minimal(&slots(&["file:changed"], &["x:*"])).is_err());
        assert!(rust_minimal(&slots(&["file:changed"], &["a:b-c", "a:b.c"])).is_err(), "same type twice");
    }

    #[test]
    fn topics_become_type_names() {
        assert_eq!(type_name("todo:found"), "TodoFound");
        assert_eq!(type_name("ci:build.done"), "CiBuildDone");
    }

    #[test]
    fn unknown_templates_name_the_known_ones() {
        assert_eq!(find("rust").unwrap().id, TEMPLATES[0].id);
        let error = find("nope").unwrap_err().to_string();
        assert!(error.contains("rust-minimal"), "{error}");
    }
}
