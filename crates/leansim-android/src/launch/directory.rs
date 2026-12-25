use crate::Avd;
use leansim_host::cancel;
use std::{
    ffi::CStr,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    time::Duration,
};

/// The open directory pins all snapshot reads. Closing it releases any lock.
pub(crate) struct Directory(File);

impl Directory {
    pub fn open(avd: &Avd) -> io::Result<Self> {
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&avd.path)
            .map(Self)
    }

    pub fn lock(avd: &Avd) -> io::Result<Self> {
        let dir = Self::open(avd)?;
        let mut announced = false;
        loop {
            cancel::check_cancelled()?;
            // SAFETY: dir owns the descriptor. Poll to honor cancellation even
            // on systems where signal() restarts blocking system calls.
            let rc = unsafe { libc::flock(dir.0.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                dir.verify(avd)?;
                return Ok(dir);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::WouldBlock {
                return Err(e);
            }
            if !announced {
                announced = true;
                eprintln!(
                    "waiting for the AVD lock on {} (another leansim command is using it)",
                    avd.name
                );
            }
            cancel::pause(Duration::from_millis(50))?;
        }
    }

    pub fn verify(&self, avd: &Avd) -> io::Result<()> {
        let old = self.0.metadata()?;
        let now = Self::open(avd)?.0.metadata()?;
        if (old.dev(), old.ino()) != (now.dev(), now.ino()) {
            return Err(io::Error::other("AVD directory changed"));
        }
        Ok(())
    }

    pub fn default_boot(&self) -> io::Result<Self> {
        let snapshots = Self(self.child(c"snapshots", true)?);
        snapshots.child(c"default_boot", true).map(Self)
    }

    pub fn regular(&self, name: &CStr) -> io::Result<File> {
        self.child(name, false)
    }

    fn child(&self, name: &CStr, directory: bool) -> io::Result<File> {
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        if directory {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: the directory is pinned, callers supply single C components,
        // and the read-only flags never need a mode argument.
        let fd = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat supplied a new owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        if !directory && !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular snapshot file"));
        }
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Fixture;
    use std::{fs, time::Instant};

    #[test]
    fn independent_directory_descriptors_serialize_without_lock_files() {
        let f = Fixture::new();
        let path = f.root.join("avd/Pixel.avd");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("config.ini"), "abi.type=arm64-v8a").unwrap();
        fs::write(f.root.join("avd/Pixel.ini"), "path.rel=avd/Pixel.avd").unwrap();
        let avd = &f.paths.discover().unwrap()[0];
        let first = Directory::lock(avd).unwrap();
        let other = Directory::open(avd).unwrap();
        let probe = || {
            // SAFETY: the other descriptor stays open through both probes.
            unsafe { libc::flock(other.0.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }
        };
        assert_eq!(probe(), -1);
        drop(first);
        // A program another test starts right now shares the lock until its exec.
        let end = Instant::now() + Duration::from_secs(5);
        while probe() != 0 {
            assert!(Instant::now() < end, "still locked");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fs::read_dir(path).unwrap().count(), 1);
    }
}
