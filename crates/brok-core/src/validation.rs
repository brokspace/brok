//! `validation:` in `brok.yml`: the checks of a project, as profiles of
//! commands. This module only describes and validates them. Running them
//! needs the user's approval, because the file comes with the repository
//! ([ADR 0019](https://github.com/brokspace/brok/blob/staging/docs/adr/0019-validation-profiles-and-approval.md)).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::is_link_name;

/// Longest a step may be allowed to run: one day.
const MAX_TIMEOUT_SECS: u64 = 86_400;

/// `validation:` section. Absent in a workspace without checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ValidationConfig {
    /// Named sets of steps. `default` is the one used when none is named.
    pub profiles: BTreeMap<String, ValidationProfile>,
}

impl ValidationConfig {
    /// Whether there is nothing to run.
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

/// `validation.profiles.<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidationProfile {
    /// Steps, run in this order.
    pub steps: Vec<ValidationStep>,
}

/// One check: a program and its arguments, never a shell command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidationStep {
    /// Name shown in results, unique in its profile.
    pub name: String,
    /// Program to run: a name found on `PATH`, or a path.
    pub command: String,
    /// Arguments, passed as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Globs, relative to the workspace, that make the step apply when only
    /// changed or staged files are checked. Empty: it always applies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Seconds before the step is ended and counted as failed.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Whether the overall result depends on it.
    #[serde(default = "default_required")]
    pub required: bool,
}

fn default_timeout_secs() -> u64 {
    600
}

fn default_required() -> bool {
    true
}

/// What is wrong with the section, one message per problem.
pub(crate) fn validate(config: &ValidationConfig) -> Vec<String> {
    let mut errors = Vec::new();
    for (profile, definition) in &config.profiles {
        let at = format!("validation.profiles.{profile}");
        if !is_link_name(profile) {
            errors.push(format!(
                "validation.profiles: `{profile}` is not a valid name (letters, digits, `-`, `_` and `.`, not starting with `.`)"
            ));
        }
        if definition.steps.is_empty() {
            errors.push(format!("{at}.steps must list at least one step"));
        }
        let mut names = BTreeSet::new();
        for (index, step) in definition.steps.iter().enumerate() {
            let name = step.name.trim();
            let at = if name.is_empty() { format!("{at}.steps[{index}]") } else { format!("{at}.{name}") };
            if name.is_empty() {
                errors.push(format!("{at}: `name` must not be empty"));
            } else if !names.insert(name) {
                errors.push(format!("{at}: two steps have this name"));
            }
            if step.command.trim().is_empty() {
                errors.push(format!("{at}: `command` must not be empty"));
            } else if step.command.contains(char::is_whitespace) && !step.command.contains(['/', '\\']) {
                errors.push(format!("{at}: `command` is one program; put its arguments in `args`"));
            }
            if std::iter::once(&step.command).chain(&step.args).any(|part| part.contains('\0')) {
                errors.push(format!("{at}: `command` and `args` must not contain a NUL character"));
            }
            if !(1..=MAX_TIMEOUT_SECS).contains(&step.timeout_secs) {
                errors.push(format!("{at}: `timeout_secs` must be between 1 and {MAX_TIMEOUT_SECS}"));
            }
            if step.paths.iter().any(|path| !is_relative_glob(path)) {
                errors.push(format!(
                    "{at}: `paths` must be relative to the workspace (no `..`, not empty, `/` between folders)"
                ));
            }
            for path in &step.paths {
                if let Err(e) = crate::verify::glob(path) {
                    errors.push(format!("{at}: `paths`: {e}"));
                }
            }
        }
    }
    errors
}

/// A glob that stays inside the workspace, written the same on every platform.
fn is_relative_glob(glob: &str) -> bool {
    let drive = glob.as_bytes().get(1) == Some(&b':');
    !glob.trim().is_empty()
        && !glob.starts_with('/')
        && !glob.contains('\\')
        && !drive
        && glob.split('/').all(|part| part != "..")
}

#[cfg(test)]
mod tests {
    use crate::BrokConfig;

    fn parse(steps: &str) -> crate::Result<BrokConfig> {
        BrokConfig::from_yaml(&format!("validation:\n  profiles:\n    default:\n      steps:\n{steps}"))
    }

    fn problem(steps: &str) -> String {
        parse(steps).expect_err("the configuration is invalid").to_string()
    }

    #[test]
    fn a_step_needs_only_a_name_and_a_command() {
        let config = parse("        - name: tests\n          command: cargo\n          args: [test]\n").unwrap();
        let step = &config.validation.profiles["default"].steps[0];
        assert_eq!(step.args, ["test"]);
        assert_eq!(step.timeout_secs, 600);
        assert!(step.required);
        assert!(step.paths.is_empty());
    }

    #[test]
    fn a_workspace_without_checks_writes_no_section() {
        let yaml = serde_yaml_ng::to_string(&BrokConfig::default()).unwrap();
        assert!(!yaml.contains("validation"), "{yaml}");
    }

    #[test]
    fn a_program_may_be_a_path_with_spaces() {
        parse("        - name: tests\n          command: 'C:\\Program Files\\tool\\run.exe'\n").unwrap();
    }

    #[test]
    fn mistakes_are_named() {
        for (steps, expected) in [
            ("        []\n", "at least one step"),
            ("        - name: a\n          command: cargo test\n", "put its arguments in `args`"),
            ("        - name: a\n          command: ' '\n", "`command` must not be empty"),
            ("        - name: ' '\n          command: cargo\n", "`name` must not be empty"),
            ("        - name: a\n          command: x\n        - name: a\n          command: y\n", "two steps"),
            ("        - name: a\n          command: x\n          timeout_secs: 0\n", "`timeout_secs`"),
            ("        - name: a\n          command: x\n          paths: [../other]\n", "`paths`"),
            ("        - name: a\n          command: x\n          paths: [/etc]\n", "`paths`"),
            ("        - name: a\n          command: x\n          paths: ['C:/x']\n", "`paths`"),
            ("        - name: a\n          command: x\n          paths: ['src/[']\n", "unclosed character class"),
            ("        - name: a\n          command: x\n          shell: true\n", "shell"),
            ("        - name: a\n", "command"),
        ] {
            let found = problem(steps);
            assert!(found.contains(expected), "{steps:?} gave {found}");
        }
    }

    #[test]
    fn saving_keeps_the_section_and_the_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let text = "version: 1\nvalidation:\n  profiles:\n    default:\n      steps:\n        # Formatting first: it is fast.\n        - name: format\n          command: cargo\n          args: [fmt, --check]\nsearch:\n  limit: 8\n";
        std::fs::write(&path, text).unwrap();
        let mut config = BrokConfig::load(&path).unwrap();
        config.search.limit = 12;
        config.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# Formatting first"), "{saved}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }
}
