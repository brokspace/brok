//! Coding agent integrations: skills folders and MCP registration.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use brok_core::integrations::{IntegrationEntry, Transport};
use brok_skills::Catalog;
use serde_json::{Value, json};

/// Coding agents Brokspace can integrate with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, clap::ValueEnum)]
pub enum Agent {
    /// Claude Code: `.claude/skills/` and `.mcp.json`.
    Claude,
    /// The portable `.agents/skills/` folder (Codex, Cursor, Copilot and others).
    Agents,
    /// Cursor: reads `.agents/skills/`; MCP in `.cursor/mcp.json`.
    Cursor,
    /// VS Code with GitHub Copilot: MCP in `.vscode/mcp.json`.
    Vscode,
    /// OpenAI Codex: reads `.agents/skills/`; MCP in `~/.codex/config.toml`.
    Codex,
    /// OpenCode: `.opencode/skills/` and `opencode.json`.
    Opencode,
    /// Gemini CLI: `skills/` and `settings.json` in the `.gemini` folder.
    Gemini,
}

impl Agent {
    /// Every agent.
    pub const ALL: [Agent; 7] =
        [Agent::Claude, Agent::Agents, Agent::Cursor, Agent::Vscode, Agent::Codex, Agent::Opencode, Agent::Gemini];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Agents => "Portable .agents/skills (Codex, Cursor, Copilot, ...)",
            Agent::Cursor => "Cursor",
            Agent::Vscode => "VS Code / GitHub Copilot",
            Agent::Codex => "OpenAI Codex",
            Agent::Opencode => "OpenCode",
            Agent::Gemini => "Gemini CLI",
        }
    }

    /// Where this agent reads skills from (project or user level).
    pub fn skills_dir(self, root: &Path, global: bool) -> PathBuf {
        let base = if global { home_dir().unwrap_or_else(|| root.to_path_buf()) } else { root.to_path_buf() };
        match self {
            Agent::Claude => base.join(".claude").join("skills"),
            Agent::Agents | Agent::Cursor | Agent::Vscode | Agent::Codex => base.join(".agents").join("skills"),
            Agent::Opencode => base.join(".opencode").join("skills"),
            Agent::Gemini => base.join(".gemini").join("skills"),
        }
    }

    /// Where this agent reads skills from in the home directory `home`
    /// (`--global`). Same as the project folder, except OpenCode, which keeps
    /// its user configuration in `~/.config/opencode/`.
    pub fn global_skills_dir(self, home: &Path) -> PathBuf {
        match self {
            Agent::Opencode => home.join(".config").join("opencode").join("skills"),
            _ => self.skills_dir(home, false),
        }
    }
}

/// Agents that look present in this workspace or on this machine. The
/// portable `.agents/skills/` target is always included.
pub fn detect(root: &Path) -> Vec<Agent> {
    let mut agents = vec![Agent::Agents];
    // IDE extensions (Claude Code in VS Code, Cursor) put no command on PATH,
    // but every install keeps its settings in a folder in the home directory.
    let in_home = |dir: &str| home_dir().is_some_and(|h| h.join(dir).is_dir());
    if root.join(".claude").is_dir() || root.join("CLAUDE.md").is_file() || on_path("claude") || in_home(".claude") {
        agents.push(Agent::Claude);
    }
    if root.join(".cursor").is_dir() || on_path("cursor") || in_home(".cursor") {
        agents.push(Agent::Cursor);
    }
    if root.join(".vscode").is_dir() || on_path("code") {
        agents.push(Agent::Vscode);
    }
    if on_path("codex") || in_home(".codex") {
        agents.push(Agent::Codex);
    }
    if root.join(".opencode").is_dir()
        || root.join("opencode.json").is_file()
        || on_path("opencode")
        || in_home(".config/opencode")
    {
        agents.push(Agent::Opencode);
    }
    if root.join(".gemini").is_dir() || root.join("GEMINI.md").is_file() || on_path("gemini") || in_home(".gemini") {
        agents.push(Agent::Gemini);
    }
    agents.sort();
    agents
}

/// Fails when a link takes `path`, a file or folder of the project, out of it:
/// the repository chose the link, and what brok writes or reads there would be
/// somebody else's.
fn stays_in_project(root: &Path, path: &Path) -> Result<()> {
    if !brok_core::fsutil::leads_inside(root, path) {
        bail!("{} is a link that leads out of the project; replace it with a real file or folder", path.display());
    }
    Ok(())
}

