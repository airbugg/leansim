//! Read-only admission samples. All sizes are bytes.
use std::{io, path::Path};

#[derive(Clone, Copy, Debug)]
pub struct Volume {
    pub device: u64,
    pub available: u64,
}

#[cfg(any(test, target_os = "macos"))]
fn estimate(free: u64, speculative: u64, external: u64, page: u64) -> io::Result<u64> {
    free.checked_sub(speculative)
        .and_then(|n| n.checked_add(external))
        .and_then(|n| n.checked_mul(page))
        .filter(|_| page != 0)
        .ok_or_else(|| io::Error::other("invalid VM statistics"))
}

#[cfg(target_os = "macos")]
pub fn pressure() -> io::Result<u32> {
    sysctl(c"kern.memorystatus_vm_pressure_level")
}

/// Percent of memory that macOS counts as available.
#[cfg(target_os = "macos")]
pub fn available_percent() -> io::Result<u32> {
    sysctl(c"kern.memorystatus_level")
}

#[cfg(target_os = "macos")]
fn sysctl(name: &std::ffi::CStr) -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    let mut len = bytes.len();
    // SAFETY: terminated name and writable buffer of len bytes, no new value.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != bytes.len() {
        return Err(io::Error::other(format!("invalid size of {name:?}")));
    }
    Ok(u32::from_ne_bytes(bytes))
}

/// Processor time since boot: busy and idle, in ticks that wrap.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc exposes the Mach host port through mach_host_self.
pub fn processor() -> io::Result<(u32, u32)> {
    use std::sync::OnceLock;
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: no arguments. Retain one host send right for the process lifetime.
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
    let mut count = ticks.len() as u32;
    // SAFETY: count is the size of the record in integer_t units.
    let rc = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };
    if rc != libc::KERN_SUCCESS || count as usize != ticks.len() {
        return Err(io::Error::other("processor statistics unavailable"));
    }
    let idle = ticks[libc::CPU_STATE_IDLE as usize];
    let all = ticks.iter().fold(0u32, |sum, t| sum.wrapping_add(*t));
    Ok((all.wrapping_sub(idle), idle))
}

#[cfg(target_os = "macos")]
pub fn available() -> io::Result<u64> {
    let stats = vm_statistics()?;
    // SAFETY: sysconf takes only the page size selector.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    estimate(
        stats.free_count.into(),
        stats.speculative_count.into(),
        stats.external_page_count.into(),
        u64::try_from(page).map_err(io::Error::other)?,
    )
}

/// Pages swapped out since the start of the Mac.
#[cfg(target_os = "macos")]
pub fn swap_outs() -> io::Result<u64> {
    Ok(vm_statistics()?.swapouts)
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc exposes the Mach host port through mach_host_self.
fn vm_statistics() -> io::Result<libc::vm_statistics64> {
    use std::mem::{MaybeUninit, offset_of};
    use std::sync::OnceLock;

    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: no arguments. Retain one host send right for the process lifetime.
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    let mut stats = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: count measures the aligned record in integer_t units. Older
    // kernels can return shorter records, so check through the last field used.
    let rc = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast(),
            &mut count,
        )
    };
    let needed = offset_of!(libc::vm_statistics64, external_page_count) + size_of::<u32>();
    if rc != libc::KERN_SUCCESS || count as usize * size_of::<i32>() < needed {
        return Err(io::Error::other("host VM statistics unavailable"));
    }
    // SAFETY: all fields are integers, initialized by zeroing or the kernel.
    Ok(unsafe { stats.assume_init() })
}

#[cfg(target_os = "macos")]
pub fn volume(path: &Path) -> io::Result<Volume> {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

    let device = path.metadata()?.dev();
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::uninit();
    // SAFETY: name is terminated and statfs initializes the record on success.
    if unsafe { libc::statfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs succeeded.
    let stats = unsafe { stats.assume_init() };
    let available = stats
        .f_bavail
        .checked_mul(stats.f_bsize.into())
        .ok_or_else(|| io::Error::other("volume size overflow"))?;
    Ok(Volume { device, available })
}

#[cfg(target_os = "linux")]
pub fn pressure() -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn processor() -> io::Result<(u32, u32)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn available() -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn available_percent() -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn swap_outs() -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
pub fn volume(_: &Path) -> io::Result<Volume> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_reports_pressure_and_free_disk() {
        assert!(matches!(pressure().unwrap(), 1 | 2 | 4));
        assert!(volume(Path::new("/")).unwrap().available > 0);
        // macOS repeats its last answer when the whole Mac asks too often.
        let all = || processor().map(|t| t.0.wrapping_add(t.1)).unwrap();
        let before = all();
        let counted = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            (1..10_000_000).contains(&all().wrapping_sub(before))
        });
        assert!(counted);
    }

    #[test]
    fn memory_subtracts_speculative_and_checks_each_operation() {
        assert_eq!(estimate(12, 3, 7, 4096).unwrap(), 16 * 4096);
        assert!(estimate(1, 2, 3, 4096).is_err());
        assert!(estimate(u64::MAX, 0, 1, 1).is_err());
        assert!(estimate(u64::MAX, 0, 0, 2).is_err());
        assert!(estimate(1, 0, 0, 0).is_err());
    }
}
