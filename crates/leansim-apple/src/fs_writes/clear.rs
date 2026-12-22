//! Disk cleanup: emptying allowlisted directories.

use super::*;

// Only the disk planner can construct an allowlisted target.
pub(crate) fn clear_directory_contents(
    data: &Dir,
    target: &crate::disk::Target,
    removed: &mut u64,
) -> io::Result<()> {
    clear(data, &target.path, target.identity, removed)
}

pub(super) fn clear(
    data: &Dir,
    relative: &Path,
    identity: (u64, u64),
    removed: &mut u64,
) -> io::Result<()> {
    let target = match data.descendant(relative, true) {
        Ok(Some(dir)) => dir,
        Ok(None) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if target.identity != identity {
        return Err(io::Error::other("cleanup target changed after discovery"));
    }
    // A launch job folder nested in a cache stops the cleanup rather than being emptied.
    match clear_children(target, removed, launch_jobs) {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && data.descendant(relative, true)?.is_none() =>
        {
            Ok(())
        }
        result => result,
    }
}

pub(crate) fn launch_jobs(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case("LaunchAgents") || name.eq_ignore_ascii_case("LaunchDaemons")
}

pub(super) fn clear_children(
    root: Dir,
    removed: &mut u64,
    protected: fn(&OsStr) -> bool,
) -> io::Result<()> {
    let names = root.names()?;
    let mut stack = vec![(root, names.into_iter())];
    while let Some((dir, names)) = stack.last_mut() {
        let Some(name) = names.next() else {
            let (done, _) = stack.pop().unwrap();
            if let Some((parent, _)) = stack.last() {
                let name = done.path.file_name().unwrap();
                match parent.stat(name, true) {
                    Ok(stat) if crate::disk::dir::identity(&stat) == done.identity => {
                        remove_entry(parent, name, libc::AT_REMOVEDIR, removed)?
                    }
                    Ok(_) => return Err(io::Error::other("directory changed during cleanup")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            continue;
        };
        if protected(&name) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let stat = match dir.stat(&name, true) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        if !is_dir(&stat) {
            remove_entry(dir, &name, 0, removed)?;
            continue;
        }
        match dir.child(&name, &stat) {
            Ok(child) => {
                let entries = child.names()?;
                stack.push((child, entries.into_iter()));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            // rmdir succeeds only for an empty directory, even when it is unreadable.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                remove_entry(dir, &name, libc::AT_REMOVEDIR, removed)?
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn remove_entry(
    dir: &Dir,
    name: &OsStr,
    flags: i32,
    removed: &mut u64,
) -> io::Result<()> {
    if unlink_at(dir, &component(name)?, flags)? {
        *removed = removed.saturating_add(1);
    }
    Ok(())
}