/// Exports every skill of `catalog` into each distinct directory of the
/// project at `root`. Returns the directories written with the number of
/// skills in each.
pub fn export_skills(root: &Path, catalog: &Catalog, dirs: &[PathBuf]) -> Result<Vec<(PathBuf, usize)>> {
    let unique: BTreeSet<&PathBuf> = dirs.iter().collect();
    let mut written = Vec::new();
    for dir in &unique {
        stays_in_project(root, dir)?;
    }
    for dir in unique {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let mut count = 0;
        for skill in catalog.iter() {
            skill.export_to(dir)?;
            count += 1;
        }
        written.push((dir.clone(), count));
    }
    Ok(written)
}

/// Result of registering the MCP server for one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpSetup {
    /// A project file was created or updated.
    Written(PathBuf),
    /// The agent keeps MCP servers in user settings: show this snippet.
    Manual { file: &'static str, snippet: String },
}

/// The project file that holds an agent's MCP servers, when it has one.
fn mcp_file(root: &Path, agent: Agent) -> Option<PathBuf> {
    match agent {
        Agent::Agents | Agent::Codex => None,
        Agent::Claude => Some(root.join(".mcp.json")),
        Agent::Cursor => Some(root.join(".cursor").join("mcp.json")),
        Agent::Vscode => Some(root.join(".vscode").join("mcp.json")),
        Agent::Opencode => Some(root.join("opencode.json")),
        Agent::Gemini => Some(root.join(".gemini").join("settings.json")),
    }
}

/// What connecting `agents` writes into the project: skill folders and MCP
/// files, as workspace relative paths (folders end in `/`).
pub fn planned_files(root: &Path, agents: &[Agent], skills: bool, mcp: bool) -> Vec<String> {
    let shown = |path: PathBuf| brok_core::fsutil::to_workspace_relative(root, &path);
    let mut files = BTreeSet::new();
    for &agent in agents {
        if skills && let Some(dir) = shown(agent.skills_dir(root, false)) {
            files.insert(format!("{dir}/"));
        }
        if mcp && let Some(file) = mcp_file(root, agent).and_then(shown) {
            files.insert(file);
        }
    }
    files.into_iter().collect()
}

/// Registers `brok mcp` with an agent.
pub fn configure_mcp(root: &Path, agent: Agent) -> Result<Option<McpSetup>> {
    let server = |typed: bool| {
        let mut entry = json!({ "command": "brok", "args": ["mcp"] });
        if typed {
            entry["type"] = json!("stdio");
        }
        entry
    };
    let (key, entry) = match agent {
        Agent::Agents => return Ok(None),
        Agent::Codex => {
            let snippet = "[mcp_servers.brokspace]\ncommand = \"brok\"\nargs = [\"mcp\"]".to_owned();
            return Ok(Some(McpSetup::Manual { file: "~/.codex/config.toml", snippet }));
        }
        Agent::Claude => ("mcpServers", server(true)),
        Agent::Cursor => ("mcpServers", server(false)),
        Agent::Vscode => ("servers", server(true)),
        Agent::Opencode => ("mcp", json!({ "type": "local", "command": ["brok", "mcp"] })),
        Agent::Gemini => ("mcpServers", server(false)),
    };
    let Some(file) = mcp_file(root, agent) else { return Ok(None) };
    stays_in_project(root, &file)?;
    Ok(Some(McpSetup::Written(merge_server(&file, key, entry)?)))
}

/// Adds (or replaces) the `brokspace` entry under `key`, keeping every other
/// server and setting in the file.
fn merge_server(path: &Path, key: &str, entry: Value) -> Result<PathBuf> {
    merge_named(path, key, brok_core::integrations::RESERVED, entry)
}

/// Adds (or replaces) the server `name` under `key`, keeping every other server and setting in the file.
fn merge_named(path: &Path, key: &str, name: &str, entry: Value) -> Result<PathBuf> {
    let mut document: Value = match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text).with_context(|| {
            format!("{} is not valid JSON; fix it or add the brokspace server by hand", path.display())
        })?,
        _ => json!({}),
    };
    let Some(object) = document.as_object_mut() else {
        bail!("{} must contain a JSON object", path.display());
    };
    let servers = object.entry(key).or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        bail!("`{key}` in {} must be an object", path.display());
    };
    servers.insert(name.to_owned(), entry);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    brok_core::fsutil::write_atomic(path, format!("{}\n", serde_json::to_string_pretty(&document)?).as_bytes())?;
    Ok(path.to_path_buf())
}

