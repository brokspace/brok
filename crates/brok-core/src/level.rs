//! Levels: how much autonomy a developer gives agents (brokspace/brok#75).
//!
//! A level is a collaboration policy (how much to explain, how often to
//! pause for approval, how far to go alone), never a different model, more
//! permissions or a lower bar for safety and checks. The policy text is the
//! built-in `level` skill, which a workspace can override like any skill;
//! this module only stores and resolves which level applies:
//!
//! 1. a per-request override (`brok ask --level copilot`);
//! 2. this workspace on this machine (`.brokspace/local.yml`, never committed,
//!    because a level belongs to the person, not the repository);
//! 3. the user's default (`config.yml` in the user configuration directory);
//! 4. none (the default): requests carry no policy, as before levels existed.
//!
//! An optional focus (`security`, `performance`, ...) names a domain to look
//! at more closely, at any level.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::user::UserConfig;
use crate::workspace::WorkspacePaths;

/// One of the three levels, in order of autonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    /// Level 1: small steps, explanations, approval before changes.
    Guided,
    /// Level 2: an agreed plan, then checkpoints.
    Copilot,
    /// Level 3: end to end within the agreed scope, report at the end.
    Autonomous,
}

impl Level {
    /// Every level, in order of autonomy.
    pub const ALL: [Level; 3] = [Level::Guided, Level::Copilot, Level::Autonomous];

    /// The name stored and shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Guided => "guided",
            Level::Copilot => "copilot",
            Level::Autonomous => "autonomous",
        }
    }

    /// The level's number (1 to 3).
    pub fn number(self) -> u8 {
        match self {
            Level::Guided => 1,
            Level::Copilot => 2,
            Level::Autonomous => 3,
        }
    }

    /// One line on what the level does.
    pub fn summary(self) -> &'static str {
        match self {
            Level::Guided => "beginner: small steps, explains, asks often, waits for approval before changes",
            Level::Copilot => {
                "checkpoints: agrees a plan first, pauses after it, before risky or wide changes and before finishing"
            }
            Level::Autonomous => "full-scale creation: proceeds end to end within the agreed scope, reports at the end",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Level {
    type Err = String;

    /// Accepts the names, the numbers 1 to 3 and the Portuguese names.
    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        match name.trim().to_lowercase().as_str() {
            "guided" | "1" | "guiado" => Ok(Level::Guided),
            "copilot" | "2" | "copiloto" => Ok(Level::Copilot),
            "autonomous" | "3" | "autonomo" | "autônomo" => Ok(Level::Autonomous),
            other => Err(format!("unknown level `{other}`: use guided, copilot or autonomous (or 1, 2, 3)")),
        }
    }
}

/// A domain to look at more closely, at any level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Focus {
    /// Threats, trust boundaries, secrets.
    Security,
    /// Hot paths, allocations, latency, throughput.
    Performance,
    /// Consistency, partial failure, retries, ordering.
    DistributedSystems,
    /// Data model, queries, migrations, transactions.
    Databases,
    /// Infrastructure, deployment, cost.
    Cloud,
    /// Logs, metrics, traces, alerting.
    Observability,
    /// Structure, boundaries, dependencies.
    Architecture,
}

impl Focus {
    /// Every focus.
    pub const ALL: [Focus; 7] = [
        Focus::Security,
        Focus::Performance,
        Focus::DistributedSystems,
        Focus::Databases,
        Focus::Cloud,
        Focus::Observability,
        Focus::Architecture,
    ];

    /// The name stored and shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Focus::Security => "security",
            Focus::Performance => "performance",
            Focus::DistributedSystems => "distributed-systems",
            Focus::Databases => "databases",
            Focus::Cloud => "cloud",
            Focus::Observability => "observability",
            Focus::Architecture => "architecture",
        }
    }
}

impl fmt::Display for Focus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Focus {
    type Err = String;

    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        let name = name.trim().to_lowercase();
        Focus::ALL.into_iter().find(|focus| focus.as_str() == name).ok_or_else(|| {
            let all: Vec<&str> = Focus::ALL.iter().map(|focus| focus.as_str()).collect();
            format!("unknown focus `{name}`: use one of {}", all.join(", "))
        })
    }
}

/// A level with an optional focus, as stored under the `level` key:
/// `level: copilot`, or `level: {name: copilot, focus: security}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Choice {
    /// Just a level.
    Plain(Level),
    /// A level and a focus.
    Focused {
        /// The level.
        name: Level,
        /// The domain to look at more closely.
        focus: Focus,
    },
}

impl Choice {
    /// A level and an optional focus.
    pub fn new(level: Level, focus: Option<Focus>) -> Self {
        match focus {
            Some(focus) => Choice::Focused { name: level, focus },
            None => Choice::Plain(level),
        }
    }

    /// The level.
    pub fn level(self) -> Level {
        match self {
            Choice::Plain(level) | Choice::Focused { name: level, .. } => level,
        }
    }

