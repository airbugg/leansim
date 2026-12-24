//! The simctl path cache.

use super::*;

pub(crate) fn simctl_cache() -> Option<PathBuf> {
    let home = crate::device::account_home().ok()?;
    home.is_absolute()
        .then(|| home.join("Library/Caches/leansim/simctl.json"))
}

pub(crate) fn cache_simctl(contents: &[u8]) -> io::Result<()> {
    let path = simctl_cache().ok_or(io::ErrorKind::NotFound)?;
    write_cache(&path, contents)
}

pub(crate) fn read_cache(path: &Path) -> io::Result<Vec<u8>> {
    let dir = StoreDir::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?, false)?;
    let name = component(path.file_name().ok_or(io::ErrorKind::InvalidInput)?)?;
    let file = open_at(&dir.0, &name, libc::O_RDONLY | libc::O_NONBLOCK)?;
    let meta = file.metadata()?;
    if meta.len() > 16384 || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let bytes = read_state(file)?;
    if bytes.len() > 16384 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// Creates `dir` for the current user if needed. Its parent must exist.
pub(super) fn private_dir(dir: &Path) -> io::Result<StoreDir> {
    crate::simctl::check_cancelled()?;
    let parent = Dir::open(dir.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let leaf = component(dir.file_name().ok_or(io::ErrorKind::InvalidInput)?)?;
    // SAFETY: live parent and one NUL-terminated component.
    if unsafe { libc::mkdirat(parent.file.as_raw_fd(), leaf.as_ptr(), 0o700) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    StoreDir::open(dir, false)
}

pub(super) fn write_cache(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = private_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let name = CString::new(
        path.file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .as_bytes(),
    )?;
    replace_from(&dir.0, &name, contents, 0o600, None, None)
}
