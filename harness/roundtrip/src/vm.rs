//! The VMs, through `harness/vm.sh`. The caller holds the harness lock, so `vm.sh` does
//! not take it again.

use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Vm {
    pub name: String,
    script: PathBuf,
}

impl Vm {
    /// Where macOS `release` (27 or 26) runs: `target` when given, such as
    /// `host:main-mac`, else the VM `russet-macos<release>`.
    pub fn of_release(root: &Path, release: &str, target: Option<&str>) -> Vm {
        Vm {
            name: target.map_or_else(|| format!("russet-macos{release}"), str::to_owned),
            script: root.join("harness/vm.sh"),
        }
    }

    /// Whether this is a Mac used as it is, such as `host:main-mac`, where the guest
    /// scripts run as the user rather than as root.
    pub fn is_host(&self) -> bool {
        self.name.starts_with("host:")
    }

    /// Runs `vm.sh <verb> <vm> <args...>` and returns its standard output.
    fn sh(&self, verb: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(&self.script)
            .arg(verb)
            .arg(&self.name)
            .args(args)
            .output()
            .map_err(|e| format!("vm.sh: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = err.lines().rev().take(12).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            Err(format!(
                "vm.sh {verb} {} failed: {}",
                self.name,
                tail.join(" | ")
            ))
        }
    }

    /// Whether the VM is running and answers over SSH. A VM that VMPal suspended or
    /// stopped on its own (as when it relaunches to update itself) is not.
    pub fn healthy(&self) -> bool {
        self.sh("state", &[]).is_ok_and(|s| s == "running") && self.run(&["true"]).is_ok()
    }

    /// Reverts to "clean" and starts it, with `guest/` copied in.
    pub fn revert(&self) -> Result<(), String> {
        self.sh("revert", &[]).map(|_| ())
    }

    pub fn stop(&self) -> Result<(), String> {
        self.sh("stop", &[]).map(|_| ())
    }

    /// Copies `file` into the guest's `images/` and returns its guest path.
    pub fn push(&self, file: &Path) -> Result<String, String> {
        self.sh("push", &[&file.to_string_lossy()])
    }

    /// Copies `guest` out of the guest into `dir`.
    pub fn pull(&self, guest: &str, dir: &Path) -> Result<(), String> {
        self.sh("pull", &[guest, &dir.to_string_lossy()])
            .map(|_| ())
    }

    /// Runs a command in the guest and returns its output.
    pub fn run(&self, args: &[&str]) -> Result<String, String> {
        self.sh("run", args)
    }
}
