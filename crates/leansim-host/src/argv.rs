//! Compare a verified process's arguments in place. Never expose the raw buffer.
use std::{io, path::Path};

#[cfg(any(test, target_os = "macos"))]
fn exact(bytes: &[u8], exe: &Path, args: &[String]) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;

    let (argc, rest) = bytes.split_at_checked(size_of::<i32>())?;
    let count = i32::from_ne_bytes(argc.try_into().ok()?);
    let argc = usize::try_from(count).ok()?;
    if argc != args.len() + 1 {
        return Some(false);
    }
    // KERN_PROCARGS2: executable path, NUL padding, then exactly argc C strings.
    let path_end = rest.iter().position(|&b| b == 0)?;
    if path_end == 0 {
        return None;
    }
    let first = rest[path_end..].iter().position(|&b| b != 0)?;
    let mut rest = &rest[path_end + first..];
    let program = exe.as_os_str().as_bytes();
    let arguments = args.iter().map(String::as_bytes);
    for expected in std::iter::once(program).chain(arguments) {
        let end = rest.iter().position(|&b| b == 0)?;
        if &rest[..end] != expected {
            return Some(false);
        }
        rest = &rest[end + 1..];
    }
    Some(true)
}

#[cfg(any(test, target_os = "macos"))]
fn guarded(
    start: (u64, u64),
    mut owned_start: impl FnMut() -> io::Result<(u64, u64)>,
    compare: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    Ok(owned_start()? == start && compare()? && owned_start()? == start)
}

#[cfg(target_os = "macos")]
pub fn matches(pid: i32, start: (u64, u64), exe: &Path, args: &[String]) -> io::Result<bool> {
    use crate::proc;

    // start_time requires both real and effective UID to match this user.
    guarded(
        start,
        || proc::start_time(pid),
        || {
            // SAFETY: sysconf takes only the argument size selector.
            let limit = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
            let mut bytes = vec![0; usize::try_from(limit).map_err(io::Error::other)?];
            let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
            let result = proc::sysctl(&mut mib, &mut bytes).and_then(|raw| {
                let invalid = || io::Error::other("invalid process arguments");
                exact(raw, exe, args).ok_or_else(invalid)
            });
            // The kernel may have copied environment data past argv. Never
            // inspect that tail. Clear the scratch space even on a short read.
            bytes.fill(0);
            let _ = std::hint::black_box(&bytes);
            result
        },
    )
}

#[cfg(target_os = "linux")]
pub fn matches(_: i32, _: (u64, u64), _: &Path, _: &[String]) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procargs_requires_complete_argv_and_stops_before_environment() {
        let exe = Path::new("/qemu");
        let args = ["-read-only".into(), "-no-snapshot-save".into()];
        let mut bytes = 3i32.to_ne_bytes().to_vec();
        bytes.extend_from_slice(b"/qemu\0\0\0/qemu\0-read-only\0-no-snapshot-save\0");
        for end in 0..bytes.len() {
            assert_ne!(exact(&bytes[..end], exe, &args), Some(true));
        }
        assert_eq!(exact(&bytes, exe, &args), Some(true));
        bytes.extend_from_slice(b"INVALID=\xff");
        assert_eq!(exact(&bytes, exe, &args), Some(true));
        assert_eq!(exact(&bytes, Path::new("/other"), &args), Some(false));
        for n in [-1i32, 0, 2, 4] {
            bytes[..4].copy_from_slice(&n.to_ne_bytes());
            assert_ne!(exact(&bytes, exe, &args), Some(true));
        }
    }

    #[test]
    fn another_user_or_reused_pid_cannot_prove_arguments() {
        let denied = guarded(
            (1, 0),
            || Err(io::ErrorKind::PermissionDenied.into()),
            || panic!("read another user's arguments"),
        );
        assert!(denied.is_err());
        let mut stamp = 0;
        let reused = guarded(
            (1, 0),
            || {
                stamp += 1;
                Ok((stamp, 0))
            },
            || Ok(true),
        );
        assert!(!reused.unwrap());
    }
}
