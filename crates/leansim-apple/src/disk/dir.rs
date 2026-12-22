//! Enumerate and resolve names relative to held directories. Paths are for reporting only.
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

pub(crate) struct Dir {
    pub file: File,
    pub path: PathBuf,
    pub identity: (u64, u64),
}

pub(crate) fn is_dir(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

pub(crate) fn identity(stat: &libc::stat) -> (u64, u64) {
    #[cfg(target_os = "macos")]
    let dev = stat.st_dev as u64;
    #[cfg(target_os = "linux")]
    let dev = stat.st_dev;
    (dev, stat.st_ino)
}

pub(crate) fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(io::Error::other("invalid cleanup path component"));
    }
    Ok(CString::new(name.as_bytes())?)
}

fn open_dir_at(file: &File, name: &CStr) -> io::Result<File> {
    crate::fs_writes::open_at(file, name, libc::O_DIRECTORY)
}

impl Dir {
    fn new(file: File, path: PathBuf) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            file,
            path,
            identity: (meta.dev(), meta.ino()),
        })
    }

    pub fn set_root(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(path)?;
        Self::new(file, path.to_owned())
    }

    pub fn regular_file(&self, name: &str) -> io::Result<File> {
        let stat = self.stat(name.as_ref(), true)?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(io::Error::other("expected a regular file"));
        }
        let file =
            crate::fs_writes::open_at(&self.file, &component(name.as_ref())?, libc::O_NONBLOCK)?;
        let meta = file.metadata()?;
        if !meta.is_file() || (meta.dev(), meta.ino()) != identity(&stat) {
            return Err(io::Error::other("file changed while opening it"));
        }
        Ok(file)
    }

    pub fn matches(&self, name: &OsStr, stat: &libc::stat, aliases: &[&str]) -> io::Result<bool> {
        for alias in aliases {
            if name.eq_ignore_ascii_case(OsStr::new(alias)) {
                return Ok(true);
            }
            match self.stat(alias.as_ref(), true) {
                Ok(other) if identity(&other) == identity(stat) => return Ok(true),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(false)
    }

    pub fn walk(
        &self,
        allow_denied: bool,
        mut visit: impl FnMut(&Dir, &OsStr, &libc::stat) -> io::Result<bool>,
    ) -> io::Result<()> {
        let root = Self::new(self.file.try_clone()?, self.path.clone())?;
        let mut stack = vec![(root, self.names()?.into_iter())];
        while let Some((dir, names)) = stack.last_mut() {
            let Some(name) = names.next() else {
                stack.pop();
                continue;
            };
            // A booted simulator churns tmp, Caches and Logs, so an entry can
            // vanish between readdir and stat or open. Skip it rather than
            // failing the whole scan; simslim aborts here.
            let stat = match dir.stat(&name, true) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            if visit(dir, &name, &stat)? && is_dir(&stat) {
                let child = match dir.child(&name, &stat) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) if allow_denied && e.kind() == io::ErrorKind::PermissionDenied => {
                        continue;
                    }
                    other => other?,
                };
                let entries = match child.names() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    other => other?,
                };
                stack.push((child, entries.into_iter()));
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
            .open(path)?;
        Self::new(file, path.to_owned())
    }

    #[cfg(target_os = "linux")]
    pub fn open(path: &Path) -> io::Result<Self> {
        // Linux lacks O_NOFOLLOW_ANY, so open one component at a time.
        let mut file = File::open("/")?;
        for name in path.strip_prefix("/").map_err(io::Error::other)?.iter() {
            file = open_dir_at(&file, &component(name)?)?;
        }
        Self::new(file, path.to_owned())
    }

    pub fn stat(&self, name: &OsStr, confined: bool) -> io::Result<libc::stat> {
        crate::simctl::check_cancelled()?;
        let name = component(name)?;
        let mut out = MaybeUninit::uninit();
        // SAFETY: valid descriptor and string, with storage for one stat, read only on success.
        let stat = unsafe {
            if libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                out.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            out.assume_init()
        };
        #[cfg(test)]
        let stat = STAT_HOOK.with(|hook| {
            let mut stat = stat;
            if let Some(f) = hook.borrow().as_ref() {
                f(
                    &self.path.join(OsStr::from_bytes(name.to_bytes())),
                    &mut stat,
                );
            }
            stat
        });
        if confined && identity(&stat).0 != self.identity.0 {
            return Err(io::Error::other("refusing to cross filesystem boundary"));
        }
        Ok(stat)
    }

    pub fn child(&self, name: &OsStr, expected: &libc::stat) -> io::Result<Self> {
        let file = open_dir_at(&self.file, &component(name)?)?;
        let dir = Self::new(file, self.path.join(name))?;
        if dir.identity != identity(expected) {
            return Err(io::Error::other("directory changed while opening it"));
        }
        Ok(dir)
    }

    pub fn descendant(&self, relative: &Path, clearing: bool) -> io::Result<Option<Self>> {
        self.resolve(relative, clearing, &HashSet::new(), &mut Vec::new())
    }

    pub fn resolve(
        &self,
        relative: &Path,
        clearing: bool,
        covered: &HashSet<(u64, u64)>,
        skipped: &mut Vec<PathBuf>,
    ) -> io::Result<Option<Self>> {
        let target = self.path.join(relative);
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::other(format!(
                "refusing cleanup path outside simulator data: {}",
                target.display()
            )));
        }
        let mut current = None;
        for name in relative.iter() {
            let parent = current.as_ref().unwrap_or(self);
            let stat = match parent.stat(name, true) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                other => other?,
            };
            if !is_dir(&stat) {
                if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
                    skipped.push(parent.path.join(name));
                }
                if clearing {
                    return Err(io::Error::other(format!(
                        "refusing to clear non-directory target {}",
                        target.display()
                    )));
                }
                return Ok(None);
            }
            if covered.contains(&identity(&stat)) {
                return Ok(None);
            }
            current = Some(parent.child(name, &stat)?);
        }
        Ok(current)
    }

    pub fn names(&self) -> io::Result<Vec<OsString>> {
        let stream = Stream::open(&self.file)?;
        let mut names = Vec::new();
        loop {
            crate::simctl::check_cancelled()?;
            // SAFETY: exclusive access to this stream. Copy d_name before advancing.
            let name = unsafe {
                #[cfg(target_os = "macos")]
                let errno = libc::__error();
                #[cfg(target_os = "linux")]
                let errno = libc::__errno_location();
                *errno = 0;
                let entry = libc::readdir(stream.0);
                if entry.is_null() {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(0) {
                        return Err(error);
                    }
                    return Ok(names);
                }
                CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes()
            };
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name.to_vec()));
            }
        }
    }
}

