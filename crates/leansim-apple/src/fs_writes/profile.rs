//! Profile files written by `--save` and the profile wizard.

use super::*;

pub(crate) fn save_profile(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::path::absolute(path)?,
        Err(e) => return Err(e),
    };
    let (dir, name) = profile_destination(&target)?;
    let mode = match target.metadata() {
        Ok(m) if m.is_file() => m.mode() & 0o777,
        Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0o644,
        Err(e) => return Err(e),
    };
    replace(&dir, &name, bytes, mode, None)
}

pub(super) fn profile_destination(target: &Path) -> io::Result<(File, CString)> {
    let parent = target
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    for part in parent.iter() {
        if ["LaunchAgents", "LaunchDaemons"]
            .iter()
            .any(|s| part.eq_ignore_ascii_case(s))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let name = CString::new(
        target
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .as_bytes(),
    )?;
    let dir = Dir::open(&parent)?.file;
    Ok((dir, name))
}

pub fn create_profile(path: &Path, profile: &leansim_core::SlimProfile) -> io::Result<()> {
    let (dir, name) = profile_destination(&std::path::absolute(path)?)?;
    let data = profile.to_json();
    crate::simctl::check_cancelled()?;
    let mut file = open_with_mode(
        &dir,
        &name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o644,
    )?;
    file.write_all(data.as_bytes())?;
    file.sync_all()
}
