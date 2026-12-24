use std::{io, ptr};

pub fn exited(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ESRCH | libc::ENOENT))
}

pub type Pid = libc::pid_t;

const PROC_UID_ONLY: u32 = 4;
pub fn pids() -> io::Result<Vec<Pid>> {
    list_pids(|ids| {
        let bytes = i32::try_from(size_of_val(ids)).map_err(io::Error::other)?;
        // SAFETY: the pid_t slice covers exactly the supplied byte count.
        let n =
            unsafe { libc::proc_listpids(PROC_UID_ONLY, uid(), ids.as_mut_ptr().cast(), bytes) };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize / size_of::<Pid>())
    })
}

pub fn pid_listed(pid: Pid) -> io::Result<bool> {
    let pids = list_pids(|ids| {
        let bytes = i32::try_from(size_of_val(ids)).map_err(io::Error::other)?;
        let buf = ids.as_mut_ptr().cast();
        // SAFETY: the pid_t slice covers exactly the supplied byte count.
        let n = proc_call(|| unsafe { libc::proc_listallpids(buf, bytes) })?;
        // Unlike proc_listpids, proc_listallpids returns a count of PIDs.
        Ok(n as usize)
    })?;
    Ok(pids.contains(&pid))
}

fn list_pids(mut list: impl FnMut(&mut [Pid]) -> io::Result<usize>) -> io::Result<Vec<Pid>> {
    let mut ids = vec![0; 2048];
    loop {
        let n = list(&mut ids)?;
        if n < ids.len() {
            ids.truncate(n);
            return Ok(ids);
        }
        ids.resize(ids.len() * 2, 0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub parent: Pid,
    pub uid: libc::uid_t,
    pub start: Option<(u64, u64)>,
    pub launchd: bool,
    pub bridge: bool,
}

pub fn uid() -> libc::uid_t {
    // SAFETY: getuid takes no arguments.
    unsafe { libc::getuid() }
}

pub fn info(pid: Pid) -> io::Result<Info> {
    let b = match bsd(pid) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return short_info(pid),
        result => result?,
    };
    let (launchd, bridge) = roles(pid, &b.pbi_name)?;
    Ok(Info {
        parent: b.pbi_ppid as Pid,
        uid: b.pbi_uid,
        start: Some((b.pbi_start_tvsec, b.pbi_start_tvusec)),
        launchd,
        bridge,
    })
}

pub fn start_time(pid: Pid) -> io::Result<(u64, u64)> {
    let info = bsd(pid)?;
    Ok((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

fn bsd(pid: Pid) -> io::Result<libc::proc_bsdinfo> {
    let mut b = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the flavor and size match b; only a full result is read.
    let n =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, b.as_mut_ptr().cast(), len) };
    if n != len {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: proc_pidinfo returned the full struct.
    let b = unsafe { b.assume_init() };
    if b.pbi_status == libc::SZOMB || b.pbi_pid != pid as u32 {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    if b.pbi_uid != uid() || b.pbi_ruid != uid() {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    Ok(b)
}

// An unrelated process whose executable path can't be read (replaced on
// disk, or protected) must not fail the whole host snapshot, so fall back to
// the kernel's copy of the name it was started with.
fn roles(pid: Pid, name: &[libc::c_char]) -> io::Result<(bool, bool)> {
    let mut buf = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    match path(pid, &mut buf) {
        Ok(exe) => Ok(executable_roles(exe)),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Err(e),
        Err(_) => Ok(name_roles(name)),
    }
}

fn name_roles(name: &[libc::c_char]) -> (bool, bool) {
    let name: Vec<u8> = name
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    const BRIDGE: &[u8] = b"CoreSimulatorBridge";
    // The short record keeps only MAXCOMLEN - 1 bytes of the name.
    let truncated = name.len() >= libc::MAXCOMLEN - 1 && BRIDGE.starts_with(&name);
    (name == b"launchd_sim", name == BRIDGE || truncated)
}

fn executable_roles(exe: &[u8]) -> (bool, bool) {
    let name = exe.rsplit(|&b| b == b'/').next().unwrap_or_default();
    (name == b"launchd_sim", name == b"CoreSimulatorBridge")
}

// Protected host processes can deny full BSD info. Keep the edge so an
// inaccessible simulator descendant fails its own tree, not the whole fleet.
fn short_info(pid: Pid) -> io::Result<Info> {
    let mut b = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::uninit();
    let len = size_of::<libc::proc_bsdshortinfo>() as i32;
    // SAFETY: the flavor and size match b; only a full result is read.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            b.as_mut_ptr().cast(),
            len,
        )
    };
    if n != len {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: proc_pidinfo returned the full struct.
    let b = unsafe { b.assume_init() };
    if b.pbsi_status == libc::SZOMB
        || b.pbsi_pid != pid as u32
        || b.pbsi_uid != uid()
        || b.pbsi_ruid != uid()
    {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    let (launchd, bridge) = roles(pid, &b.pbsi_comm)?;
    Ok(Info {
        parent: b.pbsi_ppid as Pid,
        uid: b.pbsi_uid,
        start: None,
        launchd,
        bridge,
    })
}

pub fn path(pid: Pid, buf: &mut [u8]) -> io::Result<&[u8]> {
    let buf = &mut buf[..libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the writable slice has exactly the supplied capacity.
    let n =
        proc_call(|| unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as _) })?;
    Ok(&buf[..n as usize])
}

// sys/proc_info.h defines this flavor, but libc does not expose it.
const PROC_PIDLISTTHREADS: i32 = 6;

fn threads(pid: Pid) -> io::Result<Vec<u64>> {
    let mut ids = vec![0u64; 32];
    loop {
        let bytes = i32::try_from(size_of_val(ids.as_slice())).map_err(io::Error::other)?;
        // SAFETY: PROC_PIDLISTTHREADS writes uint64_t entries into this aligned slice.
        let n = unsafe {
            libc::proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, ids.as_mut_ptr().cast(), bytes)
        };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        if n < bytes {
            ids.truncate(n as usize / size_of::<u64>());
            return Ok(ids);
        }
        ids.resize(ids.len() * 2, 0);
    }
}

fn thread_usage(pid: Pid, tid: u64) -> io::Result<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_threadinfo>::uninit();
    let len = size_of::<libc::proc_threadinfo>() as i32;
    // SAFETY: the buffer and byte length match PROC_PIDTHREADINFO. Read only a full result.
    unsafe {
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTHREADINFO,
            tid,
            info.as_mut_ptr().cast(),
            len,
        ) != len
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.assume_init().pth_cpu_usage)
    }
}

