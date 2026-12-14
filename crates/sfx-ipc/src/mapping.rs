//! Opens `run\<endpoint>.bin` and maps it into memory.

use std::fs::OpenOptions;
use std::io;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::Ordering::{Acquire, Release};

use memmap2::MmapRaw;
use thiserror::Error;

use crate::layout::{LAYOUT_VERSION, MAGIC, SharedBlock};

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("cannot open the shared file: {0}")]
    Io(#[from] std::io::Error),
    #[error("the file is not a shared block (magic {found:#010x})")]
    BadMagic { found: u32 },
    #[error("the shared block has layout version {found}, this build uses {expected}")]
    VersionMismatch { found: u32, expected: u32 },
}

/// The mapped file. Both sides open it the same way; whichever comes first prepares it.
#[derive(Debug)]
pub struct SharedFile {
    map: MmapRaw,
}

impl SharedFile {
    /// Opens the file, creating and sizing it when it does not exist yet.
    ///
    /// An all-zero file is a valid empty block, so the only preparation is the version and then
    /// the magic, in that order: whoever sees the magic can trust the version. Two sides that
    /// prepare at the same moment write the same values.
    pub fn open_or_create(path: &Path) -> Result<Self, IpcError> {
        let size = size_of::<SharedBlock>();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if file.metadata()?.len() < size as u64 {
            file.set_len(size as u64)?;
        }
        let shared = Self::map(&file)?;

        let header = &shared.block().header;
        if header.magic.load(Acquire) == 0 {
            header.layout_version.store(LAYOUT_VERSION, Release);
            let _ = header.magic.compare_exchange(0, MAGIC, Release, Acquire);
        }
        shared.check_header()?;
        Ok(shared)
    }