    /// The focus, if any.
    pub fn focus(self) -> Option<Focus> {
        match self {
            Choice::Plain(_) => None,
            Choice::Focused { focus, .. } => Some(focus),
        }
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.focus() {
            Some(focus) => write!(f, "{} (focus: {focus})", self.level()),
            None => write!(f, "{}", self.level()),
        }
    }
}

/// Where the level in effect was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// This request only.
    Request,
    /// This workspace on this machine.
    Workspace,
    /// The user's default.
    User,
}

impl Source {
    /// The name shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Request => "request",
            Source::Workspace => "workspace",
            Source::User => "user",
        }
    }
}

/// The level in effect and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected {
    /// The level and focus.
    pub choice: Choice,
    /// Who set it.
    pub source: Source,
}

/// The level that applies: `request`, else this workspace's (when `paths` is
/// given), else the user's default. An unreadable local file is reported,
/// because silently falling back to another level would surprise.
pub fn resolve(request: Option<Choice>, paths: Option<&WorkspacePaths>, user: &UserConfig) -> Result<Option<Selected>> {
    if let Some(choice) = request {
        return Ok(Some(Selected { choice, source: Source::Request }));
    }
    if let Some(choice) = paths.map(workspace).transpose()?.flatten() {
        return Ok(Some(Selected { choice, source: Source::Workspace }));
    }
    Ok(user.level.map(|choice| Selected { choice, source: Source::User }))
}

/// The level set for this workspace on this machine.
pub fn workspace(paths: &WorkspacePaths) -> Result<Option<Choice>> {
    crate::isolation::read_local(paths).map(|file| file.level).map_err(CoreError::Config)
}

/// Sets (or with `None` clears) the level of this workspace on this machine.
/// The isolation setting kept in the same file is left as it is.
pub fn set_workspace(paths: &WorkspacePaths, choice: Option<Choice>) -> Result<()> {
    let mut file = crate::isolation::read_local(paths).map_err(|problem| {
        CoreError::Config(format!("{problem}; fix or remove {}", crate::isolation::local_file(paths).display()))
    })?;
    file.level = choice;
    crate::isolation::write_local(paths, &file)
}

/// Deprecated: the collaboration modes of brok 0.21.0, read only so that a
/// stored mode keeps working for one release (brokspace/brok#428). brok 0.21.0
/// wrote `collaboration: {mode: senior, focus: security}` to `local.yml` and the
/// user `config.yml`; it is read as the matching level and replaced by the
/// `level` key on the next write. Still to be removed.
pub mod deprecated {
    use serde::Deserialize;

    use super::{Choice, Focus, Level};