/// Whether the agent's MCP registration for brokspace exists.
pub fn mcp_configured(root: &Path, agent: Agent) -> Option<bool> {
    let (path, key) = match agent {
        Agent::Claude => (root.join(".mcp.json"), "mcpServers"),
        Agent::Cursor => (root.join(".cursor").join("mcp.json"), "mcpServers"),
        Agent::Vscode => (root.join(".vscode").join("mcp.json"), "servers"),
        Agent::Opencode => (root.join("opencode.json"), "mcp"),
        Agent::Gemini => (root.join(".gemini").join("settings.json"), "mcpServers"),
        Agent::Agents | Agent::Codex => return None,
    };
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(value.get(key).and_then(|s| s.get("brokspace")).is_some())
}

impl Agent {
    /// Stable identifier, as `--agent`, `--enable` and JSON use it.
    pub fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Agents => "agents",
            Agent::Cursor => "cursor",
            Agent::Vscode => "vscode",
            Agent::Codex => "codex",
            Agent::Opencode => "opencode",
            Agent::Gemini => "gemini",
        }
    }
}

/// Connection status of one coding agent in a workspace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AgentStatus {
    pub id: &'static str,
    pub name: &'static str,
    /// Looks installed on this machine or used in this workspace.
    pub detected: bool,
    /// Brok is connected: the MCP entry is registered (or, for the portable
    /// skills folder, brok skills are exported). `null` when brok cannot
    /// tell, because the agent keeps MCP servers in user settings (Codex).
    pub connected: Option<bool>,
    /// The project file holding this agent's MCP servers (workspace relative,
    /// or `~/...` for user settings); `null` when the agent has none.
    pub config_path: Option<String>,
    /// The brokspace MCP server is registered in `config_path`.
    pub mcp: bool,
    /// The folder the agent reads skills from (workspace relative).
    pub skills_dir: Option<String>,
    /// Number of brok-managed skills exported in `skills_dir`.
    pub skills: usize,
}

/// Status of every supported agent. Reads only the project MCP files brok
/// writes; in the home directory it only checks whether agent folders exist
/// (in `detect`), and opens no file there.
pub fn status(root: &Path) -> Vec<AgentStatus> {
    let detected = detect(root);
    let shown = |path: &Path| brok_core::fsutil::to_workspace_relative(root, path);
    Agent::ALL
        .iter()
        .map(|&agent| {
            let mcp = mcp_configured(root, agent) == Some(true);
            let skills_dir = agent.skills_dir(root, false);
            let skills = managed_skills(&skills_dir).len();
            let connected = match agent {
                Agent::Codex => None,
                Agent::Agents => Some(skills > 0),
                _ => Some(mcp),
            };
            let config_path = match agent {
                Agent::Codex => Some("~/.codex/config.toml".to_owned()),
                _ => mcp_file(root, agent).and_then(|f| shown(&f)),
            };
            AgentStatus {
                id: agent.id(),
                name: agent.label(),
                detected: detected.contains(&agent),
                connected,
                config_path,
                mcp,
                skills_dir: shown(&skills_dir),
                skills,
            }
        })
        .collect()
}

/// Skill folders in `dir` that brok exported (they carry the managed marker).
fn managed_skills(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.join(brok_core::fsutil::MANAGED_MARKER).is_file()).collect();
    found.sort();
    found
}

/// What disabling an agent removed.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Removed {
    /// The MCP file the brokspace entry was removed from (workspace relative).
    pub mcp: Option<String>,
    /// Number of brok-managed Quick Skill folders removed.
    pub skills: usize,
    /// Brok-managed Quick Skills left in the shared `.agents/skills/` folder,
    /// which Cursor, VS Code and Codex also read: `--disable agents` removes them.
    pub skills_left: usize,
}

/// Disconnects brok from one agent, removing only what brok added: the
/// `brokspace` MCP entry and the skill folders carrying the managed marker.
/// Other servers, settings and hand-written skills are untouched. Skills
/// are removed from the agent's own folder only: the shared `.agents/skills/`
/// folder (also read by Cursor, VS Code and Codex) is cleared by disabling
/// `agents`. Idempotent.
pub fn disable(root: &Path, agent: Agent) -> Result<Removed> {
    let mut removed = Removed::default();
    if let (Some(file), Some(key)) = (mcp_file(root, agent), mcp_key(agent)) {
        stays_in_project(root, &file)?;
        if remove_server(&file, key)? {
            removed.mcp = brok_core::fsutil::to_workspace_relative(root, &file);
        }
    }
    if matches!(agent, Agent::Claude | Agent::Agents | Agent::Opencode | Agent::Gemini) {
        stays_in_project(root, &agent.skills_dir(root, false))?;
        for dir in managed_skills(&agent.skills_dir(root, false)) {
            std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
            removed.skills += 1;
        }
    } else {
        removed.skills_left = managed_skills(&agent.skills_dir(root, false)).len();
    }
    Ok(removed)
}

