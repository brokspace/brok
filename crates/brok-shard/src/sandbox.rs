//! Process sandbox derived from a shard manifest.
//!
//! What is **enforced** today:
//!
//! - topics: the bus rejects anything outside `subscribes_to` / `publishes_to`;
//! - environment: the shard starts from an empty environment plus a small
//!   allow-list of OS basics and the variables its manifest requests, so
//!   secrets in the user's shell never leak by accident;
//! - working directory: the workspace root.
//!
//! What is **declared** and exported to the shard (`BROK_FS_READ`,
//! `BROK_FS_WRITE`, `BROK_NETWORK`) is enforced by the OS only where the user
//! turned it on and the system can: Landlock on Linux, see [`crate::os_sandbox`].
//! Otherwise consent at install time is the guard, which is why
//! `brok shard install` always shows the requested capabilities.

use std::ffi::OsString;
use std::path::Path;

use brok_sdk::transport::Endpoint;
use brok_sdk::{ShardManifest, env};

/// Variables every process needs to function, forwarded when present.
const BASE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "TZ",
    "RUST_LOG",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "XDG_RUNTIME_DIR",
    "XDG_CACHE_HOME",
    // Windows
    "SYSTEMROOT",
    "WINDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PATHEXT",
    "COMSPEC",
    "PROGRAMDATA",
];

/// The environment a shard process starts with.
#[derive(Clone, PartialEq, Eq)]
pub struct SandboxEnv {
    vars: Vec<(OsString, OsString)>,
}

impl std::fmt::Debug for SandboxEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Values may hold secrets: only show names.
        f.debug_list().entries(self.vars.iter().map(|(k, _)| k)).finish()
    }
}

impl SandboxEnv {
    /// Builds the environment for `manifest` from the current process
    /// environment.
    pub fn new(manifest: &ShardManifest, workspace_root: &Path, endpoint: &Endpoint, token: &str) -> Self {
        Self::from_vars(manifest, workspace_root, endpoint, token, std::env::vars_os())
    }

    /// Same as [`SandboxEnv::new`] with an explicit source environment.
    pub fn from_vars(
        manifest: &ShardManifest,
        workspace_root: &Path,
        endpoint: &Endpoint,
        token: &str,
        source: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Self {
        let requested = &manifest.permissions.env;
        let mut vars: Vec<(OsString, OsString)> = source
            .into_iter()
            .filter(|(name, _)| {
                let Some(name) = name.to_str() else { return false };
                let upper = name.to_ascii_uppercase();
                if upper.starts_with(env::RESERVED_PREFIX) {
                    return false;
                }
                BASE_ENV.iter().any(|base| base.eq_ignore_ascii_case(name))
                    || requested.iter().any(|pattern| matches_pattern(&pattern.to_ascii_uppercase(), &upper))
            })
            .collect();

        let join = |paths: &[String]| paths.join(";");
        let permissions = &manifest.permissions;
        vars.extend(
            [
                (env::ENDPOINT, endpoint.as_str().to_owned()),
                (env::TOKEN, token.to_owned()),
                (env::SHARD_NAME, manifest.name.clone()),
                (env::WORKSPACE, workspace_root.to_string_lossy().into_owned()),
                (env::FS_READ, join(&permissions.filesystem.read)),
                (env::FS_WRITE, join(&permissions.filesystem.write)),
                (env::NETWORK, if permissions.network { "1" } else { "0" }.to_owned()),
            ]
            .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        Self { vars }
    }

    /// The value of a variable the shard gets.
    pub fn get(&self, name: &str) -> Option<&OsString> {
        self.vars.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    /// Sets a variable, replacing one of that name.
    pub fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.vars.retain(|(k, _)| k != name);
        self.vars.push((OsString::from(name), value.into()));
    }

    /// Removes variables the shard asked for and must not get.
    pub fn withhold<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        for withheld in names {
            self.vars.retain(|(name, _)| !name.to_str().is_some_and(|name| name.eq_ignore_ascii_case(withheld)));
        }
    }

    /// Tells the shard which optional bus requests this runtime answers
    /// ([`brok_sdk::env::REQUESTS`]). It is not a permission: publishing them
    /// still needs `publishes_to`.
    pub fn offer(&mut self, requests: &[&str]) {
        self.vars.retain(|(name, _)| name != env::REQUESTS);
        self.vars.push((OsString::from(env::REQUESTS), OsString::from(requests.join(";"))));
    }

    /// Replaces the bus token, for a token issued after the environment
    /// was built.
    pub fn set_token(&mut self, token: &str) {
        for (name, value) in &mut self.vars {
            if name == env::TOKEN {
                *value = OsString::from(token);
            }
        }
    }

    /// Hands a granted secret to the shard in
    /// [`crate::manifest::secret_variable`] of its name, and returns that
    /// variable's name.
    pub fn add_secret(&mut self, name: &str, value: &str) -> String {
        let variable = crate::manifest::secret_variable(name);
        self.vars.retain(|(existing, _)| existing.to_str() != Some(variable.as_str()));
        self.vars.push((OsString::from(&variable), OsString::from(value)));
        variable
    }

    /// Applies the environment to a command (clearing everything else).
    pub fn apply(&self, command: &mut tokio::process::Command) {
        command.env_clear().envs(self.vars.iter().map(|(k, v)| (k, v)));
    }

    /// The `PATH` the shard starts with, where its runtime is looked up.
    pub fn path(&self) -> Option<&std::ffi::OsStr> {
        self.vars.iter().find(|(name, _)| path_variable(name)).map(|(_, value)| value.as_os_str())
    }

    /// Names of the variables passed through.
    pub fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.vars.iter().map(|(k, _)| k.to_string_lossy().into_owned())
    }
}