    /// A 0.21.0 collaboration mode.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum Mode {
        /// Maps to `guided`.
        Junior,
        /// Maps to `copilot`.
        Pleno,
        /// Maps to `autonomous`.
        Senior,
        /// Maps to `autonomous`, keeping its focus.
        Specialist,
    }

    impl Mode {
        /// The level that replaces this mode.
        pub fn level(self) -> Level {
            match self {
                Mode::Junior => Level::Guided,
                Mode::Pleno => Level::Copilot,
                Mode::Senior | Mode::Specialist => Level::Autonomous,
            }
        }
    }

    impl std::str::FromStr for Mode {
        type Err = String;

        fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
            match name.trim().to_lowercase().as_str() {
                "junior" | "júnior" => Ok(Mode::Junior),
                "pleno" | "mid" | "mid-level" => Ok(Mode::Pleno),
                "senior" | "sênior" => Ok(Mode::Senior),
                "specialist" | "especialista" => Ok(Mode::Specialist),
                other => Err(format!("unknown mode `{other}`")),
            }
        }
    }

    /// Parses a level name, or a 0.21.0 mode name mapped to its level.
    pub fn parse_level_or_mode(name: &str) -> std::result::Result<Level, String> {
        name.parse::<Level>().or_else(|error| name.parse::<Mode>().map(Mode::level).map_err(|_| error))
    }

    /// The 0.21.0 `collaboration` key.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    pub struct Collaboration {
        /// The mode.
        pub mode: Mode,
        /// The specialist's domain.
        #[serde(default)]
        pub focus: Option<Focus>,
    }

    impl Collaboration {
        /// The level (and focus) that replaces this mode.
        pub fn choice(self) -> Choice {
            Choice::new(self.mode.level(), self.focus)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init::{InitOptions, init_workspace};
    use crate::isolation::{Isolation, local_file, set_local};

    fn focused() -> Choice {
        Choice::new(Level::Autonomous, Some(Focus::Security))
    }

    #[test]
    fn names_numbers_and_portuguese() {
        for (name, level) in [
            ("guided", Level::Guided),
            ("1", Level::Guided),
            ("Guiado", Level::Guided),
            ("copilot", Level::Copilot),
            ("2", Level::Copilot),
            ("copiloto", Level::Copilot),
            ("autonomous", Level::Autonomous),
            ("3", Level::Autonomous),
            ("autonomo", Level::Autonomous),
            ("Autônomo", Level::Autonomous),
        ] {
            assert_eq!(name.parse::<Level>(), Ok(level), "{name}");
        }
        assert!("4".parse::<Level>().unwrap_err().contains("guided, copilot or autonomous"));
        assert_eq!("distributed-systems".parse::<Focus>(), Ok(Focus::DistributedSystems));
        assert!("ux".parse::<Focus>().unwrap_err().contains("security"));
        assert_eq!(focused().to_string(), "autonomous (focus: security)");
        assert_eq!(Choice::new(Level::Guided, Some(Focus::Cloud)).focus(), Some(Focus::Cloud), "a focus at any level");
    }

    #[test]
    fn stored_under_the_level_key() {
        assert_eq!(serde_yaml_ng::to_string(&Choice::new(Level::Copilot, None)).unwrap().trim(), "copilot");
        let yaml = serde_yaml_ng::to_string(&focused()).unwrap();
        assert_eq!(serde_yaml_ng::from_str::<Choice>(&yaml).unwrap(), focused());
    }

    #[test]
    fn request_then_workspace_then_user() {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let paths = ws.paths();
        let copilot = Choice::new(Level::Copilot, None);
        let guided = Choice::new(Level::Guided, None);
        let user = UserConfig { level: Some(copilot), ..UserConfig::default() };

        assert_eq!(resolve(None, Some(paths), &UserConfig::default()).unwrap(), None, "nothing set: no policy");
        assert_eq!(resolve(None, Some(paths), &user).unwrap().unwrap().source, Source::User);
        assert_eq!(resolve(None, None, &user).unwrap().unwrap().choice, copilot, "outside a workspace");

        set_workspace(paths, Some(focused())).unwrap();
        let selected = resolve(None, Some(paths), &user).unwrap().unwrap();
        assert_eq!((selected.choice, selected.source), (focused(), Source::Workspace));
        let selected = resolve(Some(guided), Some(paths), &user).unwrap().unwrap();
        assert_eq!((selected.choice, selected.source), (guided, Source::Request));

        set_workspace(paths, None).unwrap();
        assert!(!local_file(paths).exists(), "an empty local file is removed");
        assert_eq!(resolve(None, Some(paths), &user).unwrap().unwrap().source, Source::User);
    }

    #[test]
    fn the_level_and_isolation_share_the_local_file_without_touching_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let paths = ws.paths();
        set_local(paths, true).unwrap();
        set_workspace(paths, Some(focused())).unwrap();
        assert!(Isolation::read(paths, ws.config()).by_local);
        set_local(paths, false).unwrap();
        assert_eq!(workspace(paths).unwrap(), Some(focused()), "turning isolation off keeps the level");
        assert!(!Isolation::read(paths, ws.config()).on(), "a level alone does not isolate");
        set_local(paths, true).unwrap();
        set_workspace(paths, None).unwrap();
        assert!(Isolation::read(paths, ws.config()).by_local, "clearing the level keeps isolation");

        std::fs::write(local_file(paths), "level: lead\n").unwrap();
        assert!(set_workspace(paths, Some(focused())).unwrap_err().to_string().contains("local.yml"));
        assert!(workspace(paths).is_err(), "an unreadable level is an error, not another level");
    }

    #[test]
    fn deprecated_modes_map_to_levels() {
        use deprecated::parse_level_or_mode;
        for (name, level) in [
            ("junior", Level::Guided),
            ("pleno", Level::Copilot),
            ("senior", Level::Autonomous),
            ("specialist", Level::Autonomous),
            ("copilot", Level::Copilot),
        ] {
            assert_eq!(parse_level_or_mode(name), Ok(level), "{name}");
        }
        assert!(parse_level_or_mode("lead").unwrap_err().contains("guided, copilot or autonomous"));
    }

    #[test]
    fn a_deprecated_mode_in_local_yml_is_read_and_migrated_on_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let paths = ws.paths();
        std::fs::write(local_file(paths), "isolated: true\ncollaboration:\n  mode: specialist\n  focus: security\n")
            .unwrap();
        assert_eq!(workspace(paths).unwrap(), Some(focused()), "specialist keeps its focus");

        set_local(paths, true).unwrap();
        let text = std::fs::read_to_string(local_file(paths)).unwrap();
        assert!(!text.contains("collaboration") && text.contains("level:"), "{text}");
        assert_eq!(workspace(paths).unwrap(), Some(focused()), "any write keeps the level");

        std::fs::write(local_file(paths), "isolated: true\ncollaboration:\n  mode: pleno\n").unwrap();
        set_workspace(paths, None).unwrap();
        let text = std::fs::read_to_string(local_file(paths)).unwrap();
        assert!(!text.contains("collaboration") && !text.contains("level:"), "{text}");
        assert!(Isolation::read(paths, ws.config()).by_local, "clearing keeps isolation");
    }
}