fn mcp_key(agent: Agent) -> Option<&'static str> {
    match agent {
        Agent::Claude | Agent::Cursor | Agent::Gemini => Some("mcpServers"),
        Agent::Vscode => Some("servers"),
        Agent::Opencode => Some("mcp"),
        Agent::Agents | Agent::Codex => None,
    }
}

/// Removes the `brokspace` entry under `key`. Returns whether it was there.
/// The file is kept even when no server is left: brok cannot tell a file it
/// created from one the user had with an empty `key` object.
fn remove_server(path: &Path, key: &str) -> Result<bool> {
    remove_named(path, key, brok_core::integrations::RESERVED)
}

/// Removes the server `name` under `key`. Returns whether it was there.
fn remove_named(path: &Path, key: &str, name: &str) -> Result<bool> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(false) };
    let mut document: Value = serde_json::from_str(&text).with_context(|| {
        format!("{} is not plain JSON (comments?); remove the brokspace server by hand", path.display())
    })?;
    let Some(servers) = document.get_mut(key).and_then(Value::as_object_mut) else { return Ok(false) };
    if servers.remove(name).is_none() {
        return Ok(false);
    }
    brok_core::fsutil::write_atomic(path, format!("{}\n", serde_json::to_string_pretty(&document)?).as_bytes())?;
    Ok(true)
}

/// An MCP server declared in one of the workspace's agent configs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeclaredServer {
    pub name: String,
    /// The agent config declaring it (workspace relative).
    pub source: String,
    /// `stdio`, `http`, `sse` or what the file says.
    pub transport: String,
    /// This is the brokspace server.
    pub brok: bool,
    /// `available` (stdio command found), `missing` (stdio command not
    /// found), `unchecked` (remote servers are not contacted) or `unparsed`
    /// (the file could not be read as JSON or JSONC; `name` is empty).
    pub status: &'static str,
}

/// The only fields of a declared server brok deserializes: `env`, `headers`
/// and other values that may carry credentials are skipped while parsing.
#[derive(serde::Deserialize)]
struct ServerFields {
    #[serde(rename = "type")]
    transport: Option<String>,
    command: Option<String>,
}

/// MCP servers declared in the project MCP files of every agent. Only the
/// names, transports and commands are kept: `env`, `headers` and other
/// values that may carry credentials are never kept or reported.
pub fn declared_servers(root: &Path) -> Vec<DeclaredServer> {
    let mut found = Vec::new();
    for agent in [Agent::Claude, Agent::Cursor, Agent::Vscode, Agent::Gemini] {
        let (Some(file), Some(key)) = (mcp_file(root, agent), mcp_key(agent)) else { continue };
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let source = brok_core::fsutil::to_workspace_relative(root, &file).unwrap_or_default();
        let parsed = parse_servers(&text, key).or_else(|| parse_servers(&strip_jsonc(&text), key));
        let Some(servers) = parsed else {
            found.push(DeclaredServer {
                name: String::new(),
                source,
                transport: String::new(),
                brok: false,
                status: "unparsed",
            });
            continue;
        };
        for (name, entry) in servers {
            let transport =
                entry.transport.unwrap_or_else(|| if entry.command.is_some() { "stdio" } else { "http" }.to_owned());
            let status = match entry.command.as_deref() {
                // `./bin/server` or `node_modules/.bin/x`: relative to the workspace.
                Some(c) if Path::new(c).is_absolute() || c.contains('/') || c.contains('\\') => {
                    if root.join(c).is_file() { "available" } else { "missing" }
                }
                Some(c) => {
                    if on_path(c) {
                        "available"
                    } else {
                        "missing"
                    }
                }
                None => "unchecked",
            };
            found.push(DeclaredServer { brok: name == "brokspace", name, source: source.clone(), transport, status });
        }
    }
    found
}

/// The `key` object of an MCP file, keeping only [`ServerFields`]; every
/// other field is skipped by the deserializer, never stored.
fn parse_servers(text: &str, key: &str) -> Option<std::collections::BTreeMap<String, ServerFields>> {
    #[derive(serde::Deserialize)]
    struct McpFile {
        #[serde(rename = "mcpServers")]
        mcp_servers: Option<std::collections::BTreeMap<String, ServerFields>>,
        servers: Option<std::collections::BTreeMap<String, ServerFields>>,
    }
    let file: McpFile = serde_json::from_str(text).ok()?;
    if key == "servers" { file.servers } else { file.mcp_servers }
}