    /// Opens a file the engine already prepared; never creates or resizes anything. A missing
    /// file is `Io` with `NotFound`: the tray reads that as "the engine is not running".
    pub fn open_existing(path: &Path) -> Result<Self, IpcError> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let shared = Self::map(&file)?;
        shared.check_header()?;
        Ok(shared)
    }

    fn map(file: &std::fs::File) -> Result<Self, IpcError> {
        let map = MmapRaw::map_raw(file)?;
        if map.len() < size_of::<SharedBlock>() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the file is too small").into());
        }
        Ok(Self { map })
    }

    fn check_header(&self) -> Result<(), IpcError> {
        let header = &self.block().header;
        let magic = header.magic.load(Acquire);
        if magic != MAGIC {
            return Err(IpcError::BadMagic { found: magic });
        }
        let found = header.layout_version.load(Acquire);
        if found != LAYOUT_VERSION {
            return Err(IpcError::VersionMismatch {
                found,
                expected: LAYOUT_VERSION,
            });
        }
        Ok(())
    }

    pub fn block(&self) -> &SharedBlock {
        // SAFETY: `map` checked that the mapping holds at least
        // `size_of::<SharedBlock>()` bytes, and a mapping starts on a page boundary, which
        // satisfies the block's alignment of 8. The mapping lives as long as `self`. Every field
        // of `SharedBlock` is an atomic, so another process writing to the same memory while we
        // hold this shared reference is allowed (atomics are `UnsafeCell` inside).
        unsafe { &*self.map.as_ptr().cast::<SharedBlock>() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LAYOUT_VERSION, MAGIC, key_hash};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-ipc-tests")
                .join(format!("{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("live.bin")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_new_file_gets_the_right_size_magic_and_version() {
        let dir = TempDir::new("new");
        let shared = SharedFile::open_or_create(&dir.file()).unwrap();
        let header = &shared.block().header;
        assert_eq!(header.magic.load(Acquire), MAGIC);
        assert_eq!(header.layout_version.load(Acquire), LAYOUT_VERSION);
        assert_eq!(
            fs::metadata(dir.file()).unwrap().len() as usize,
            std::mem::size_of::<SharedBlock>()
        );
    }

    #[test]
    fn two_openings_of_one_file_see_each_others_writes() {
        // Two mappings of one file behave like two processes: this is the tray and the APO.
        let dir = TempDir::new("two");
        let tray = SharedFile::open_or_create(&dir.file()).unwrap();
        let apo = SharedFile::open_or_create(&dir.file()).unwrap();

        let key = key_hash("pre.gain_db");
        tray.block().live.set(key, -6.0).unwrap();
        assert_eq!(apo.block().live.get(key), Some(-6.0));

        apo.block().status.heartbeat.store(41, Release);
        assert_eq!(tray.block().status.heartbeat.load(Acquire), 41);
    }

    #[test]
    fn what_was_written_is_still_there_after_everyone_closed_the_file() {
        let dir = TempDir::new("reopen");
        let key = key_hash("pre.gain_db");
        {
            let shared = SharedFile::open_or_create(&dir.file()).unwrap();
            shared.block().live.set(key, 2.5).unwrap();
        }
        let shared = SharedFile::open_or_create(&dir.file()).unwrap();
        assert_eq!(shared.block().live.get(key), Some(2.5));
    }

    #[test]
    fn a_file_of_another_layout_version_is_refused() {
        let dir = TempDir::new("version");
        {
            let shared = SharedFile::open_or_create(&dir.file()).unwrap();
            shared
                .block()
                .header
                .layout_version
                .store(LAYOUT_VERSION + 1, Relaxed);
        }
        let error = SharedFile::open_or_create(&dir.file()).unwrap_err();
        assert!(
            matches!(error, IpcError::VersionMismatch { found, .. } if found == LAYOUT_VERSION + 1),
            "{error}"
        );
    }

    #[test]
    fn a_file_that_is_not_a_shared_block_is_refused_and_left_alone() {
        let dir = TempDir::new("foreign");
        let mut bytes = vec![0_u8; std::mem::size_of::<SharedBlock>()];
        bytes[..4].copy_from_slice(&0x1234_5678_u32.to_le_bytes());
        fs::write(dir.file(), &bytes).unwrap();

        let error = SharedFile::open_or_create(&dir.file()).unwrap_err();
        assert!(
            matches!(error, IpcError::BadMagic { found: 0x1234_5678 }),
            "{error}"
        );
        assert_eq!(fs::read(dir.file()).unwrap(), bytes);
    }

    #[test]
    fn opening_an_existing_file_never_creates_one() {
        let dir = TempDir::new("existing-missing");
        let error = SharedFile::open_existing(&dir.file()).unwrap_err();
        assert!(
            matches!(&error, IpcError::Io(e) if e.kind() == std::io::ErrorKind::NotFound),
            "{error}"
        );
        assert!(!dir.file().exists());
    }

    #[test]
    fn opening_an_existing_file_sees_what_the_engine_wrote() {
        let dir = TempDir::new("existing-ok");
        let engine = SharedFile::open_or_create(&dir.file()).unwrap();
        engine.block().status.heartbeat.store(7, Release);
        let tray = SharedFile::open_existing(&dir.file()).unwrap();
        assert_eq!(tray.block().status.heartbeat.load(Acquire), 7);
    }

    #[test]
    fn an_empty_file_is_not_a_block_for_open_existing() {
        let dir = TempDir::new("existing-empty");
        fs::write(dir.file(), b"").unwrap();
        assert!(SharedFile::open_existing(&dir.file()).is_err());
        assert_eq!(fs::metadata(dir.file()).unwrap().len(), 0);
    }

    #[test]
    fn a_missing_folder_is_an_error_not_a_panic() {
        let dir = TempDir::new("nofolder");
        let path = dir.0.join("no-such-folder").join("live.bin");
        assert!(matches!(
            SharedFile::open_or_create(&path),
            Err(IpcError::Io(_))
        ));
    }
}
