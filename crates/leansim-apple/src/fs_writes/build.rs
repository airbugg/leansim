//! The settings files of `leansim build`.

use super::*;

/// Writes `leansim/build/<name>` below an existing cache folder. An identical file stays
/// untouched, because Xcode treats a new modification time as changed settings.
pub(crate) fn write_build_settings(dir: &Path, name: &str, contents: &[u8]) -> io::Result<PathBuf> {
    let path = dir.join(name);
    if read_cache(&path).is_ok_and(|old| old == contents) {
        return Ok(path);
    }
    private_dir(dir.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    write_cache(&path, contents)?;
    Ok(path)
}
