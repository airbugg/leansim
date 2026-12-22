//! Only inspect file paths in the requesting user's cloned launchd_sim tree.
use super::Paths;
use crate::{Error, Result};
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) fn audit(paths: &Paths, deadline: Instant) -> Result<()> {
    audit_with(paths, deadline, |visit| snapshot(paths, deadline, visit))
}

fn audit_with(
    paths: &Paths,
    deadline: Instant,
    mut take: impl FnMut(&mut Visit<'_>) -> Result<bool>,
) -> Result<()> {
    for attempt in 1..=3 {
        crate::simctl::check_cancelled()?;
        let mut records = false;
        let mut checked = std::collections::HashSet::new();
        let mut visit = |pid, path: &Path| {
            if path.is_absolute() {
                records = true;
                if !checked.contains(path) {
                    check(paths, pid, path)?;
                    checked.insert(path.to_owned());
                }
            }
            Ok(())
        };
        let result = take(&mut visit);
        let error = match result {
            Ok(true) if records => return Ok(()),
            Ok(true) => Error::Other(
                "audit cloned simulator open files returned no process or path records".into(),
            ),
            Ok(false) => Error::Other(format!(
                "could not identify any running processes for cloned simulator {}",
                paths.target().file_name().unwrap().to_string_lossy()
            )),
            Err(Error::Io(e)) => {
                return Err(Error::Other(format!(
                    "audit cloned simulator open files: {e}"
                )));
            }
            Err(e) => return Err(e),
        };
        if attempt == 3 {
            return Err(error);
        }
        crate::simctl::pause(
            Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
        )?;
    }
    unreachable!()
}

fn check(paths: &Paths, pid: i32, path: &Path) -> Result<()> {
    if paths.references_source(path) {
        return Err(Error::Other(format!(
            "clone process {pid} still has a source simulator path open: {}",
            path.display()
        )));
    }
    Ok(())
}

type Visit<'a> = dyn FnMut(i32, &Path) -> Result<()> + 'a;

#[cfg(not(target_os = "macos"))]
fn snapshot(_: &Paths, _: Instant, _: &mut Visit<'_>) -> Result<bool> {
    Err(Error::Other(
        "audit cloned simulator open files: libproc unavailable".into(),
    ))
}

#[cfg(target_os = "macos")]
use darwin::snapshot;

#[cfg(target_os = "macos")]
mod darwin {
    use super::*;
    #[cfg(test)]
    use crate::measure::proc::set_errno;
    use crate::measure::proc::{proc_call, records, vnode, vnode_path as path};

    // These proc_info.h records contain only integers and arrays.
    macro_rules! info {
        ($pid:expr,$flavor:ident,$arg:expr,$ty:ident) => {{
            let mut out = std::mem::MaybeUninit::<libc::$ty>::zeroed();
            let len = size_of::<libc::$ty>() as i32;
            // SAFETY: the flavor is paired with its SDK record and exact buffer size.
            proc_call(|| unsafe {
                libc::proc_pidinfo($pid, libc::$flavor, $arg, out.as_mut_ptr().cast(), len)
            })
            .and_then(|n| {
                if n != len {
                    return Err(io::Error::other("short libproc record"));
                }
                // SAFETY: a full record was returned and all bit patterns are valid.
                Ok(unsafe { out.assume_init() })
            })
        }};
    }

    fn files(pid: i32, visit: &mut Visit<'_>) -> Result<()> {
        let dirs = info!(pid, PROC_PIDVNODEPATHINFO, 0, proc_vnodepathinfo)?;
        visit(pid, &path(&dirs.pvi_cdir))?;
        visit(pid, &path(&dirs.pvi_rdir))?;
        for fd in records(pid)? {
            crate::simctl::check_cancelled()?;
            if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
                continue;
            }
            match vnode(pid, fd.proc_fd) {
                Ok((v, _)) => visit(pid, &path(&v))?,
                Err(e) if matches!(e.raw_os_error(), Some(libc::EBADF | libc::ENOENT)) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        // File-backed mappings survive closing the descriptor.
        let mut addr = 0;
        loop {
            crate::simctl::check_cancelled()?;
            let region = match info!(pid, PROC_PIDREGIONPATHINFO, addr, proc_regionwithpathinfo) {
                Ok(r) => r,
                Err(e)
                    if addr != 0
                        && matches!(
                            e.raw_os_error(),
                            Some(libc::EINVAL | libc::ESRCH | libc::ENOENT)
                        ) =>
                {
                    break;
                }
                Err(e) => return Err(e.into()),
            };
            if region.prp_vip.vip_path[0][0] != 0 {
                visit(pid, &path(&region.prp_vip))?;
            }
            let info = region.prp_prinfo;
            let next = info.pri_address.saturating_add(info.pri_size);
            if next <= addr {
                break;
            }
            addr = next;
        }
        Ok(())
    }

    pub(super) fn snapshot(
        paths: &Paths,
        deadline: Instant,
        visit: &mut Visit<'_>,
    ) -> Result<bool> {
        let id = paths
            .target()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let Some(tree) = crate::measure::audit_tree(id)? else {
            return Ok(false);
        };
        let (root, identity) = tree[0];
        for (pid, original) in tree {
            crate::simctl::check_cancelled()?;
            if Instant::now() >= deadline {
                return Err(Error::Other(
                    "audit cloned simulator open files: context deadline exceeded".into(),
                ));
            }
            if !crate::measure::still_alive(pid, original)? {
                continue;
            }
            let result = files(pid, visit);
            match result {
                Err(Error::Io(_)) if !crate::measure::still_alive(pid, original)? => continue,
                other => other?,
            }
        }
        Ok(crate::measure::still_alive(root, identity)?)
    }

    #[test]
    fn stale_errno_does_not_turn_zero_into_an_exit() {
        set_errno(libc::ESRCH);
        let e = proc_call(|| 0).unwrap_err();
        assert_ne!(e.raw_os_error(), Some(libc::ESRCH));
        assert_eq!(
            proc_call(|| {
                set_errno(libc::EACCES);
                0
            })
            .unwrap_err()
            .raw_os_error(),
            Some(libc::EACCES)
        );
    }
    #[test]
    fn open_file_of_this_test_process_is_visible() {
        use crate::fs_writes::fixtures::{Temp, seed};
        let dir = Temp::new();
        let file = dir.0.join("audit.db");
        seed(&file, "open");
        let _held = std::fs::File::open(&file).unwrap();
        let mut seen = false;
        files(std::process::id() as i32, &mut |_, p| {
            seen |= p == file;
            Ok(())
        })
        .unwrap();
        assert!(seen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_writes::clone::fixture;

    #[test]
    fn retries_empty_snapshots_and_accepts_surviving_records() {
        let (_t, paths) = fixture();
        let mut attempts = 0;
        audit_with(&paths, Instant::now() + Duration::from_secs(2), |visit| {
            attempts += 1;
            if attempts == 3 {
                visit(100, paths.target())?;
                visit(
                    101,
                    Path::new("/Library/Developer/CoreSimulator/Volumes/iOS_Runtime"),
                )?;
            }
            Ok(attempts != 1)
        })
        .unwrap();
        assert_eq!(attempts, 3);
    }

    #[test]
    fn unreadable_live_process_cannot_be_skipped_on_retry() {
        let (_t, paths) = fixture();
        let mut first = true;
        let result = audit_with(&paths, Instant::now(), |visit| {
            visit(100, paths.target())?;
            if std::mem::take(&mut first) {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            Ok(true)
        });
        assert!(result.is_err());
    }

    #[test]
    fn no_records_never_passes() {
        let (_t, paths) = fixture();
        let mut attempts = 0;
        let result = audit_with(&paths, Instant::now(), |_| {
            attempts += 1;
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(attempts, 3);
    }

    #[test]
    fn source_reference_wins_even_with_process_churn() {
        let (_t, paths) = fixture();
        for file in paths.test_source_paths() {
            let mut attempts = 0;
            let e = audit_with(&paths, Instant::now(), |visit| {
                attempts += 1;
                visit(99, paths.target())?;
                visit(100, &file)?;
                Err(io::Error::from_raw_os_error(libc::ESRCH).into())
            })
            .unwrap_err();
            assert_eq!(
                e.to_string(),
                format!(
                    "clone process 100 still has a source simulator path open: {}",
                    file.display()
                )
            );
            assert_eq!(attempts, 1);
        }
    }
}
