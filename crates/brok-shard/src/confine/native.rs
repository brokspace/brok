//! Limiting what a native program may write, with Landlock. Only writing is
//! limited, and only where the kernel can limit all of it (ABI 3, Linux
//! 6.2): with less, nothing is applied and the limit is `unsupported`.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod linux {
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;

    use landlock::{
        ABI, AccessFs, CompatLevel, Compatible as _, PathBeneath, PathFd, Ruleset, RulesetAttr as _, RulesetCreated,
        RulesetCreatedAttr as _, RulesetError, RulesetStatus,
    };

    use super::*;

    fn ruleset() -> Result<RulesetCreated, RulesetError> {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_write(ABI::V3))?
            .create()
    }

    /// Creating a ruleset limits nothing, and fails where the limit would not
    /// be complete.
    pub fn support() -> Result<(), String> {
        ruleset().map(drop).map_err(|_| {
            "this kernel has no Landlock that limits all writing (Linux 6.2 or newer, with Landlock on)".into()
        })
    }

    /// Limits the calling thread, and all it starts, to writing in `folders`.
    pub fn restrict(folders: &[PathBuf]) -> Result<(), String> {
        let failed = |e: &dyn std::fmt::Display| format!("cannot apply the write limit: {e}");
        let mut ruleset = ruleset().map_err(|e| failed(&e))?;
        for folder in folders {
            let fd = PathFd::new(folder).map_err(|e| failed(&e))?;
            ruleset = ruleset.add_rule(PathBeneath::new(fd, AccessFs::from_write(ABI::V3))).map_err(|e| failed(&e))?;
        }
        let status = ruleset.restrict_self().map_err(|e| failed(&e))?;
        if status.ruleset != RulesetStatus::FullyEnforced {
            return Err(failed(&"the kernel applied only a part of it"));
        }
        Ok(())
    }

    /// Replaces this process with `program`, limited. Returns only why it
    /// could not.
    pub fn exec(folders: &[PathBuf], program: &OsStr, args: impl Iterator<Item = OsString>) -> String {
        if let Err(reason) = restrict(folders) {
            return reason;
        }
        let error = Command::new(program).args(args).env_remove(super::super::GUARD).exec();
        format!("cannot start `{}`: {error}", program.display())
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::{exec, support};

#[cfg(not(target_os = "linux"))]
pub(super) fn support() -> Result<(), String> {
    Err("limiting what native commands write needs Linux".into())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn exec(_: &[PathBuf], _: &OsStr, _: impl Iterator<Item = OsString>) -> String {
    "limiting what native commands write needs Linux".into()
}
