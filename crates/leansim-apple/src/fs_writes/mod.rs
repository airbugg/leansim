//! The only module that writes, renames or removes files. Every path it accepts is listed in
//! SECURITY.md; add a function here, and a row there, before writing anywhere new.
// The one place clippy.toml's write ban does not apply.
#![allow(clippy::disallowed_methods)]

use crate::disk::dir::{Dir, component, is_dir};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::{
    fd::{AsRawFd, FromRawFd},
    unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod build;
mod cache;
mod clear;
pub(crate) mod clone;
#[cfg(test)]
pub(crate) mod disk_fixture;
#[cfg(test)]
pub(crate) mod fixtures;
mod legacy;
mod pool;
mod profile;
mod slim_record;
mod state;

pub(crate) use build::*;
pub(crate) use cache::*;
pub(crate) use clear::*;
pub(crate) use legacy::*;
pub(crate) use pool::*;
pub use profile::create_profile;
pub(crate) use profile::*;
pub(crate) use slim_record::*;
pub(crate) use state::*;

pub(crate) fn open_at(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    open_with_mode(dir, name, flags, 0o600)
}
fn open_with_mode(dir: &File, name: &CStr, flags: i32, mode: libc::c_int) -> io::Result<File> {
    // SAFETY: dir remains open, name is NUL-terminated, and mode is supplied for O_CREAT.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new, owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn replace(
    dir: &File,
    name: &CStr,
    bytes: &[u8],
    mode: u32,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<()> {
    let original = optional(open_at(dir, name, libc::O_RDONLY | libc::O_NONBLOCK))?;
    replace_from(dir, name, bytes, mode, original.as_ref(), cancel)
}

fn replace_from(
    dir: &File,
    name: &CStr,
    bytes: &[u8],
    mode: u32,
    original: Option<&File>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<()> {
    atomic_write(dir, name, |file| {
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        #[cfg(target_os = "macos")]
        if let Some(src) = original {
            // SAFETY: both files stay open. COPYFILE_XATTR transfers only attributes.
            if unsafe {
                libc::fcopyfile(
                    src.as_raw_fd(),
                    file.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_XATTR,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        file.sync_all()?;
        crate::simctl::check_operation(cancel)?;
        Ok(())
    })
}

fn atomic_write(
    dir: &File,
    name: &CStr,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = CString::new(format!(
        ".leansim-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
    .unwrap();
    crate::simctl::check_cancelled()?;
    let mut file = open_at(dir, &temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let fd = dir.as_raw_fd();
    let result = (|| {
        write(&mut file)?;
        // SAFETY: both names are valid C strings relative to the same live directory.
        if unsafe { libc::renameat(fd, temp.as_ptr(), fd, name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        // SAFETY: remove only the temporary name we created in this directory.
        unsafe {
            libc::unlinkat(fd, temp.as_ptr(), 0);
        }
    }
    result
}

fn optional<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn subdir(parent: &Dir, name: &str) -> io::Result<Option<Dir>> {
    let name = OsStr::new(name);
    let Some(stat) = optional(parent.stat(name, true))? else {
        return Ok(None);
    };
    parent.child(name, &stat).map(Some)
}

fn matching(dir: &Dir, accept: fn(&[u8]) -> bool) -> io::Result<Vec<CString>> {
    dir.names()?
        .into_iter()
        .filter(|n| accept(n.as_bytes()))
        .map(|n| component(&n))
        .collect()
}

fn unlink_at(dir: &Dir, name: &CStr, flags: i32) -> io::Result<bool> {
    crate::simctl::check_cancelled()?;
    // SAFETY: the pinned directory is live and name is a single NUL-terminated component.
    if unsafe { libc::unlinkat(dir.file.as_raw_fd(), name.as_ptr(), flags) } == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::NotFound {
        Ok(false)
    } else {
        Err(err)
    }
}

fn unlink(dir: &Dir, name: &CStr, flags: i32) -> io::Result<()> {
    match unlink_at(dir, name, flags) {
        Err(e) if flags == libc::AT_REMOVEDIR && e.kind() == io::ErrorKind::DirectoryNotEmpty => {
            Ok(())
        }
        result => result.map(|_| ()),
    }
}

fn relink(dir: &File, name: &CStr, target: &Path) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = CString::new(format!(
        ".leansim-link-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
    .unwrap();
    let target = CString::new(target.as_os_str().as_bytes())?;
    let fd = dir.as_raw_fd();
    crate::simctl::check_cancelled()?;
    // SAFETY: the descriptor stays open, both strings are NUL-terminated.
    if unsafe { libc::symlinkat(target.as_ptr(), fd, temp.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let result = crate::simctl::check_cancelled().and_then(|()| {
        // SAFETY: rename two single components in the same pinned directory.
        if unsafe { libc::renameat(fd, temp.as_ptr(), fd, name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    });
    if result.is_err() {
        // SAFETY: remove only our temporary link within the pinned directory.
        unsafe {
            libc::unlinkat(fd, temp.as_ptr(), 0);
        }
    }
    result
}
pub(crate) mod queue;
