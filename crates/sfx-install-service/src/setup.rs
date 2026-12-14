//! The parts of `install`, `device add` and `uninstall` that touch folders, permissions and
//! `reg.exe` (Windows only). The permissions are the ones the old scripts set (D-23, D-35, D-46),
//! plus two folders only administrators may write (D-63, D-68).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use sfx_ipc::paths;

use crate::winsys::WindowsSystem;

/// LOCAL SERVICE, SYSTEM, Administrators and Users, by SID so the names can be in any language.
const LOCAL_SERVICE: &str = "*S-1-5-19";
const SYSTEM: &str = "*S-1-5-18";
const ADMINS: &str = "*S-1-5-32-544";
const USERS: &str = "*S-1-5-32-545";

fn icacls(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("icacls.exe")
        .arg(dir)
        .args(args)
        .output()
        .context("cannot run icacls")?;
    if !out.status.success() {
        bail!(
            "icacls failed on {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    Ok(())
}

/// Makes every folder of `%ProgramData%\system-audio-fx` the service and the APO need, with the
/// right permissions. Safe to run again.
pub fn prepare_folders() -> Result<()> {
    let root = paths::root();
    let folders: [(PathBuf, Vec<String>); 6] = [
        // The APO (LOCAL SERVICE) writes its log here.
        (root.join("logs"), grant(&[(LOCAL_SERVICE, "M")])),
        // The APO reads, the tray (a user) writes the configs.
        (
            paths::config_dir(),
            grant(&[(LOCAL_SERVICE, "R"), (USERS, "M")]),
        ),
        // Both sides write the shared-memory files.
        (
            paths::run_dir(),
            grant(&[(LOCAL_SERVICE, "M"), (USERS, "M")]),
        ),
        // What the install service manages: anybody may read, only administrators write.
        (paths::install_dir(), locked(&[(USERS, "R")])),
        // What the service tells the tray (`install-status.json`): everybody reads (D-69).
        (paths::state_dir(), locked(&[(USERS, "R")])),
        // Registry exports: administrators only.
        (paths::backup_dir(), locked(&[])),
    ];
    for (dir, args) in &folders {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        icacls(dir, &args)?;
    }
    Ok(())
}

fn grant(who: &[(&str, &str)]) -> Vec<String> {
    let mut args = vec!["/grant".to_string()];
    args.extend(
        who.iter()
            .map(|(sid, right)| format!("{sid}:(OI)(CI){right}")),
    );
    args
}

/// No inherited permissions; SYSTEM and Administrators full, then `who`.
fn locked(who: &[(&str, &str)]) -> Vec<String> {
    let mut args = vec!["/inheritance:r".to_string(), "/grant:r".to_string()];
    for (sid, right) in [(SYSTEM, "F"), (ADMINS, "F")].iter().chain(who) {
        args.push(format!("{sid}:(OI)(CI){right}"));
    }
    args
}

/// `reg export` of the endpoint's `FxProperties` into `backup\`, before anything is changed.
pub fn export_fx_properties(id: &str) -> Result<PathBuf> {
    let dir = paths::backup_dir();
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let file = dir.join(format!("{stamp}-{}.reg", &id[..8.min(id.len())]));
    let out = Command::new("reg.exe")
        .args(["export", &WindowsSystem::fx_key_for_export(id)])
        .arg(&file)
        .arg("/y")
        .output()
        .context("cannot run reg.exe")?;
    if !out.status.success() || !file.exists() {
        bail!(
            "could not export the registry key of {id}; nothing was changed ({})",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_has_inheritance_flags_and_a_locked_folder_starts_with_system_and_admins() {
        assert_eq!(
            grant(&[(USERS, "M"), (LOCAL_SERVICE, "R")]),
            ["/grant", "*S-1-5-32-545:(OI)(CI)M", "*S-1-5-19:(OI)(CI)R"]
        );
        assert_eq!(
            locked(&[(USERS, "R")]),
            [
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
                "*S-1-5-32-545:(OI)(CI)R"
            ]
        );
        assert_eq!(locked(&[]).len(), 4);
    }
}
