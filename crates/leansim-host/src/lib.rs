use std::path::{Path, PathBuf};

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

/// The home folder from the account record, whatever `HOME` says. macOS gives service accounts, such
/// as one that only runs checks, `/var/empty`, where nobody can write. Only those use `HOME`.
pub fn account_home() -> Option<PathBuf> {
    let home = recorded_home()?;
    Some(writable_home(
        home,
        std::env::var_os("HOME").map(PathBuf::from),
    ))
}

fn writable_home(recorded: PathBuf, env: Option<PathBuf>) -> PathBuf {
    match env {
        Some(env) if recorded == Path::new("/var/empty") && env.is_absolute() => env,
        _ => recorded,
    }
}

fn recorded_home() -> Option<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_account_without_a_home_uses_the_variable() {
        for (recorded, env, expected) in [
            ("/Users/me", Some("/tmp/other"), "/Users/me"),
            ("/var/empty", Some("/Users/_checker"), "/Users/_checker"),
            ("/var/empty", Some("relative"), "/var/empty"),
            ("/var/empty", Some(""), "/var/empty"),
            ("/var/empty", None, "/var/empty"),
        ] {
            assert_eq!(
                writable_home(recorded.into(), env.map(PathBuf::from)),
                Path::new(expected),
                "{recorded} {env:?}"
            );
        }
    }
}
