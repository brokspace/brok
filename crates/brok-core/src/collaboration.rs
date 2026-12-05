//! Collaboration modes: how a developer wants agents to work with them
//! (brokspace/brok#75).
//!
//! A mode is a collaboration policy (how much to explain, ask and do without
//! stopping), never a different model or a lower bar for safety and checks.
//! The policy text is the built-in `collaboration-mode` skill, which a
//! workspace can override like any skill; this module only stores and
//! resolves which mode applies:
//!
//! 1. a per-request override (`brok ask --mode senior`);
//! 2. this workspace on this machine (`.brokspace/local.yml`, never committed,
//!    because a mode belongs to the person, not the repository);
//! 3. the user's default (`config.yml` in the user configuration directory);
//! 4. none: requests carry no policy, as before modes existed.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::user::UserConfig;
use crate::workspace::WorkspacePaths;

/// One of the four collaboration modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Teaching: explanations, small steps, checkpoints.
    Junior,
    /// Balanced (mid-level): a short plan, the decisions that matter.
    Pleno,
    /// Concise and more autonomous: architecture, regressions, trade-offs.
    Senior,
    /// Deep analysis of one domain (the focus).
    Specialist,
}

impl Mode {
    /// Every mode, in order of autonomy.
    pub const ALL: [Mode; 4] = [Mode::Junior, Mode::Pleno, Mode::Senior, Mode::Specialist];

    /// The name stored and shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Junior => "junior",
            Mode::Pleno => "pleno",
            Mode::Senior => "senior",
            Mode::Specialist => "specialist",
        }
    }

    /// One line on what the mode does.
    pub fn summary(self) -> &'static str {
        match self {
            Mode::Junior => {
                "teaching: explains concepts and decisions, small steps, checkpoints before important changes"
            }
            Mode::Pleno => "balanced: a concise plan, the decisions that matter, targeted checks, risks in a line",
            Mode::Senior => "concise and more autonomous: architecture, regressions, thorough tests, trade-offs",
            Mode::Specialist => "deep analysis of one domain (--focus): edge cases, failure scenarios, evidence",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = String;

    /// Accepts the English and Brazilian Portuguese names.
    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        match name.trim().to_lowercase().as_str() {
            "junior" | "júnior" => Ok(Mode::Junior),
            "pleno" | "mid" | "mid-level" => Ok(Mode::Pleno),
            "senior" | "sênior" => Ok(Mode::Senior),
            "specialist" | "especialista" => Ok(Mode::Specialist),
            other => Err(format!("unknown mode `{other}`: use junior, pleno, senior or specialist")),
        }
    }
}

/// The domain a specialist goes deep on.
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

/// A mode, with a focus for `specialist`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collaboration {
    /// The mode.
    pub mode: Mode,
    /// The specialist's domain; only with `specialist`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<Focus>,
}

impl Collaboration {
    /// A mode and an optional focus; a focus needs `specialist`.
    pub fn new(mode: Mode, focus: Option<Focus>) -> std::result::Result<Self, String> {
        if focus.is_some() && mode != Mode::Specialist {
            return Err(format!("a focus is for the specialist mode, not {mode}"));
        }
        Ok(Self { mode, focus })
    }
}

impl fmt::Display for Collaboration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.focus {
            Some(focus) => write!(f, "{} (focus: {focus})", self.mode),
            None => write!(f, "{}", self.mode),
        }
    }
}

/// Where the mode in effect was set.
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

/// The mode in effect and where it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected {
    /// The mode.
    pub collaboration: Collaboration,
    /// Who set it.
    pub source: Source,
}

/// The mode that applies: `request`, else this workspace's (when `paths` is
/// given), else the user's default. An unreadable local file is reported,
/// because silently falling back to another mode would surprise.
pub fn resolve(
    request: Option<Collaboration>,
    paths: Option<&WorkspacePaths>,
    user: &UserConfig,
) -> Result<Option<Selected>> {
    if let Some(collaboration) = request {
        return Ok(Some(Selected { collaboration, source: Source::Request }));
    }
    if let Some(collaboration) = paths.map(workspace).transpose()?.flatten() {
        return Ok(Some(Selected { collaboration, source: Source::Workspace }));
    }
    Ok(user.collaboration.map(|collaboration| Selected { collaboration, source: Source::User }))
}

