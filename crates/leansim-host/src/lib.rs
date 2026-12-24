pub mod argv;
pub mod cancel;
#[cfg(target_os = "macos")]
pub mod proc;
#[cfg(target_os = "linux")]
#[path = "unsupported.rs"]
pub mod proc;
pub mod resources;
#[cfg(target_os = "macos")]
pub mod runner;

pub fn account_home() -> Option<std::path::PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0; 16384];
    let mut record = std::mem::MaybeUninit::uninit();
    let mut result = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes into our record and buffer. Copy pw_dir while both are live.
    unsafe {
        let rc = libc::getpwuid_r(
            libc::geteuid(),
            record.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        );
        if rc != 0 || result.is_null() || (*result).pw_dir.is_null() {
            return None;
        }
        Some(OsStr::from_bytes(CStr::from_ptr((*result).pw_dir).to_bytes()).into())
    }
}
#[cfg(target_os = "macos")]
pub mod listeners;
pub mod queue;