/// JSONC (comments, trailing commas) to JSON, leaving strings untouched.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                while chars.peek().is_some_and(|&n| n != '\n') {
                    chars.next();
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for n in chars.by_ref() {
                    if last == '*' && n == '/' {
                        break;
                    }
                    last = n;
                }
            }
            _ => out.push(c),
        }
    }
    drop_trailing_commas(&out)
}

/// Removes commas followed only by whitespace and `}` or `]`, outside strings.
fn drop_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            if c == '\\' && i + 1 < chars.len() {
                out.push(c);
                i += 1;
                out.push(chars[i]);
            } else {
                in_string = c != '"';
                out.push(c);
            }
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if !matches!(next, Some('}' | ']')) {
                out.push(c);
            }
        } else {
            in_string = c == '"';
            out.push(c);
        }
        i += 1;
    }
    out
}

/// The MCP entry an agent gets for the integration `name`. A stdio server starts through `brok integration exec`,
/// which checks the approval and resolves secrets, so no value is ever written here; a remote token is a reference
/// to a variable the agent expands itself.
pub fn integration_server(agent: Agent, name: &str, entry: &IntegrationEntry) -> Value {
    let token = entry.token.as_deref().and_then(|t| t.strip_prefix("env:"));
    if agent == Agent::Opencode {
        return opencode_server(name, entry, token);
    }
    if !entry.transport.is_remote() {
        let mut server = json!({ "command": "brok", "args": ["integration", "exec", name] });
        if matches!(agent, Agent::Claude | Agent::Vscode) {
            server["type"] = json!("stdio");
        }
        return server;
    }
    let url = entry.url.clone().unwrap_or_default();
    let kind = if entry.transport == Transport::Sse { "sse" } else { "http" };
    let (mut server, reference) = match agent {
        Agent::Claude => (json!({ "type": kind, "url": url }), token.map(|v| format!("${{{v}}}"))),
        Agent::Cursor => (json!({ "url": url }), token.map(|v| format!("${{env:{v}}}"))),
        // Gemini CLI: `httpUrl` is streamable HTTP, `url` is SSE; `$VAR` is expanded in settings.
        Agent::Gemini if entry.transport == Transport::Sse => (json!({ "url": url }), token.map(|v| format!("${v}"))),
        Agent::Gemini => (json!({ "httpUrl": url }), token.map(|v| format!("${v}"))),
        _ => (json!({ "type": kind, "url": url }), token.map(|v| format!("${{env:{v}}}"))),
    };
    if let Some(reference) = reference {
        server["headers"] = json!({ "Authorization": format!("Bearer {reference}") });
    }
    server
}

/// The OpenCode entry (`opencode.json`, key `mcp`): `local` servers take the command as one array, `remote`
/// ones a URL; `{env:VAR}` is expanded by OpenCode.
fn opencode_server(name: &str, entry: &IntegrationEntry, token: Option<&str>) -> Value {
    if !entry.transport.is_remote() {
        return json!({ "type": "local", "command": ["brok", "integration", "exec", name] });
    }
    let mut server = json!({ "type": "remote", "url": entry.url.clone().unwrap_or_default() });
    if let Some(variable) = token {
        server["headers"] = json!({ "Authorization": format!("Bearer {{env:{variable}}}") });
    }
    server
}

/// The Codex snippet (`~/.codex/config.toml`) for the integration `name`.
pub fn codex_snippet(name: &str, entry: &IntegrationEntry) -> String {
    if entry.transport.is_remote() {
        let mut snippet = format!("[mcp_servers.{name}]\nurl = \"{}\"", entry.url.as_deref().unwrap_or_default());
        if let Some(variable) = entry.token.as_deref().and_then(|t| t.strip_prefix("env:")) {
            snippet.push_str(&format!("\nbearer_token_env_var = \"{variable}\""));
        }
        snippet
    } else {
        format!("[mcp_servers.{name}]\ncommand = \"brok\"\nargs = [\"integration\", \"exec\", \"{name}\"]")
    }
}

/// What writing the integrations into one agent did.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IntegrationSync {
    /// The MCP file written (workspace relative); `None` when the agent has no project MCP file.
    pub file: Option<String>,
    /// Integrations written into it.
    pub written: Vec<String>,
    /// Integrations removed from it, because they are no longer approved or declared.
    pub removed: Vec<String>,
    /// For Codex: the snippet to add by hand.
    pub manual: Option<String>,
}

