//! `leansim build`: where the generated Xcode settings go. leansim-core decides what they say.

use crate::{Error, Result, fs_writes};
use leansim_core::build::{BuildSettings, included_file, is_generated, xcconfig_name};
use std::path::{Path, PathBuf};

pub use crate::simctl::selected_xcode_version;

pub fn settings_dir() -> Result<PathBuf> {
    Ok(crate::device::account_home()?.join("Library/Caches/leansim/build"))
}

/// Writes the settings into `dir` and returns the file for `XCODE_XCCONFIG_FILE`. `existing` is
/// that variable's current value.
pub fn write_settings(
    dir: &Path,
    settings: &BuildSettings,
    existing: Option<&Path>,
) -> Result<PathBuf> {
    let include = existing.map(callers_file).transpose()?.flatten();
    let text = settings
        .xcconfig(include.as_deref())
        .map_err(Error::Other)?;
    fs_writes::write_build_settings(dir, &xcconfig_name(&text), text.as_bytes()).map_err(|e| {
        Error::Other(format!(
            "cannot write build settings in {}: {e}",
            dir.display()
        ))
    })
}

/// The settings file that the caller wrote. After `eval "$(leansim build --print-env)"` the variable
/// names a file of ours. Its options belong to that run, so only the file it includes counts.
fn callers_file(existing: &Path) -> Result<Option<String>> {
    let mut path = existing.to_path_buf();
    loop {
        let unusable =
            |why: &str| Error::Other(format!("XCODE_XCCONFIG_FILE {}: {why}", path.display()));
        // Xcode may start in another folder than leansim and would then read another file.
        if !path.is_absolute() {
            return Err(unusable("use an absolute path"));
        }
        let name = path
            .to_str()
            .ok_or_else(|| unusable("the path is not valid UTF-8"))?;
        // A pipe would be empty by the time Xcode opens it.
        if !path
            .metadata()
            .map_err(|e| unusable(&e.to_string()))?
            .is_file()
        {
            return Err(unusable("not a regular file"));
        }
        let contents = std::fs::read(&path).map_err(|e| unusable(&e.to_string()))?;
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        match std::str::from_utf8(&contents) {
            Ok(text) if is_generated(file_name, text) => match included_file(text) {
                Some(inner) => path = PathBuf::from(inner),
                None => return Ok(None),
            },
            _ => return Ok(Some(name.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_writes::fixtures::Temp;
    use leansim_core::build::SwiftSharing;
    use std::{fs, os::unix::fs::MetadataExt};

    const SETTINGS: BuildSettings = BuildSettings {
        cache_dir: "/cache",
        cache_limit_gb: 20,
        swift_sharing: SwiftSharing::SameBuildFolder,
        test_build: false,
    };

    #[test]
    fn settings_file_is_private_and_stable() {
        let temp = Temp::new();
        let dir = temp.0.join("leansim/build");
        let file = write_settings(&dir, &SETTINGS, None).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            SETTINGS.xcconfig(None).unwrap()
        );
        let before = file.metadata().unwrap();
        assert_eq!(before.mode() & 0o777, 0o600);
        for dir in [&dir, dir.parent().unwrap()] {
            assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        }

        // A second run keeps the very same file. Other options get their own.
        assert_eq!(write_settings(&dir, &SETTINGS, None).unwrap(), file);
        assert_eq!(file.metadata().unwrap().ino(), before.ino());
        let other = BuildSettings {
            test_build: true,
            ..SETTINGS
        };
        assert_ne!(write_settings(&dir, &other, None).unwrap(), file);
        assert_eq!(file.metadata().unwrap().ino(), before.ino());

        fs::write(&file, "changed").unwrap();
        write_settings(&dir, &SETTINGS, None).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            SETTINGS.xcconfig(None).unwrap()
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "temporary files");
    }

    #[test]
    fn symlinks_are_never_followed() {
        let temp = Temp::new();
        let dir = temp.0.join("leansim/build");
        let file = write_settings(&dir, &SETTINGS, None).unwrap();
        let outside = temp.write("outside", "keep");
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&outside, &file).unwrap();
        write_settings(&dir, &SETTINGS, None).unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
        assert!(file.symlink_metadata().unwrap().is_file());

        for link in ["a/leansim", "b/leansim/build"] {
            temp.write("elsewhere/marker", "");
            temp.write(&format!("{link}.marker"), "");
            temp.symlink(link, &temp.0.join("elsewhere"));
            let dir = temp.0.join(&link[..1]).join("leansim/build");
            assert!(write_settings(&dir, &SETTINGS, None).is_err(), "{link}");
        }
        assert_eq!(fs::read_dir(temp.0.join("elsewhere")).unwrap().count(), 1);
    }

    #[test]
    fn existing_settings_file_is_included_once() {
        let temp = Temp::new();
        let dir = temp.0.join("leansim/build");
        let own = temp.write("it's my/own.xcconfig", "A = B\n");
        let file = write_settings(&dir, &SETTINGS, Some(&own)).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        let include = format!("#include \"{}\"\n", own.display());
        assert!(text.find(&include).unwrap() < text.find("COMPILATION_CACHE").unwrap());
        assert_eq!(fs::read_to_string(&own).unwrap(), "A = B\n");

        assert_eq!(write_settings(&dir, &SETTINGS, Some(&file)).unwrap(), file);
        for bad in [
            temp.0.join("missing"),
            temp.0.clone(),
            "own.xcconfig".into(),
        ] {
            let error = write_settings(&dir, &SETTINGS, Some(&bad)).unwrap_err();
            assert!(error.to_string().contains("XCODE_XCCONFIG_FILE"), "{error}");
        }
    }

    #[test]
    fn options_of_an_earlier_run_do_not_carry_over() {
        let temp = Temp::new();
        let dir = temp.0.join("leansim/build");
        let own = temp.write("own.xcconfig", "A = B\n");
        let test_build = BuildSettings {
            test_build: true,
            ..SETTINGS
        };
        for existing in [None, Some(own.as_path())] {
            let ordinary = write_settings(&dir, &SETTINGS, existing).unwrap();
            let exported = write_settings(&dir, &test_build, existing).unwrap();
            assert_ne!(exported, ordinary);
            let next = write_settings(&dir, &SETTINGS, Some(&exported)).unwrap();
            assert_eq!(next, ordinary);
        }

        // Older versions included their own files. The caller's file is below both layers.
        let inner = write_settings(&dir, &test_build, Some(&own)).unwrap();
        let text = SETTINGS.xcconfig(inner.to_str()).unwrap();
        let outer = dir.join(xcconfig_name(&text));
        fs::write(&outer, text).unwrap();
        assert_eq!(
            write_settings(&dir, &SETTINGS, Some(&outer)).unwrap(),
            write_settings(&dir, &SETTINGS, Some(&own)).unwrap()
        );
    }
}