/// Whether `name` is `PATH`: on Windows in any case, as the system reads it.
fn path_variable(name: &std::ffi::OsStr) -> bool {
    if cfg!(windows) { name.to_string_lossy().eq_ignore_ascii_case("PATH") } else { name == "PATH" }
}

/// `*_API_KEY` (suffix), `OPENAI_*` (prefix) or an exact name.
fn matches_pattern(pattern: &str, name: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.starts_with(prefix)
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        name.ends_with(suffix)
    } else {
        pattern == name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(env: &[&str]) -> ShardManifest {
        let json = serde_json::json!({
            "name": "demo-shard",
            "version": "0.1.0",
            "entrypoint": "bin/demo",
            "permissions": { "env": env, "network": true, "filesystem": { "read": ["src/", "docs/"] } },
        });
        ShardManifest::from_json(&json.to_string()).unwrap()
    }

    fn source() -> Vec<(OsString, OsString)> {
        [
            ("PATH", "/bin"),
            ("ANTHROPIC_API_KEY", "a"),
            ("OPENAI_BASE_URL", "b"),
            ("AWS_SECRET_ACCESS_KEY", "c"),
            ("BROK_TOKEN", "parent-token"),
            ("GITHUB_TOKEN", "d"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }

    #[test]
    fn set_token_replaces_the_empty_token_of_a_start() {
        let mut env =
            SandboxEnv::from_vars(&manifest(&[]), Path::new("/ws"), &Endpoint::new("/ws/brok.sock"), "", source());
        env.set_token("real-token");
        let tokens: Vec<_> = env.vars.iter().filter(|(k, _)| k == "BROK_TOKEN").map(|(_, v)| v.clone()).collect();
        assert_eq!(tokens, vec![OsString::from("real-token")]);
    }

    #[test]
    fn scrubs_everything_not_requested() {
        let env = SandboxEnv::from_vars(
            &manifest(&["*_API_KEY", "OPENAI_*"]),
            Path::new("/ws"),
            &Endpoint::new("/ws/.brokspace/run/brok.sock"),
            "tok",
            source(),
        );
        let names: Vec<String> = env.names().collect();
        for expected in ["PATH", "ANTHROPIC_API_KEY", "OPENAI_BASE_URL", "BROK_TOKEN", "BROK_FS_READ"] {
            assert!(names.contains(&expected.to_owned()), "{expected} missing from {names:?}");
        }
        for leaked in ["AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN"] {
            assert!(!names.contains(&leaked.to_owned()), "{leaked} leaked");
        }
        let token = env.vars.iter().find(|(k, _)| k == "BROK_TOKEN").unwrap();
        assert_eq!(token.1, "tok", "the parent's BROK_* variables are never inherited");
        let read = env.vars.iter().find(|(k, _)| k == "BROK_FS_READ").unwrap();
        assert_eq!(read.1, "src/;docs/");
        assert!(!format!("{env:?}").contains("tok\""));
    }

    #[test]
    fn a_secret_arrives_only_when_added() {
        let mut env = SandboxEnv::from_vars(
            &manifest(&[]),
            Path::new("/ws"),
            &Endpoint::new("/ws/.brokspace/run/brok.sock"),
            "tok",
            [("BROK_SECRET_OPENAI".into(), "from-the-shell".into())],
        );
        assert!(!env.names().any(|n| n == "BROK_SECRET_OPENAI"), "never inherited");
        assert_eq!(env.add_secret("openai", "value-1234"), "BROK_SECRET_OPENAI");
        let value = env.vars.iter().find(|(k, _)| k == "BROK_SECRET_OPENAI").unwrap();
        assert_eq!(value.1, "value-1234");
        assert!(!format!("{env:?}").contains("value-1234"));
    }

    #[test]
    fn the_path_of_the_shard_is_the_one_of_its_environment() {
        let manifest = manifest(&[]);
        let endpoint = Endpoint::new("/ws/brok.sock");
        let with = |path: &[(&str, &str)]| {
            let source = path.iter().map(|(k, v)| ((*k).into(), (*v).into()));
            SandboxEnv::from_vars(&manifest, Path::new("/ws"), &endpoint, "t", source)
        };
        assert_eq!(with(&[("PATH", "/runtimes")]).path(), Some(std::ffi::OsStr::new("/runtimes")));
        assert_eq!(with(&[]).path(), None);
        // `Path` is `PATH` to Windows, and a different variable elsewhere.
        assert_eq!(with(&[("Path", "C:\\runtimes")]).path().is_some(), cfg!(windows));
    }

    #[test]
    fn patterns() {
        assert!(matches_pattern("*_API_KEY", "OPENAI_API_KEY"));
        assert!(matches_pattern("OPENAI_*", "OPENAI_ORG"));
        assert!(matches_pattern("HTTPS_PROXY", "HTTPS_PROXY"));
        assert!(!matches_pattern("HTTPS_PROXY", "HTTP_PROXY"));
    }
}
