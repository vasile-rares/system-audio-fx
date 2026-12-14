//! Where our files live under `Program Files` (D-65, D-66).
//!
//! ```text
//! C:\Program Files\system-audio-fx\sfx_apo.dll        the DLL that `audiodg` loads (registered path)
//! C:\Program Files\system-audio-fx\bin\sfx_apo.dll    the source copy the service restores from
//! C:\Program Files\system-audio-fx\bin\sfx-install-service.exe   what the Windows service runs
//! ```

use std::path::{Path, PathBuf};

/// The DLL's file name; the same one the old scripts used.
pub const DLL_NAME: &str = "sfx_apo.dll";

/// This program's file name; the service runs from `bin\` (D-69).
pub const EXE_NAME: &str = "sfx-install-service.exe";

#[derive(Debug, Clone)]
pub struct Layout {
    dir: PathBuf,
}

impl Layout {
    /// `%ProgramFiles%\system-audio-fx`.
    pub fn system() -> Self {
        let base = std::env::var_os("ProgramFiles")
            .map_or_else(|| PathBuf::from(r"C:\Program Files"), PathBuf::from);
        Self::under(base.join("system-audio-fx"))
    }

    /// Any other folder, for tests.
    pub fn under(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path written into the COM class: what `audiodg` loads.
    pub fn installed_dll(&self) -> PathBuf {
        self.dir.join(DLL_NAME)
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.dir.join("bin")
    }

    /// The program the Windows service runs.
    pub fn exe(&self) -> PathBuf {
        self.bin_dir().join(EXE_NAME)
    }

    /// The copy kept for repairs; `install` and `update` write it first.
    pub fn source_dll(&self) -> PathBuf {
        self.bin_dir().join(DLL_NAME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installed_dll_is_next_to_the_bin_folder_with_the_source_copy() {
        let layout = Layout::under(r"C:\x");
        assert_eq!(layout.installed_dll(), Path::new(r"C:\x\sfx_apo.dll"));
        assert_eq!(layout.source_dll(), Path::new(r"C:\x\bin\sfx_apo.dll"));
    }

    #[test]
    fn the_system_layout_is_under_program_files() {
        assert!(Layout::system().dir().ends_with("system-audio-fx"));
    }
}
