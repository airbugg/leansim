use crate::proc;
use std::{ffi::CStr, io, time::Duration};

pub fn awake() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid Darwin clock and writable timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) },
        0
    );
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

fn read<'a>(key: &CStr, buf: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let mut len = buf.len();
    // SAFETY: terminated key, writable buffer, no new value.
    if unsafe {
        libc::sysctlbyname(
            key.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(&buf[..len])
}

pub fn boot() -> io::Result<String> {
    let mut buf = [0; 64];
    let id = read(c"kern.bootsessionuuid", &mut buf)?;
    let id = std::str::from_utf8(id)
        .map_err(io::Error::other)?
        .trim_end_matches('\0');
    if id.len() != 36 {
        return Err(io::Error::other("invalid boot session"));
    }
    Ok(id.to_owned())
}

pub fn physical_mb() -> io::Result<u64> {
    let mut buf = [0; 8];
    let bytes = read(c"hw.memsize", &mut buf)?;
    Ok(u64::from_ne_bytes(bytes.try_into().map_err(io::Error::other)?) >> 20)
}

pub fn alive(pid: i32, start: (u64, u64)) -> bool {
    // Another user's process also counts as gone. If the kernel hides the start
    // time of one of ours, it may still be the owner.
    match proc::info(pid) {
        Ok(info) => info.start.is_none_or(|t| t == start),
        Err(e) => e.raw_os_error() != Some(libc::ESRCH),
    }
}

pub struct Boot {
    pub start: Option<(u64, u64)>,
    pub emulator_bytes: Option<u64>,
}

fn inspect(pid: i32, memory: fn(i32) -> io::Result<u64>) -> io::Result<Option<Boot>> {
    let info = proc::info(pid)?;
    let emulator_bytes = if info.launchd {
        None
    } else {
        let mut buf = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // The path of a program that was replaced on disk can't be read.
        let path = match proc::path(pid, &mut buf) {
            Err(e) if e.raw_os_error() != Some(libc::ESRCH) => return Ok(None),
            path => path?,
        };
        if !path
            .rsplit(|b| *b == b'/')
            .next()
            .unwrap_or_default()
            .starts_with(b"qemu-system-")
        {
            return Ok(None);
        }
        Some(memory(pid)?)
    };
    if let Some(start) = info.start
        && proc::start_time(pid)? != start
    {
        return Ok(None);
    }
    Ok(Some(Boot {
        start: info.start,
        emulator_bytes,
    }))
}

/// With the emulators' memory as macOS reports it, which counts the guest twice.
pub fn booted() -> io::Result<Vec<Boot>> {
    list(|pid| Ok(proc::usage(pid)?.bytes))
}

/// With the emulators' memory counted once. Slower: it walks their memory maps.
pub fn measured() -> io::Result<Vec<Boot>> {
    list(proc::memory)
}

fn list(memory: fn(i32) -> io::Result<u64>) -> io::Result<Vec<Boot>> {
    let mut boots = vec![];
    for pid in proc::pids()? {
        crate::cancel::check_cancelled()?;
        match inspect(pid, memory) {
            Ok(Some(b)) => boots.push(b),
            Ok(None) => (),
            Err(e)
                if e.raw_os_error() == Some(libc::ESRCH)
                    || matches!(proc::start_time(pid),Err(err) if err.raw_os_error()==Some(libc::ESRCH)) =>
                {}
            Err(e) => return Err(e),
        }
    }
    Ok(boots)
}

/// A command and all processes that it started, also those that outlive their parents.
/// Call `watch` often: a process that leaves the command's group is recognized only while
/// its parent runs.
pub struct Family {
    /// Leads the group.
    root: i32,
    /// Its start time.
    first: (u64, u64),
    /// Start times by PID.
    members: std::collections::HashMap<i32, (u64, u64)>,
}

impl Family {
    pub fn new(root: i32) -> io::Result<Self> {
        let first = proc::start_time(root)?;
        let members = [(root, first)].into();
        Ok(Self {
            root,
            first,
            members,
        })
    }

    pub fn watch(&mut self) -> io::Result<()> {
        let mut all: Vec<_> = proc::pids()?
            .into_iter()
            .filter_map(|pid| {
                let info = proc::info(pid).ok()?;
                Some((info.start?, pid, info.parent))
            })
            .collect();
        all.sort_unstable(); // parents first
        // A PID may belong to another process by now.
        self.members
            .retain(|&pid, &mut start| all.iter().any(|&(s, p, _)| (s, p) == (start, pid)));
        let first = self.first;
        for (start, pid, parent) in all {
            // SAFETY: no pointers.
            let in_group = || start >= first && unsafe { libc::getpgid(pid) } == self.root;
            if self.members.get(&parent).is_some_and(|p| *p <= start) || in_group() {
                self.members.insert(pid, start);
            }
        }
        Ok(())
    }

    /// PID and start time of the processes that still run, without the command itself.
    pub fn left(mut self) -> io::Result<Vec<(i32, (u64, u64))>> {
        self.watch()?;
        self.members.remove(&self.root);
        Ok(self.members.into_iter().collect())
    }
}

// The unreaped leader itself may be a zombie. Only query this child's group.
pub fn has_members(leader: i32) -> bool {
    let mut ids = [0i32; 2];
    // SAFETY: PROC_PGRP_ONLY writes at most two pid_t values.
    let n = unsafe {
        libc::proc_listpids(
            2,
            leader as u32,
            ids.as_mut_ptr().cast(),
            size_of_val(&ids) as i32,
        )
    };
    n < 0 || ids.iter().any(|&id| id > 0 && id != leader)
}

// Queue CLI clears TZ in the single-threaded supervisor before sampling.
pub fn alone_left(hours: &str, now: i64) -> io::Result<Option<u64>> {
    let minutes = |s: &str| -> io::Result<i32> {
        let (h, m) = s.split_once(':').ok_or(io::ErrorKind::InvalidInput)?;
        Ok(h.parse::<i32>().map_err(io::Error::other)? * 60
            + m.parse::<i32>().map_err(io::Error::other)?)
    };
    let (a, b) = hours.split_once('-').ok_or(io::ErrorKind::InvalidInput)?;
    let (a, b) = (minutes(a)?, minutes(b)?);
    let mut at = now;
    loop {
        let mut tm = std::mem::MaybeUninit::uninit();
        // SAFETY: localtime_r initializes tm on success.
        if unsafe { libc::localtime_r(&at, tm.as_mut_ptr()) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: checked above.
        let tm = unsafe { tm.assume_init() };
        let current = tm.tm_hour * 60 + tm.tm_min;
        if (current - a).rem_euclid(1440) >= (b - a).rem_euclid(1440) {
            return Ok((at > now).then_some((at - now) as u64));
        }
        at += i64::from(60 - tm.tm_sec);
    }
}

#[test]
fn queue_reads_this_mac() {
    booted().unwrap();
}

#[test]
fn queue_clocks_and_identity() {
    assert!(!alive(1, (0, 0)));
    let pid = std::process::id() as i32;
    assert!(alive(pid, proc::start_time(pid).unwrap()));
    assert!(!alive(pid, (0, 0)));
    assert!(awake() > Duration::ZERO);
    assert!(physical_mb().unwrap() > 0);
    assert_eq!(boot().unwrap(), boot().unwrap());
}

#[test]
fn queue_window_uses_elapsed_seconds() {
    // Keep TZ changes out of the parallel test harness.
    if std::env::var_os("QUEUE_WINDOW_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "queue::queue_window_uses_elapsed_seconds"])
            .env("QUEUE_WINDOW_CHILD", "1")
            .env("TZ", "America/New_York")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(
        alone_left("23:00-02:30", 1710043200).unwrap(),
        Some(3 * 3600)
    );
    assert_eq!(alone_left("23:00-01:30", 1730602800).unwrap(), Some(9000));
    assert_eq!(alone_left("01:30-02:30", 1730611800).unwrap(), Some(1800));
    assert_eq!(alone_left("01:30-02:30", 1730615400).unwrap(), Some(3600));
    // Midnight local time on the two 2024 clock-change dates.
    for (now, hours) in [(1710046800, 3), (1730606400, 5)] {
        assert_eq!(alone_left("23:00-04:00", now).unwrap(), Some(hours * 3600));
        assert_eq!(alone_left("00:00-04:00", now).unwrap(), Some(hours * 3600));
        assert_eq!(
            alone_left("23:00-04:00", now + hours as i64 * 3600).unwrap(),
            None
        );
    }
}
