use super::{Budget, Simctl, check_operation};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Selection {
    developer: PathBuf,
    modified: SystemTime,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Cache {
    pub(super) selection: Selection,
    pub(super) program: PathBuf,
}

impl Simctl {
    pub(super) fn selected_program(
        &self,
        budget: &Budget,
        selection: Option<Selection>,
        resolve_tool: impl FnOnce(&Budget, Option<&Selection>) -> Result<PathBuf>,
    ) -> Result<PathBuf> {
        let mut slot = loop {
            check_operation(budget.cancel)?;
            match self.program.try_lock() {
                Ok(slot) => break slot,
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(
                    super::captured(budget.remaining(), budget.args)?.min(Duration::from_millis(5)),
                ),
                Err(e) => return Err(Error::Other(e.to_string())),
            }
        };
        if let Some(cache) = slot.as_ref()
            && Some(&cache.selection) == selection.as_ref()
            && cache.selection.valid(&cache.program)
        {
            return Ok(cache.program.clone());
        }
        let resolve = self.budget(
            "-f simctl",
            self.discovery_limit()
                .min(super::captured(budget.remaining(), budget.args)?),
        );
        super::captured(resolve.remaining(), resolve.args)?;
        let path = resolve_tool(&resolve, selection.as_ref())?;
        *slot = selection.map(|selection| Cache {
            selection,
            program: path.clone(),
        });
        Ok(path)
    }
}

fn bundle(developer: &Path) -> Option<&Path> {
    developer
        .ancestors()
        .find(|p| p.extension().is_some_and(|s| s == "app"))
}

impl Selection {
    pub(super) fn accepts(selection: Option<&Self>, program: &Path) -> bool {
        match selection {
            Some(s) => s.valid(program),
            None => program
                .ancestors()
                .nth(3)
                .and_then(Self::new)
                .is_some_and(|s| s.valid(program)),
        }
    }

    pub(super) fn new(dir: &Path) -> Option<Self> {
        let mut developer = dir.canonicalize().ok()?;
        if developer.extension().is_some_and(|s| s == "app") {
            developer = developer.join("Contents/Developer").canonicalize().ok()?;
        }
        let modified = bundle(&developer)?.metadata().ok()?.modified().ok()?;
        Some(Self {
            developer,
            modified,
        })
    }

    pub(super) fn current() -> Option<Self> {
        let dir = match std::env::var_os("DEVELOPER_DIR").filter(|s| !s.is_empty()) {
            Some(dir) => dir.into(),
            None => PathBuf::from("/var/db/xcode_select_link"),
        };
        Self::new(&dir)
    }

    pub(super) fn version(&self) -> Option<String> {
        let path = bundle(&self.developer)?.join("Contents/version.plist");
        let bytes = crate::fs_writes::read_plist_bytes(&path).ok()?;
        plist::from_bytes::<plist::Dictionary>(&bytes)
            .ok()?
            .get("CFBundleShortVersionString")?
            .as_string()
            .map(String::from)
    }

    pub(super) fn valid(&self, program: &Path) -> bool {
        // A cache entry cannot select another executable, even one inside Xcode.
        if !program.is_absolute()
            || program != self.developer.join("usr/bin/simctl")
            || program.canonicalize().as_deref().ok() != Some(program)
        {
            return false;
        }
        let Ok(meta) = program.metadata() else {
            return false;
        };
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        meta.is_file()
            && (meta.uid() == 0 || meta.uid() == uid)
            && meta.mode() & 0o022 == 0
            && meta.mode() & 0o111 != 0
    }

    pub(super) fn cached(&self, path: &Path) -> Option<PathBuf> {
        let bytes = crate::fs_writes::read_cache(path).ok()?;
        let entry: Cache = serde_json::from_slice(&bytes).ok()?;
        (entry.selection == *self && self.valid(&entry.program)).then_some(entry.program)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_writes::fixtures::Temp;
    #[test]
    fn long_running_runner_tracks_selection() {
        let t = crate::fs_writes::fixtures::Temp::new();
        let tool = Simctl::default();
        let budget = Budget::new("list", None);
        for name in ["A", "B"] {
            let path = format!("{name}.app/Contents/Developer/usr/bin/simctl");
            let exe = t.write(&path, "");
            t.mode(&path, 0o755);
            let selection = Selection::new(&t.0.join(format!("{name}.app")));
            assert_eq!(
                tool.selected_program(&budget, selection.clone(), |_, _| Ok(exe.clone()))
                    .unwrap(),
                exe
            );
            assert_eq!(
                tool.selected_program(&budget, selection.clone(), |_, _| panic!())
                    .unwrap(),
                exe
            );
        }
        assert!(
            tool.selected_program(&budget, None, |_, _| Err(Error::Other("no simctl".into())))
                .is_err()
        );
    }

    #[test]
    fn version_comes_from_the_selected_bundle() {
        let temp = Temp::new();
        temp.write("A.app/Contents/Developer/marker", "");
        let selection = Selection::new(&temp.0.join("A.app/Contents/Developer")).unwrap();
        assert_eq!(selection.version(), None);
        temp.write(
            "A.app/Contents/version.plist",
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleShortVersionString</key><string>27.2</string></dict></plist>"#,
        );
        assert_eq!(selection.version().as_deref(), Some("27.2"));
    }

    #[test]
    fn cache_requires_matching_developer_and_bundle_time() {
        let temp = Temp::new();
        let path = "A.app/Contents/Developer/usr/bin/simctl";
        let tool = temp.write(path, "");
        temp.mode(path, 0o755);
        let app = temp.0.join("A.app");
        let selection = Selection::new(&app).unwrap();
        let cache = temp.write(
            "cache",
            serde_json::to_vec(&Cache {
                selection,
                program: tool.clone(),
            })
            .unwrap(),
        );
        temp.mode("cache", 0o600);
        let mut current = Selection::new(&app.join("Contents/Developer")).unwrap();
        assert_eq!(current.cached(&cache), Some(tool));
        temp.mode("cache", 0o622);
        assert_eq!(current.cached(&cache), None);
        temp.mode("cache", 0o600);
        temp.symlink("alias", &temp.0);
        assert_eq!(current.cached(&temp.0.join("alias/cache")), None);
        temp.mode(".", 0o777);
        assert_eq!(current.cached(&cache), None);
        temp.mode(".", 0o700);
        current.modified += Duration::from_secs(1);
        assert_eq!(current.cached(&cache), None);
        temp.write("B.app/Contents/Developer/marker", "");
        assert_eq!(
            Selection::new(&temp.0.join("B.app"))
                .unwrap()
                .cached(&cache),
            None
        );
        temp.write("cache", "{");
        assert_eq!(current.cached(&cache), None);
    }

    #[test]
    fn cache_rejects_unsafe_executables() {
        let temp = Temp::new();
        let path = "A.app/Contents/Developer/usr/bin/simctl";
        let other = temp.write("outside", "");
        temp.mode("outside", 0o755);
        let tool = temp.write(path, "");
        let current = Selection::new(&temp.0.join("A.app")).unwrap();
        for mode in [0o644, 0o775, 0o757] {
            temp.mode(path, mode);
            assert!(!current.valid(&tool));
        }
        for p in [Path::new(path), &other, &current.developer.join("missing")] {
            assert!(!current.valid(p));
        }
        temp.write("B.app/Contents/Developer/usr/bin/marker", "");
        let link = "B.app/Contents/Developer/usr/bin/simctl";
        temp.symlink(link, &other);
        assert!(
            !Selection::new(&temp.0.join("B.app"))
                .unwrap()
                .valid(&temp.0.join(link))
        );
    }
}
