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
/// as one that only runs checks, `/var/empty`, where nobody can write. Only those use `HOME`, and only
/// for a real folder that belongs to them and that nobody else can write to.
pub fn account_home() -> Option<PathBuf> {
    let home = recorded_home()?;
    Some(writable_home(
        home,
        std::env::var_os("HOME").map(PathBuf::from),
    ))
}

fn writable_home(recorded: PathBuf, env: Option<PathBuf>) -> PathBuf {
    // Without a trailing slash, which would make the check below follow a link.
    match env.map(|env| env.components().collect::<PathBuf>()) {
        Some(env) if recorded == Path::new("/var/empty") && is_private_folder(&env) => env,
        _ => recorded,
    }
}

fn is_private_folder(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    path.is_absolute()
        && std::fs::symlink_metadata(path).is_ok_and(|folder| {
            folder.is_dir() && folder.uid() == user && folder.mode() & 0o022 == 0
        })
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
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_an_account_without_a_home_uses_a_private_home_variable() {
        let top = std::env::temp_dir().join(format!("leansim-test-home-{}", std::process::id()));
        let [own, shared, link, missing] =
            ["own", "shared", "link", "missing"].map(|n| top.join(n));
        for (folder, mode) in [(&own, 0o700), (&shared, 0o777)] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        symlink(&own, &link).unwrap();
        let home = |recorded: &str, env: &Path| writable_home(recorded.into(), Some(env.into()));
        assert_eq!(home("/var/empty", &own), own);
        assert_eq!(home("/Users/me", &own), Path::new("/Users/me"));
        let link_with_slash = link.join("");
        for refused in [
            &link_with_slash,
            &shared,
            &link,
            &missing,
            Path::new("/"),
            Path::new("."),
            Path::new(""),
        ] {
            assert_eq!(
                home("/var/empty", refused),
                Path::new("/var/empty"),
                "{refused:?}"
            );
        }
        assert_eq!(
            writable_home("/var/empty".into(), None),
            Path::new("/var/empty")
        );
        std::fs::remove_dir_all(&top).unwrap();
    }
}
