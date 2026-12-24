use super::*;
use leansim_host::cancel;
use std::time::{Duration, Instant};

const STATE: &CStr = c"state.json";
const EVENTS: &CStr = c"events.jsonl";
const OLD: &CStr = c"events.jsonl.1";

pub(crate) struct QueueDir {
    dir: StoreDir,
    path: PathBuf,
}

fn private(file: &File) -> io::Result<u64> {
    let m = file.metadata()?;
    // SAFETY: geteuid takes no arguments.
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o777 != 0o600
        || m.nlink() > 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(m.len())
}

impl QueueDir {
    fn open(path: &Path, lock: bool) -> io::Result<Self> {
        let dir = StoreDir::open(path, lock)?;
        let q = Self {
            dir,
            path: path.into(),
        };
        q.current()?;
        Ok(q)
    }
    fn current(&self) -> io::Result<()> {
        let meta = self.dir.0.metadata()?;
        let now = self.path.symlink_metadata()?;
        if meta.mode() & 0o777 != 0o700 || (now.dev(), now.ino()) != (meta.dev(), meta.ino()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    pub fn lock(path: &Path) -> io::Result<Self> {
        cancel::check_cancelled()?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if optional(Dir::open(parent))?.is_none() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
            Dir::open(parent)?;
        }
        let start = Instant::now();
        loop {
            match Self::open(path, true) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if start.elapsed() >= Duration::from_secs(10) {
                        return Err(io::Error::other("queue lock timed out"));
                    }
                    cancel::pause(Duration::from_millis(50))?;
                }
                result => return result,
            }
        }
    }
    /// `None` while another process holds it.
    pub fn try_lock(path: &Path) -> io::Result<Option<Self>> {
        match Self::open(path, true) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            result => result.map(Some),
        }
    }
    pub fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
        match optional(Self::open(path, false))? {
            None => Ok(None),
            Some(q) => q.load(),
        }
    }
    pub fn load(&self) -> io::Result<Option<Vec<u8>>> {
        let Some(file) = optional(open_at(
            &self.dir.0,
            STATE,
            libc::O_RDONLY | libc::O_NONBLOCK,
        ))?
        else {
            return Ok(None);
        };
        private(&file)?;
        read_state(file).map(Some)
    }
    pub fn store(&self, bytes: &[u8]) -> io::Result<()> {
        self.store_with_sync(bytes, File::sync_all)
    }
    fn store_with_sync(&self, bytes: &[u8], sync: fn(&File) -> io::Result<()>) -> io::Result<()> {
        check_size(bytes.len() as u64)?;
        self.current()?;
        replace_from(&self.dir.0, STATE, bytes, 0o600, None, None)?;
        let _ = sync(&self.dir.0);
        Ok(())
    }
    pub fn log(&self, id: &str, state: &leansim_core::queue::State) -> io::Result<(File, PathBuf)> {
        if !valid_id(id) {
            return Err(io::Error::other("invalid job ID"));
        }
        self.current()?;
        let path = self.path.join("logs");
        // SAFETY: fixed name relative to the locked directory.
        if unsafe { libc::mkdirat(self.dir.0.as_raw_fd(), c"logs".as_ptr(), 0o700) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let logs = Dir::open(&path)?;
        let m = logs.file.metadata()?;
        if m.uid() != self.dir.0.metadata()?.uid() || m.mode() & 0o777 != 0o700 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let cutoff = crate::queue::wall().0 as i64 - 7 * 86400;
        for name in logs.names()? {
            if let Some(old) = name.to_str().and_then(|n| n.strip_suffix(".log"))
                && valid_id(old)
                && !state.entries.iter().any(|e| e.id == old)
                && let Ok(st) = logs.stat(&name, true)
                && st.st_mode & libc::S_IFMT == libc::S_IFREG
                && st.st_mtime < cutoff
            {
                let _ = unlink(&logs, &component(&name)?, 0);
            }
        }
        let name = format!("{id}.log");
        let log = open_at(
            &logs.file,
            &component(name.as_ref())?,
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        )?;
        log.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok((log, path.join(name)))
    }

    pub fn append(&self, bytes: &[u8]) -> io::Result<()> {
        self.current()?;
        let dir = &self.dir.0;
        let open = || {
            open_at(
                dir,
                EVENTS,
                libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_NONBLOCK,
            )
        };
        let mut file = open()?;
        if private(&file)? + bytes.len() as u64 > 5_000_000 {
            if let Some(old) = optional(open_at(dir, OLD, libc::O_RDONLY | libc::O_NONBLOCK))? {
                private(&old)?;
            }
            let fd = dir.as_raw_fd();
            // SAFETY: fixed single components in the same locked directory.
            if unsafe { libc::renameat(fd, EVENTS.as_ptr(), fd, OLD.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            file = open()?;
            private(&file)?;
        }
        file.write_all(bytes)
    }
}

pub fn valid_id(id: &str) -> bool {
    let mut parts = id.split('-');
    [16, 5, 8].into_iter().all(|limit| {
        parts.next().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= limit
                && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    }) && parts.next().is_none()
}

const HEADER: &[u8] = b"# Generated by leansim queue\n";

/// Without text it only checks that the file is ours.
pub(crate) fn metrics_file(path: &str, text: Option<&str>) -> io::Result<()> {
    if !path.ends_with(".prom") || !Path::new(path).is_absolute() {
        return Err(io::Error::other("expected an absolute .prom path"));
    }
    let path = Path::new(path);
    let dir = Dir::open(path.parent().unwrap())?;
    let name = path.file_name().unwrap();
    let check = || {
        let Some(mut file) = optional(dir.regular_file(name.to_str().unwrap()))? else {
            return if text.is_some() {
                Ok(())
            } else {
                Err(io::Error::other("metrics file missing"))
            };
        };
        let mut header = [0; HEADER.len()];
        // SAFETY: geteuid takes no arguments.
        if file.metadata()?.uid() != unsafe { libc::geteuid() }
            || file.read_exact(&mut header).is_err()
            || header != HEADER
        {
            return Err(io::Error::other("foreign metrics file"));
        }
        Ok(())
    };
    let Some(text) = text else {
        return check();
    };
    atomic_write(&dir.file, &component(name)?, |file| {
        file.write_all(HEADER)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        check()
    })
}

#[test]
fn queue_limits_and_rotation() {
    let t = fixtures::Temp::new();
    let path = t.0.join("queue");
    let q = QueueDir::lock(&path).unwrap();
    q.store_with_sync(b"{}", |_| Err(io::Error::other("fsync")))
        .unwrap();
    assert!(q.store(&vec![0; 1 + MAX_STATE as usize]).is_err());
    assert_eq!(QueueDir::read(&path).unwrap().unwrap(), b"{}");
    q.append(b"a\n").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(path.join("events.jsonl"))
        .unwrap()
        .set_len(5_000_000)
        .unwrap();
    q.append(b"b\n").unwrap();
    assert_eq!(fs::read(path.join("events.jsonl")).unwrap(), b"b\n");
    assert_eq!(
        path.join("events.jsonl.1").metadata().unwrap().len(),
        5_000_000
    );
    t.mode("queue/state.json", 0o644);
    assert!(q.load().is_err());
    t.symlink("queue/link", &path.join("state.json"));
    assert!(QueueDir::read(&path.join("link")).is_err());
}