/// The mode set for this workspace on this machine.
pub fn workspace(paths: &WorkspacePaths) -> Result<Option<Collaboration>> {
    crate::isolation::read_local(paths).map(|file| file.collaboration).map_err(CoreError::Config)
}

/// Sets (or with `None` clears) the mode of this workspace on this machine.
/// The isolation setting kept in the same file is left as it is.
pub fn set_workspace(paths: &WorkspacePaths, collaboration: Option<Collaboration>) -> Result<()> {
    let mut file = crate::isolation::read_local(paths).map_err(|problem| {
        CoreError::Config(format!("{problem}; fix or remove {}", crate::isolation::local_file(paths).display()))
    })?;
    file.collaboration = collaboration;
    crate::isolation::write_local(paths, &file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init::{InitOptions, init_workspace};
    use crate::isolation::{Isolation, local_file, set_local};

    fn specialist() -> Collaboration {
        Collaboration::new(Mode::Specialist, Some(Focus::Security)).unwrap()
    }

    #[test]
    fn names_in_english_and_portuguese() {
        for (name, mode) in [
            ("junior", Mode::Junior),
            ("Júnior", Mode::Junior),
            ("pleno", Mode::Pleno),
            ("mid-level", Mode::Pleno),
            ("sênior", Mode::Senior),
            ("especialista", Mode::Specialist),
        ] {
            assert_eq!(name.parse::<Mode>(), Ok(mode), "{name}");
        }
        assert!("lead".parse::<Mode>().unwrap_err().contains("junior, pleno, senior or specialist"));
        assert_eq!("distributed-systems".parse::<Focus>(), Ok(Focus::DistributedSystems));
        assert!("ux".parse::<Focus>().unwrap_err().contains("security"));
        assert!(Collaboration::new(Mode::Senior, Some(Focus::Security)).is_err());
        assert_eq!(specialist().to_string(), "specialist (focus: security)");
    }

    #[test]
    fn request_then_workspace_then_user() {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let paths = ws.paths();
        let senior = Collaboration::new(Mode::Senior, None).unwrap();
        let junior = Collaboration::new(Mode::Junior, None).unwrap();
        let user = UserConfig { collaboration: Some(senior), ..UserConfig::default() };

        assert_eq!(resolve(None, Some(paths), &UserConfig::default()).unwrap(), None, "nothing set: no policy");
        assert_eq!(resolve(None, Some(paths), &user).unwrap().unwrap().source, Source::User);
        assert_eq!(resolve(None, None, &user).unwrap().unwrap().collaboration, senior, "outside a workspace");

        set_workspace(paths, Some(specialist())).unwrap();
        let selected = resolve(None, Some(paths), &user).unwrap().unwrap();
        assert_eq!((selected.collaboration, selected.source), (specialist(), Source::Workspace));
        let selected = resolve(Some(junior), Some(paths), &user).unwrap().unwrap();
        assert_eq!((selected.collaboration, selected.source), (junior, Source::Request));

        set_workspace(paths, None).unwrap();
        assert!(!local_file(paths).exists(), "an empty local file is removed");
        assert_eq!(resolve(None, Some(paths), &user).unwrap().unwrap().source, Source::User);
    }

    #[test]
    fn the_mode_and_isolation_share_the_local_file_without_touching_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let paths = ws.paths();
        set_local(paths, true).unwrap();
        set_workspace(paths, Some(specialist())).unwrap();
        assert!(Isolation::read(paths, ws.config()).by_local);
        set_local(paths, false).unwrap();
        assert_eq!(workspace(paths).unwrap(), Some(specialist()), "turning isolation off keeps the mode");
        assert!(!Isolation::read(paths, ws.config()).on(), "a mode alone does not isolate");
        set_local(paths, true).unwrap();
        set_workspace(paths, None).unwrap();
        assert!(Isolation::read(paths, ws.config()).by_local, "clearing the mode keeps isolation");

        std::fs::write(local_file(paths), "collaboration: {mode: lead}\n").unwrap();
        assert!(set_workspace(paths, Some(specialist())).unwrap_err().to_string().contains("local.yml"));
        assert!(workspace(paths).is_err(), "an unreadable mode is an error, not another mode");
    }
}