pub fn cpu(pid: Pid) -> io::Result<f64> {
    cpu_percent(threads(pid)?.into_iter().map(|tid| thread_usage(pid, tid)))
}

fn cpu_percent(samples: impl Iterator<Item = io::Result<i32>>) -> io::Result<f64> {
    let mut sum = 0i64;
    for sample in samples {
        match sample {
            Ok(n) => sum += i64::from(n),
            Err(e) if exited(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    // TH_USAGE_SCALE is 1000. The integer sum is already in tenths of a percent.
    Ok(sum as f64 / 10.0)
}

#[derive(Clone, Copy, Debug)]
pub struct Usage {
    pub start: u64,
    pub bytes: u64,
    pub user_ticks: u64,
    pub system_ticks: u64,
}

impl Usage {
    /// Darwin reports rusage CPU time in Mach absolute time units.
    #[allow(deprecated)] // libc still provides the SDK timebase ABI on macOS.
    pub fn times(&self) -> io::Result<(f64, f64)> {
        let mut scale = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: scale is a writable timebase record.
        if unsafe { libc::mach_timebase_info(&mut scale) } != 0 || scale.denom == 0 {
            return Err(io::Error::other("Mach timebase unavailable"));
        }
        let seconds = f64::from(scale.numer) / f64::from(scale.denom) / 1e9;
        // SAFETY: no arguments. ri_proc_start_abstime uses the same Mach clock.
        let elapsed = unsafe { libc::mach_absolute_time() }
            .checked_sub(self.start)
            .ok_or_else(|| io::Error::other("invalid process start"))?;
        Ok((
            (self.user_ticks as f64 + self.system_ticks as f64) * seconds,
            elapsed as f64 * seconds,
        ))
    }
}

pub fn usage(pid: Pid) -> io::Result<Usage> {
    let mut r = std::mem::MaybeUninit::<libc::rusage_info_v4>::uninit();
    // SAFETY: RUSAGE_INFO_V4 writes a rusage_info_v4 to this aligned buffer on success.
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, r.as_mut_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call initialized the entire v4 result.
    let r = unsafe { r.assume_init() };
    if r.ri_proc_exit_abstime != 0 {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    Ok(Usage {
        start: r.ri_proc_start_abstime,
        bytes: r.ri_phys_footprint,
        user_ticks: r.ri_user_time,
        system_ticks: r.ri_system_time,
    })
}

/// `struct proc_regioninfo` of <sys/proc_info.h>.
#[repr(C)]
#[derive(Default)]
struct Region {
    head: [u32; 4],
    offset: u64,
    behavior: [u32; 3],
    resident: u32,
    now_private: u32,
    swapped: u32,
    counts: [u32; 8],
    address: u64,
    size: u64,
}

/// Memory in use, compressed pages included, from the process's own memory map. An emulator's guest
/// memory is also mapped by the hypervisor, and `ri_phys_footprint` counts it a second time there.
/// Never more than `ri_phys_footprint`.
pub fn memory(pid: Pid) -> io::Result<u64> {
    const PROC_PIDREGIONINFO: libc::c_int = 7;
    let len = size_of::<Region>() as libc::c_int;
    let total = usage(pid)?.bytes;
    let (mut pages, mut at) = (0, 0);
    loop {
        let mut r = Region::default();
        // SAFETY: the buffer and byte length match PROC_PIDREGIONINFO.
        let n =
            unsafe { libc::proc_pidinfo(pid, PROC_PIDREGIONINFO, at, (&raw mut r).cast(), len) };
        if n != len {
            // Past the last region. After any other error the sum is too small.
            if io::Error::last_os_error().raw_os_error() != Some(libc::EINVAL) {
                return Ok(total);
            }
            break;
        }
        pages += u64::from(r.resident) + u64::from(r.swapped);
        at = match r.address.checked_add(r.size) {
            Some(next) if next > at => next,
            _ => break,
        };
    }
    // SAFETY: no pointers.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    Ok(match pages * page {
        0 => total, // the regions can't be read
        bytes => bytes.min(total),
    })
}

pub(crate) fn sysctl<'a>(mib: &mut [i32], buf: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let mut len = buf.len();
    // SAFETY: both slice lengths match their pointers; null newp requests only a read.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as _,
            buf.as_mut_ptr().cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    buf.get(..len)
        .ok_or_else(|| io::Error::other("invalid sysctl result size"))
}

pub fn os_build() -> io::Result<String> {
    let mut buf = [0; 256];
    let build = sysctl(&mut [libc::CTL_KERN, libc::KERN_OSVERSION], &mut buf)?;
    Ok(String::from_utf8_lossy(build)
        .trim_end_matches('\0')
        .trim()
        .to_owned())
}

const PROC_PIDFDVNODEPATHINFO: i32 = 2;

#[repr(C)]
struct VnodeFd {
    // sys/proc_info.h: proc_fileinfo (flags, status, offset, type, guard).
    openflags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard: u32,
    vnode: libc::vnode_info_path,
}

pub fn set_errno(value: i32) {
    // SAFETY: __error returns this thread's writable errno slot.
    unsafe { *libc::__error() = value }
}

pub fn proc_call(call: impl FnOnce() -> i32) -> io::Result<i32> {
    set_errno(0);
    let n = call();
    if n > 0 {
        return Ok(n);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(0) {
        return Err(io::Error::other("libproc returned no data"));
    }
    Err(error)
}

pub fn records(pid: i32) -> io::Result<Vec<libc::proc_fdinfo>> {
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        128
    ];
    loop {
        let len = size_of_val(fds.as_slice()) as i32;
        // SAFETY: fds is a writable array of the requested SDK records.
        let n = proc_call(|| unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), len)
        })?;
        if n < len {
            fds.truncate(n as usize / size_of::<libc::proc_fdinfo>());
            return Ok(fds);
        }
        fds.resize(2 * fds.len(), fds[0]);
    }
}

