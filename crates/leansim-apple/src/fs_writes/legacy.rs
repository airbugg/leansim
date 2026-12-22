//! Removal of a legacy `simslim auto` installation.

use super::*;

// All paths below a resolved data directory are single names relative to pinned
// directory descriptors. Neither the manifest nor the job contents supply paths.
pub(crate) struct AutoFiles {
    library: Dir,
    state: Option<Dir>,
    jobs: Option<Dir>,
    names: Vec<CString>,
}

pub(super) fn job_label(name: &[u8]) -> Option<&[u8]> {
    name.strip_prefix(b"dev.simslim.auto.")?
        .strip_suffix(b".plist")
        .filter(|s| !s.is_empty())
}

impl AutoFiles {
    fn state_dirs(device: &crate::Device) -> crate::Result<Option<(Dir, Option<Dir>)>> {
        let data = crate::disk::open_data(device)?;
        let Some(library) = subdir(&data, "Library")? else {
            return Ok(None);
        };
        let state = subdir(&library, "simslim")?;
        Ok(Some((library, state)))
    }

    pub(crate) fn device_manifest(device: &crate::Device) -> crate::Result<Option<Vec<u8>>> {
        let Some((_, state)) = Self::state_dirs(device)? else {
            return Ok(None);
        };
        Ok(Self::read_manifest(state.as_ref())?)
    }

    pub(crate) fn open(device: &crate::Device) -> crate::Result<Option<Self>> {
        let Some((library, state)) = Self::state_dirs(device)? else {
            return Ok(None);
        };
        // Unit tests use inert filenames outside any launchd directory.
        let jobs = subdir(&library, "LaunchDaemons")?;
        #[cfg(test)]
        let jobs = jobs.or(subdir(&library, "job-fixtures")?);
        let names = if let Some(dir) = &jobs {
            matching(dir, |n| job_label(n).is_some())?
        } else {
            vec![]
        };
        Ok(Some(Self {
            names,
            library,
            state,
            jobs,
        }))
    }

    // Clone refuses even malformed job filenames that legacy undo must leave alone.
    pub(crate) fn has_legacy_artifacts(&self) -> io::Result<bool> {
        if let Some(jobs) = &self.jobs
            && !matching(jobs, |n| {
                n.starts_with(b"dev.simslim.auto.") && n.ends_with(b".plist")
            })?
            .is_empty()
        {
            return Ok(true);
        }
        let Some(dir) = &self.state else {
            return Ok(false);
        };
        Ok(!matching(dir, |n| n.eq_ignore_ascii_case(b"auto.json"))?.is_empty())
    }

    pub(crate) fn same_library(&self, other: &Self) -> io::Result<bool> {
        Ok(self.library.identity == other.library.identity)
    }

    pub(crate) fn manifest(&self) -> io::Result<Option<Vec<u8>>> {
        Self::read_manifest(self.state.as_ref())
    }

    fn read_manifest(state: Option<&Dir>) -> io::Result<Option<Vec<u8>>> {
        let Some(dir) = state else {
            return Ok(None);
        };
        optional(dir.regular_file("auto.json"))?
            .map(read_state)
            .transpose()
    }

    pub(crate) fn orphan_labels(&self) -> io::Result<Vec<String>> {
        self.names
            .iter()
            .map(|n| {
                std::str::from_utf8(job_label(n.to_bytes()).unwrap())
                    .map(String::from)
                    .map_err(io::Error::other)
            })
            .collect()
    }

    pub(crate) fn has_jobs(&self) -> bool {
        !self.names.is_empty()
    }

    pub(crate) fn remove_jobs(&self) -> io::Result<()> {
        if let Some(dir) = &self.jobs {
            for name in &self.names {
                unlink(dir, name, 0).map_err(|e| {
                    io::Error::new(e.kind(), format!("remove {}: {e}", name.to_string_lossy()))
                })?;
            }
            if !matching(dir, |n| job_label(n).is_some())?.is_empty() {
                return Err(io::Error::other(
                    "on-demand jobs remain, run the command again",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn remove_state(&self) -> io::Result<()> {
        let Some(dir) = &self.state else {
            return Ok(());
        };
        if let Some(started) = subdir(dir, "started")? {
            for name in matching(&started, |n| n.iter().all(u8::is_ascii_digit))? {
                unlink(&started, &name, 0)?;
            }
            unlink(dir, c"started", libc::AT_REMOVEDIR)?;
        }
        // Leave the recovery record in place until all earlier steps succeeded.
        for name in [
            c"ready",
            c"auto.log",
            c"auto.json.tmp",
            c"libauto.dylib.tmp",
            c"libauto.dylib",
            c"auto.json",
        ] {
            unlink(dir, name, 0)?;
        }
        unlink(&self.library, c"simslim", libc::AT_REMOVEDIR)
    }
}