#[cfg(test)]
type StatHook = Box<dyn Fn(&Path, &mut libc::stat)>;
#[cfg(test)]
thread_local! {
    pub(crate) static STAT_HOOK: std::cell::RefCell<Option<StatHook>> = const { std::cell::RefCell::new(None) };
}

struct Stream(*mut libc::DIR);
impl Stream {
    fn open(file: &File) -> io::Result<Self> {
        // A fresh open gives each scan its own directory offset.
        let file = open_dir_at(file, c".")?;
        // SAFETY: the stream takes ownership of the descriptor only on success.
        let stream = unsafe { libc::fdopendir(file.as_raw_fd()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ = file.into_raw_fd();
        Ok(Self(stream))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: fdopendir transferred exclusive ownership to this guard.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

pub fn raise_limit() {
    // SAFETY: both calls use a live rlimit and only change our soft descriptor limit.
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            let desired = limit.rlim_max.min(8192);
            if desired > limit.rlim_cur {
                limit.rlim_cur = desired;
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    }
}

#[test]
fn stream_closes_on_early_return() {
    let temp = crate::fs_writes::disk_fixture::Temp::new();
    let dir = Dir::open(&temp.0).unwrap();
    let fd = {
        let stream = Stream::open(&dir.file).unwrap();
        // SAFETY: stream owns a live directory stream.
        unsafe { libc::dirfd(stream.0) }
    };
    assert!(fd >= 0);
    let mut stat = MaybeUninit::uninit();
    // SAFETY: fstat initializes stat on success. Other test threads can reuse fd.
    unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) == 0 {
            assert_ne!(identity(&stat.assume_init()), dir.identity);
        }
    }
}
