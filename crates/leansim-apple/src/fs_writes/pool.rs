//! One owner-only directory per simulator pool, holding its record. The
//! directory's lock serializes the commands that change that pool.

use super::*;

const RECORD: &CStr = c"pool.json";

pub(crate) fn pools_root() -> crate::Result<PathBuf> {
    Ok(crate::device::account_home()?.join("Library/Application Support/leansim/pools"))
}

fn check_private(meta: &fs::Metadata) -> io::Result<()> {
    if meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

pub(crate) struct PoolDir(StoreDir, PathBuf);

impl PoolDir {
    /// Creates the directory if needed and holds its lock until dropped.
    pub(crate) fn lock(root: &Path, name: &str) -> io::Result<Self> {
        crate::simctl::check_cancelled()?;
        let path = root.join(OsStr::from_bytes(component(name.as_ref())?.to_bytes()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let dir = StoreDir::open(&path, true)?;
        check_private(&dir.0.metadata()?)?;
        let dir = Self(dir, path);
        dir.check_current()?;
        Ok(dir)
    }

    /// Another command can delete the directory between our open and our lock.
    /// Then this lock protects nothing, and the path may be a newer pool.
    fn check_current(&self) -> io::Result<()> {
        let locked = self.0.0.metadata()?;
        match optional(fs::symlink_metadata(&self.1))? {
            Some(now) if (now.dev(), now.ino()) == (locked.dev(), locked.ino()) => Ok(()),
            _ => Err(io::ErrorKind::WouldBlock.into()),
        }
    }

    /// None when the pool has no record. Safe without the lock: writes are atomic.
    pub(crate) fn read(root: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
        let path = root.join(OsStr::from_bytes(component(name.as_ref())?.to_bytes()));
        let Some(dir) = optional(StoreDir::open(&path, false))? else {
            return Ok(None);
        };
        let Some(file) = optional(open_at(&dir.0, RECORD, libc::O_RDONLY | libc::O_NONBLOCK))?
        else {
            return Ok(None);
        };
        check_private(&file.metadata()?)?;
        read_state(file).map(Some)
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.check_current()?;
        let dir = &self.0.0;
        check_size(bytes.len() as u64)?;
        replace_from(dir, RECORD, bytes, 0o600, None, None)?;
        // The record must reach the disk before the change it announces.
        dir.sync_all()
    }

    /// Removes the record, any temporary file of a crashed write, and the
    /// directory unless something else is in it.
    pub(crate) fn remove(self) -> io::Result<()> {
        self.check_current()?;
        let dir = Dir::open(&self.1)?;
        for name in matching(&dir, |n| n.starts_with(b".leansim-"))? {
            unlink(&dir, &name, 0)?;
        }
        unlink(&dir, RECORD, 0)?;
        let parent = Dir::open(self.1.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let name = component(self.1.file_name().ok_or(io::ErrorKind::InvalidInput)?)?;
        unlink(&parent, &name, libc::AT_REMOVEDIR)
    }
}

#[test]
fn pool_records_are_private_locked_and_removed() {
    let temp = fixtures::Temp::new();
    let root = temp.0.join("leansim/pools");
    assert!(PoolDir::read(&root, "p").unwrap().is_none());
    let dir = PoolDir::lock(&root, "p").unwrap();
    assert!(PoolDir::read(&root, "p").unwrap().is_none());
    dir.write(b"one").unwrap();
    dir.write(b"two").unwrap();
    assert_eq!(PoolDir::read(&root, "p").unwrap().unwrap(), b"two");
    for (path, mode) in [("", 0o700), ("p", 0o700), ("p/pool.json", 0o600)] {
        let meta = root.join(path).metadata().unwrap();
        assert_eq!(meta.mode() & 0o777, mode);
    }
    let busy = PoolDir::lock(&root, "p").err().unwrap();
    assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
    drop(PoolDir::lock(&root, "other").unwrap());
    temp.write("leansim/pools/p/.leansim-1-1", "crashed write");
    dir.remove().unwrap();
    assert!(!root.join("p").exists());
    for bad in ["", "..", "a/b"] {
        assert!(PoolDir::lock(&root, bad).is_err());
    }
}

#[test]
fn a_lock_on_a_deleted_directory_never_reaches_the_new_one() {
    let temp = fixtures::Temp::new();
    let lock = || PoolDir::lock(&temp.0, "p");
    let old = lock().unwrap();
    old.write(b"old").unwrap();
    fs::rename(temp.0.join("p"), temp.0.join("gone")).unwrap();
    lock().unwrap().write(b"new").unwrap();
    assert!(old.write(b"old").is_err());
    assert!(old.remove().is_err());
    assert_eq!(PoolDir::read(&temp.0, "p").unwrap().unwrap(), b"new");
    lock().unwrap().remove().unwrap();

    // Whoever gets the lock has the directory that is there now.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..300 {
                    if let Ok(dir) = lock() {
                        dir.write(b"mine").unwrap();
                        dir.remove().unwrap();
                    }
                }
            });
        }
    });
}

#[test]
fn shared_or_linked_pool_records_are_refused() {
    let temp = fixtures::Temp::new();
    PoolDir::lock(&temp.0, "p").unwrap().write(b"{}").unwrap();
    temp.mode("p/pool.json", 0o644);
    assert!(PoolDir::read(&temp.0, "p").is_err());
    temp.mode("p/pool.json", 0o600);
    temp.mode("p", 0o750);
    assert!(PoolDir::lock(&temp.0, "p").is_err());
    temp.symlink("alias", &temp.0.join("p"));
    assert!(PoolDir::read(&temp.0, "alias").is_err());
    assert!(PoolDir::lock(&temp.0, "alias").is_err());
}
