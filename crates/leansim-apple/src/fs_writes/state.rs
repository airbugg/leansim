//! Size- and owner-checked state reads, and the disabled.plist store.

use super::*;

pub(super) const MAX_STATE: u64 = 1 << 20;

pub(super) fn check_size(size: u64) -> io::Result<()> {
    if size > MAX_STATE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds 1 MiB",
        ));
    }
    Ok(())
}

pub(crate) fn read_state(file: File) -> io::Result<Vec<u8>> {
    let meta = file.metadata()?;
    // SAFETY: geteuid takes no arguments.
    read_checked(file, &meta, unsafe { libc::geteuid() })
}

pub(super) fn read_checked(
    file: impl Read,
    meta: &fs::Metadata,
    owner: u32,
) -> io::Result<Vec<u8>> {
    if !meta.is_file() || meta.uid() != owner || meta.mode() & 0o022 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    read_capped(file, meta)
}

pub(crate) fn read_plist_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    read_plist_file(file)
}
pub(crate) fn read_plist_file(file: File) -> io::Result<Vec<u8>> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    read_capped(file, &meta)
}

pub(super) fn read_capped(file: impl Read, meta: &fs::Metadata) -> io::Result<Vec<u8>> {
    check_size(meta.len())?;
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
    check_size(bytes.len() as u64)?;
    Ok(bytes)
}

pub(crate) struct StoreDir(pub(super) File, bool);

impl Drop for StoreDir {
    fn drop(&mut self) {
        // Closing our fd alone can leave the lock held by a concurrent fork until exec.
        if self.1 {
            let _ = self.0.unlock();
        }
    }
}

impl StoreDir {
    pub(crate) fn open(path: &Path, create: bool) -> io::Result<Self> {
        if create {
            crate::simctl::check_cancelled()?;
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        let dir = Dir::open(path)?.file;
        let meta = dir.metadata()?;
        // SAFETY: geteuid takes no arguments.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if create {
            dir.try_lock()?;
        }
        Ok(Self(dir, create))
    }
    pub(crate) fn read(&self) -> io::Result<Vec<u8>> {
        let f = open_at(
            &self.0,
            c"disabled.plist",
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        read_state(f)
    }
    pub(crate) fn write(
        &self,
        bytes: &[u8],
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        check_size(bytes.len() as u64)?;
        replace(&self.0, c"disabled.plist", bytes, 0o644, cancel)
    }
}

#[test]
fn completed_merge_releases_lock_even_with_a_duplicate_descriptor() {
    let temp = fixtures::Temp::new();
    let dir = StoreDir::open(&temp.0, true).unwrap();
    let _duplicate = dir.0.try_clone().unwrap();
    assert!(StoreDir::open(&temp.0, true).is_err());
    drop(dir);
    StoreDir::open(&temp.0, true).unwrap();
}

#[test]
fn state_reads_reject_other_owners_and_growth_after_stat() {
    let temp = fixtures::Temp::new();
    let path = temp.0.join("state");
    fixtures::seed(&path, "{}");
    let meta = path.metadata().unwrap();
    let mut input = io::repeat(0).take(MAX_STATE + 2);
    let err = read_checked(&mut input, &meta, meta.uid() ^ 1).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(input.limit(), MAX_STATE + 2);
    let err = read_checked(&mut input, &meta, meta.uid()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(input.limit(), 1);
}
