use crate::{Device, device::WatchHint};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) use crate::device::watch_device as read_device;

pub(super) fn changed_since_shutdown(dir: &Path, set: &str) -> bool {
    !matches!(read_device(dir, set), Some(WatchHint::Ready(d)) if d.state == "Shutdown")
}

pub(super) fn wait_for_device(dir: &Path, set: &str, stop: impl Fn() -> bool) -> Option<Device> {
    let end = Instant::now() + Duration::from_secs(2);
    while !stop() {
        match read_device(dir, set) {
            Some(WatchHint::Ready(d)) => return Some(d),
            Some(WatchHint::Fallback) => return None,
            None => {}
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

pub(super) fn set_dirs(sets: &crate::DeviceSets) -> Vec<(PathBuf, String)> {
    sets.distinct_tokens()
        .filter_map(|t| {
            Some((
                crate::device::set_path(t).ok()?,
                if t.is_empty() {
                    "default".into()
                } else {
                    t.to_owned()
                },
            ))
        })
        .collect()
}

#[cfg(target_os = "macos")]
pub(super) use darwin::watch;

#[cfg(not(target_os = "macos"))]
pub(super) fn watch(
    _: Vec<(PathBuf, String)>,
    _: Duration,
    _: impl Fn() -> bool,
    _: impl Fn(PathBuf, String),
) {
}

#[cfg(target_os = "macos")]
mod darwin {
    use super::*;
    use std::{
        collections::HashSet,
        fs::{self, File, OpenOptions},
        io,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::fs::OpenOptionsExt,
        },
        ptr,
    };

    fn queue() -> Option<OwnedFd> {
        // SAFETY: kqueue has no arguments and returns a fresh descriptor on success.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return None;
        }
        // SAFETY: this is the sole owner of the descriptor just created.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn event(fd: usize) -> libc::kevent {
        libc::kevent {
            ident: fd,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME,
            data: 0,
            udata: ptr::null_mut(),
        }
    }

    fn attach(kq: &OwnedFd, path: &Path) -> Option<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_EVTONLY | libc::O_DIRECTORY)
            .open(path)
            .ok()?;
        let change = event(file.as_raw_fd() as usize);
        // SAFETY: both descriptors are live, one input change and no output slots.
        let result =
            unsafe { libc::kevent(kq.as_raw_fd(), &change, 1, ptr::null_mut(), 0, ptr::null()) };
        (result == 0).then_some(file)
    }

    fn wait(kq: &OwnedFd, timeout: Duration) -> io::Result<Option<libc::kevent>> {
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos().into(),
        };
        let mut ev = event(0);
        // SAFETY: one initialized output slot, no input changes and a valid relative timeout.
        match unsafe { libc::kevent(kq.as_raw_fd(), ptr::null(), 0, &mut ev, 1, &timeout) } {
            -1 => Err(io::Error::last_os_error()),
            0 => Ok(None),
            _ => Ok(Some(ev)),
        }
    }

    struct Set {
        path: PathBuf,
        name: String,
        file: Option<File>,
        known: HashSet<PathBuf>,
    }
    impl Set {
        fn scan(&mut self, baseline: bool, created: &impl Fn(PathBuf, String)) {
            let Ok(entries) = fs::read_dir(&self.path) else {
                return;
            };
            let now: HashSet<_> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect();
            if !baseline {
                for path in now.difference(&self.known) {
                    created(path.clone(), self.name.clone());
                }
            }
            self.known = now;
        }
    }

    pub(in crate::watch) fn watch(
        dirs: Vec<(PathBuf, String)>,
        retry: Duration,
        stop: impl Fn() -> bool,
        created: impl Fn(PathBuf, String),
    ) {
        let Some(kq) = queue() else { return };
        let mut sets: Vec<_> = dirs
            .into_iter()
            .map(|(path, name)| Set {
                path,
                name,
                file: None,
                known: HashSet::new(),
            })
            .collect();
        let mut baseline = true;
        let mut next = Instant::now();
        while !stop() {
            if Instant::now() >= next {
                for set in sets.iter_mut().filter(|s| s.file.is_none()) {
                    set.file = attach(&kq, &set.path);
                    if set.file.is_some() {
                        set.scan(baseline, &created);
                    }
                }
                baseline = false;
                next = Instant::now() + retry;
            }
            let timeout = next
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100));
            let ev = match wait(&kq, timeout) {
                Ok(Some(ev)) => ev,
                Ok(None) => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            };
            if let Some(set) = sets.iter_mut().find(|s| {
                s.file
                    .as_ref()
                    .is_some_and(|f| f.as_raw_fd() as usize == ev.ident)
            }) {
                if ev.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                    set.file = None;
                    set.known.clear();
                    next = Instant::now();
                } else {
                    set.scan(false, &created);
                }
            }
        }
    }
}