pub fn vnode(pid: i32, fd: i32) -> io::Result<(libc::vnode_info_path, bool)> {
    let mut out = std::mem::MaybeUninit::<VnodeFd>::zeroed();
    let len = size_of::<VnodeFd>() as i32;
    // SAFETY: VnodeFd matches vnode_fdinfowithpath and has len bytes.
    let n = proc_call(|| unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDVNODEPATHINFO,
            out.as_mut_ptr().cast(),
            len,
        )
    })?;
    if n != len {
        return Err(io::Error::other("short libproc vnode record"));
    }
    // SAFETY: the entire integer-only record was initialized.
    let out = unsafe { out.assume_init() };
    Ok((out.vnode, out.openflags & 2 != 0)) // FWRITE
}

pub fn vnode_path(v: &libc::vnode_info_path) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = v
        .vip_path
        .as_flattened()
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as u8)
        .collect();
    std::ffi::OsString::from_vec(bytes).into()
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_follows_what_a_process_uses() {
        let pid = std::process::id() as super::Pid;
        assert_eq!(size_of::<super::Region>(), 96);
        let before = super::memory(pid).unwrap();
        let block = std::hint::black_box(vec![1u8; 256 << 20]);
        let after = super::memory(pid).unwrap();
        assert!(before > 0 && after <= super::usage(pid).unwrap().bytes);
        assert!(after >= before + (128 << 20), "{before} {after}");
        drop(block);
    }

    use super::*;

    #[test]
    fn list_does_not_truncate_a_busy_host() {
        let expected: Vec<_> = (1..=8192).collect();
        let got = list_pids(|buf| {
            let n = buf.len().min(expected.len());
            buf[..n].copy_from_slice(&expected[..n]);
            Ok(n)
        })
        .unwrap();
        assert_eq!(got, expected);
    }

    #[test]
    fn bridge_name_requires_the_full_process_name() {
        for (value, expected) in [
            ("CoreSimulatorBridge", true),
            ("CoreSimulatorBri", false),
            ("CoreSimulatorBridgeHelper", false),
        ] {
            assert_eq!(executable_roles(value.as_bytes()).1, expected);
        }
        assert_eq!(executable_roles(b"/x/launchd_sim"), (true, false));
        let name = |s: &str| {
            let mut out = [0 as libc::c_char; 32];
            for (o, b) in out.iter_mut().zip(s.bytes()) {
                *o = b as libc::c_char;
            }
            out
        };
        assert_eq!(name_roles(&name("launchd_sim")), (true, false));
        assert_eq!(name_roles(&name("launchd_sim_helper")), (false, false));
        assert_eq!(name_roles(&name("CoreSimulatorBridge")), (false, true));
        assert_eq!(name_roles(&name("CoreSimulatorBr")), (false, true));
        assert_eq!(name_roles(&name("CoreSim")), (false, false));
        assert_eq!(name_roles(&name("Slack Helper")), (false, false));
        assert_eq!(executable_roles(b"/x/launchd_sim_helper"), (false, false));
    }

    #[test]
    #[ignore = "exercise CPU counters on this host"]
    fn host_thread_usage() -> io::Result<()> {
        use std::time::Duration;
        let pid = std::process::id() as Pid;
        let parent = info(pid)?.parent;
        eprintln!("test runner CPU: {}", cpu(parent)?);
        let ids = threads(pid)?;
        eprintln!(
            "{} threads, {} distinct",
            ids.len(),
            ids.iter().collect::<std::collections::HashSet<_>>().len()
        );
        let mut values = Vec::new();
        for count in [0, 1, 2] {
            let run = std::sync::atomic::AtomicBool::new(true);
            let samples = std::thread::scope(|scope| {
                for _ in 0..count {
                    scope.spawn(|| {
                        while run.load(std::sync::atomic::Ordering::Relaxed) {
                            std::hint::spin_loop();
                        }
                    });
                }
                std::thread::sleep(Duration::from_millis(1500));
                let samples = (0..5)
                    .map(|_| {
                        std::thread::sleep(Duration::from_millis(200));
                        cpu(pid)
                    })
                    .collect::<io::Result<Vec<_>>>();
                run.store(false, std::sync::atomic::Ordering::Relaxed);
                samples
            })?;
            eprintln!("{count} busy workers: {samples:?}");
            values.push(samples.iter().sum::<f64>() / samples.len() as f64);
        }
        assert!(values[0] < 5. && values[1] > values[0] && values[2] > values[0]);
        Ok(())
    }

    #[test]
    fn cpu_skips_exited_threads_but_fails_on_denial() {
        let sum = |code| {
            cpu_percent([Ok(987), Err(io::Error::from_raw_os_error(code)), Ok(567)].into_iter())
        };
        assert_eq!(sum(libc::ESRCH).unwrap(), 155.4);
        assert_eq!(
            sum(libc::EACCES).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            sum(libc::EPERM).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn many_threads() {
        let pid = std::process::id() as Pid;
        let n = 40;

        let barrier = std::sync::Barrier::new(n + 1);
        std::thread::scope(|scope| {
            for _ in 0..n {
                scope.spawn(|| {
                    barrier.wait();
                    barrier.wait();
                });
            }
            barrier.wait();
            let ids = threads(pid);
            let value = cpu(pid);
            barrier.wait();
            assert!(ids.unwrap().len() > n);
            assert!(value.unwrap() >= 0.);
        });
    }

    #[test]
    fn self_accounting() {
        let pid = std::process::id() as Pid;
        assert!(pid_listed(pid).unwrap());
        let first = usage(pid).unwrap();
        assert!(first.bytes > 0);
        assert!(info(pid).unwrap().parent > 0);
        let last = usage(pid).unwrap();
        assert_eq!(first.start, last.start);
        assert_eq!(info(pid).unwrap().uid, uid());
    }
}