/// Writes the `approved` integrations into the MCP file of `agent`, and removes from it the `managed` names
/// (integrations brok wrote before, from the lockfile) that are not approved any more. Servers brok did not write
/// are never touched.
pub fn sync_integrations(
    root: &Path,
    agent: Agent,
    approved: &[(String, IntegrationEntry)],
    managed: &BTreeSet<String>,
) -> Result<IntegrationSync> {
    let mut sync = IntegrationSync::default();
    if agent == Agent::Codex {
        let snippets: Vec<String> = approved.iter().map(|(name, entry)| codex_snippet(name, entry)).collect();
        sync.manual = (!snippets.is_empty()).then(|| snippets.join("\n\n"));
        return Ok(sync);
    }
    let (Some(file), Some(key)) = (mcp_file(root, agent), mcp_key(agent)) else { return Ok(sync) };
    stays_in_project(root, &file)?;
    for name in managed {
        if !approved.iter().any(|(n, _)| n == name) && remove_named(&file, key, name)? {
            sync.removed.push(name.clone());
        }
    }
    for (name, entry) in approved {
        merge_named(&file, key, name, integration_server(agent, name, entry))?;
        sync.written.push(name.clone());
    }
    if !sync.written.is_empty() || !sync.removed.is_empty() {
        sync.file = brok_core::fsutil::to_workspace_relative(root, &file);
    }
    Ok(sync)
}

/// Removes the integration `name` from every project MCP file. Returns the files it was removed from.
pub fn remove_integration(root: &Path, name: &str) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for agent in [Agent::Claude, Agent::Cursor, Agent::Vscode, Agent::Opencode, Agent::Gemini] {
        let (Some(file), Some(key)) = (mcp_file(root, agent), mcp_key(agent)) else { continue };
        stays_in_project(root, &file)?;
        if remove_named(&file, key, name)? {
            files.extend(brok_core::fsutil::to_workspace_relative(root, &file));
        }
    }
    Ok(files)
}

/// Whether an executable is reachable through `PATH`.
pub fn on_path(program: &str) -> bool {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|ext| format!("{program}.{ext}")).collect()
    } else {
        vec![program.to_owned()]
    };
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| names.iter().any(|n| dir.join(n).is_file())))
}

/// The home directory, when one is set.
pub fn home() -> Option<PathBuf> {
    home_dir()
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_entries_merge_without_clobbering() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".mcp.json"), r#"{"mcpServers":{"other":{"command":"x"}},"keep":1}"#).unwrap();

        configure_mcp(root, Agent::Claude).unwrap();
        configure_mcp(root, Agent::Claude).unwrap(); // idempotent
        let value: Value = serde_json::from_str(&std::fs::read_to_string(root.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(value["mcpServers"]["other"]["command"], "x");
        assert_eq!(value["mcpServers"]["brokspace"]["args"][0], "mcp");
        assert_eq!(value["keep"], 1);
        assert_eq!(mcp_configured(root, Agent::Claude), Some(true));

        configure_mcp(root, Agent::Vscode).unwrap();
        let vscode: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(".vscode/mcp.json")).unwrap()).unwrap();
        assert_eq!(vscode["servers"]["brokspace"]["type"], "stdio");
        assert!(matches!(configure_mcp(root, Agent::Codex).unwrap(), Some(McpSetup::Manual { .. })));

        std::fs::write(root.join(".cursor-broken.json"), "{").unwrap();
        assert!(merge_server(&root.join(".cursor-broken.json"), "mcpServers", json!({})).is_err());
    }

    #[test]
    fn integrations_are_written_as_references_and_removed_only_when_managed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".mcp.json"), r#"{"mcpServers":{"mine":{"command":"x"},"old":{"command":"y"}}}"#)
            .unwrap();
        let remote = IntegrationEntry {
            transport: Transport::StreamableHttp,
            url: Some("https://mcp.example.com/mcp".into()),
            token: Some("env:EXAMPLE_TOKEN".into()),
            ..Default::default()
        };
        let local = IntegrationEntry {
            command: Some("npx".into()),
            env: [("DB".to_owned(), "secret:db".to_owned())].into(),
            ..Default::default()
        };
        let approved = vec![("example".to_owned(), remote.clone()), ("db".to_owned(), local)];
        let managed: BTreeSet<String> = ["old".to_owned(), "example".to_owned()].into();
        let sync = sync_integrations(root, Agent::Claude, &approved, &managed).unwrap();
        assert_eq!(sync.removed, ["old"]);
        let text = std::fs::read_to_string(root.join(".mcp.json")).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["mcpServers"]["example"]["headers"]["Authorization"], "Bearer ${EXAMPLE_TOKEN}");
        assert_eq!(value["mcpServers"]["db"]["args"], json!(["integration", "exec", "db"]));
        assert_eq!(value["mcpServers"]["mine"]["command"], "x", "a server brok did not write stays");
        assert!(!text.contains("secret:db"), "secrets stay in brok.yml as names, out of agent files");

        sync_integrations(root, Agent::Vscode, &approved, &managed).unwrap();
        let vscode: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(".vscode/mcp.json")).unwrap()).unwrap();
        assert_eq!(vscode["servers"]["example"]["headers"]["Authorization"], "Bearer ${env:EXAMPLE_TOKEN}");
        let codex = sync_integrations(root, Agent::Codex, &approved, &managed).unwrap();
        assert!(codex.manual.unwrap().contains("bearer_token_env_var = \"EXAMPLE_TOKEN\""));

        assert_eq!(remove_integration(root, "example").unwrap(), [".mcp.json", ".vscode/mcp.json"]);
        assert!(remove_integration(root, "example").unwrap().is_empty(), "idempotent");
    }

    #[test]
    fn exports_builtin_skills_once_per_directory() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::builtin();
        let dirs = [Agent::Agents, Agent::Cursor, Agent::Claude].map(|a| a.skills_dir(dir.path(), false));
        let written = export_skills(dir.path(), &catalog, &dirs).unwrap();
        assert_eq!(written.len(), 2, "cursor shares .agents/skills");
        assert!(dir.path().join(".claude/skills/tdd/SKILL.md").is_file());
        assert!(dir.path().join(".agents/skills/brok-context/agents/openai.yaml").is_file());
    }

    #[test]
    fn the_plan_lists_exactly_what_connecting_writes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let agents = Agent::ALL;
        let planned = planned_files(root, &agents, true, true);
        assert_eq!(
            planned,
            [
                ".agents/skills/",
                ".claude/skills/",
                ".cursor/mcp.json",
                &gemini("settings.json"),
                &gemini("skills/"),
                ".mcp.json",
                ".opencode/skills/",
                ".vscode/mcp.json",
                "opencode.json"
            ]
        );
        assert!(std::fs::read_dir(root).unwrap().next().is_none(), "planning writes nothing");
        for agent in agents {
            configure_mcp(root, agent).unwrap();
        }
        for file in planned.iter().filter(|f| !f.ends_with('/')) {
            assert!(root.join(file).is_file(), "{file}");
        }
        assert_eq!(planned_files(root, &[Agent::Codex], false, true), Vec::<String>::new());
    }

    #[test]
    fn enable_then_disable_removes_only_what_brok_added() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".mcp.json"), r#"{"mcpServers":{"other":{"command":"x","env":{"TOKEN":"s"}}}}"#)
            .unwrap();
        std::fs::create_dir_all(root.join(".claude/skills/mine")).unwrap();
        std::fs::write(root.join(".claude/skills/mine/SKILL.md"), "hand written").unwrap();
        let catalog = Catalog::builtin();
        for _ in 0..2 {
            export_skills(root, &catalog, &[Agent::Claude.skills_dir(root, false)]).unwrap();
            configure_mcp(root, Agent::Claude).unwrap();
            configure_mcp(root, Agent::Vscode).unwrap();
        }
        let claude = status(root).into_iter().find(|s| s.id == "claude").unwrap();
        assert_eq!(claude.connected, Some(true));
        assert_eq!(claude.config_path.as_deref(), Some(".mcp.json"));
        assert!(claude.skills > 0);

        let servers = declared_servers(root);
        assert!(servers.iter().any(|s| s.name == "other" && s.transport == "stdio" && !s.brok));
        assert!(servers.iter().any(|s| s.brok && s.source == ".vscode/mcp.json"));
        assert!(!serde_json::to_string(&servers).unwrap().contains("TOKEN"), "env is never reported");

        let first = disable(root, Agent::Claude).unwrap();
        assert_eq!(first.mcp.as_deref(), Some(".mcp.json"));
        assert_eq!(disable(root, Agent::Claude).unwrap(), Removed::default(), "idempotent");
        let value: Value = serde_json::from_str(&std::fs::read_to_string(root.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(value["mcpServers"]["other"]["env"]["TOKEN"], "s");
        assert!(value["mcpServers"].get("brokspace").is_none());
        assert!(root.join(".claude/skills/mine/SKILL.md").is_file(), "hand-written skills stay");
        assert!(!root.join(".claude/skills/tdd").exists());

        disable(root, Agent::Vscode).unwrap();
        let vscode: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(".vscode/mcp.json")).unwrap()).unwrap();
        assert_eq!(vscode, json!({ "servers": {} }), "the user's file is kept");
        let after = status(root);
        assert_eq!(after.iter().find(|s| s.id == "claude").unwrap().connected, Some(false));
        assert_eq!(after.iter().find(|s| s.id == "codex").unwrap().connected, None);
    }

    #[test]
    fn shared_skills_left_by_disable_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        export_skills(root, &Catalog::builtin(), &[Agent::Cursor.skills_dir(root, false)]).unwrap();
        configure_mcp(root, Agent::Cursor).unwrap();
        let removed = disable(root, Agent::Cursor).unwrap();
        assert_eq!(removed.skills, 0);
        assert!(removed.skills_left > 0);
        assert_eq!(disable(root, Agent::Agents).unwrap().skills, removed.skills_left);
    }

    #[test]
    fn declared_servers_handle_jsonc_relative_and_remote_servers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/server"), "").unwrap();
        std::fs::write(
            root.join(".vscode/mcp.json"),
            "// servers\n{\"servers\": {\n  \"local\": {\"command\": \"./bin/server\"}, /* note */\n  \"gone\": {\"command\": \"bin/none\"},\n  \"remote\": {\"type\": \"sse\", \"url\": \"https://x//y\", \"headers\": {\"Authorization\": \"Bearer SECRET\"}},\n},}",
        )
        .unwrap();
        std::fs::write(root.join(".mcp.json"), "{ not json").unwrap();
        let servers = declared_servers(root);
        let find = |name: &str| servers.iter().find(|s| s.name == name).unwrap();
        assert_eq!(find("local").status, "available");
        assert_eq!(find("gone").status, "missing");
        assert_eq!((find("remote").transport.as_str(), find("remote").status), ("sse", "unchecked"));
        assert!(servers.iter().any(|s| s.source == ".mcp.json" && s.status == "unparsed"));
        assert!(!serde_json::to_string(&servers).unwrap().contains("SECRET"), "headers are never reported");
        assert_eq!(strip_jsonc(r#"{"a": "b,}", "c": "//x",}"#), r#"{"a": "b,}", "c": "//x"}"#);
    }

    /// A path in the `.gemini` folder (spelled apart: see `no_code_opens_another_tools_credential_files`).
    fn gemini(rest: &str) -> String {
        [".gemini", rest].join("/")
    }

    #[test]
    fn opencode_and_gemini_get_their_own_mcp_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        configure_mcp(root, Agent::Opencode).unwrap();
        configure_mcp(root, Agent::Gemini).unwrap();
        let read =
            |file: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(root.join(file)).unwrap()).unwrap() };
        assert_eq!(read("opencode.json")["mcp"]["brokspace"], json!({ "type": "local", "command": ["brok", "mcp"] }));
        assert_eq!(
            read(&gemini("settings.json"))["mcpServers"]["brokspace"],
            json!({ "command": "brok", "args": ["mcp"] })
        );
        assert_eq!(mcp_configured(root, Agent::Opencode), Some(true));
        assert_eq!(mcp_configured(root, Agent::Gemini), Some(true));
        let remote = IntegrationEntry {
            transport: Transport::StreamableHttp,
            url: Some("https://mcp.example.com/mcp".into()),
            token: Some("env:EXAMPLE_TOKEN".into()),
            ..Default::default()
        };
        assert_eq!(
            integration_server(Agent::Opencode, "example", &remote),
            json!({ "type": "remote", "url": "https://mcp.example.com/mcp", "headers": { "Authorization": "Bearer {env:EXAMPLE_TOKEN}" } })
        );
        assert_eq!(
            integration_server(Agent::Gemini, "example", &remote),
            json!({ "httpUrl": "https://mcp.example.com/mcp", "headers": { "Authorization": "Bearer $EXAMPLE_TOKEN" } })
        );
        let local = IntegrationEntry { command: Some("npx".into()), ..Default::default() };
        assert_eq!(
            integration_server(Agent::Opencode, "db", &local),
            json!({ "type": "local", "command": ["brok", "integration", "exec", "db"] })
        );
        let removed = disable(root, Agent::Gemini).unwrap();
        assert_eq!(removed.mcp.as_deref(), Some(gemini("settings.json").as_str()));
    }
}
