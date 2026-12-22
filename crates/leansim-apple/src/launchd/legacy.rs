//! Read and dismantle existing simslim installations. Nothing here installs jobs.
use super::{Labels, Report, Session};
use crate::{Error, Result, fs_writes::AutoFiles};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};

#[derive(PartialEq)]
pub(super) struct RestoreLabel(String);

impl RestoreLabel {
    fn new(label: String) -> Option<Self> {
        if label.is_empty()
            || label.starts_with('-')
            || label.contains('/')
            || label.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        Some(Self(label))
    }

    pub(super) fn name(&self) -> &str {
        &self.0
    }
}

const ENABLED: &str = "services on this simulator start on demand (`simslim auto`); run `leansim on` or `leansim off` first";
const LEFTOVERS: &str = "legacy replacement files are present on this simulator; run `leansim on` or `leansim off` first";

// Go accepts nulls and case-insensitive field names, and checks every occurrence
// of a known field even when a later key would overwrite it.
struct Manifest {
    // A readable manifest can still contain unsafe targets for undo.
    restore: Option<Vec<RestoreLabel>>,
}

impl<'de> Deserialize<'de> for Manifest {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Manifest;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an auto.json object")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Manifest, M::Error> {
                let mut restore = Some(Vec::new());
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("idleSeconds") {
                        map.next_value::<Option<i64>>()?;
                    } else if key.eq_ignore_ascii_case("jobs")
                        || key.eq_ignore_ascii_case("disabled")
                    {
                        let labels = map
                            .next_value::<Option<Vec<Option<String>>>>()?
                            .unwrap_or_default();
                        if labels.iter().any(Option::is_none) {
                            restore = None;
                        } else if key.eq_ignore_ascii_case("disabled") && restore.is_some() {
                            restore = labels
                                .into_iter()
                                .flatten()
                                .map(RestoreLabel::new)
                                .collect();
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Manifest { restore })
            }
        }
        de.deserialize_map(Fields)
    }
}

fn readable(data: &[u8]) -> bool {
    serde_json::from_slice::<Option<Manifest>>(data).is_ok()
}

pub(crate) fn require_plain(device: &crate::Device) -> Result<()> {
    if let Some(files) = AutoFiles::open(device)?
        && files.has_legacy_artifacts()?
    {
        let enabled = files
            .manifest()
            .ok()
            .flatten()
            .is_some_and(|b| readable(&b));
        return Err(Error::Other(
            if enabled { ENABLED } else { LEFTOVERS }.into(),
        ));
    }
    Ok(())
}

struct Installation {
    files: AutoFiles,
    disabled: Option<Vec<RestoreLabel>>,
}

impl Session<'_> {
    fn installation(&self) -> Result<Option<Installation>> {
        let Some(files) = AutoFiles::open(&self.device)? else {
            return Ok(None);
        };
        let disabled = files
            .manifest()
            .map_err(|e| {
                Error::Other(format!(
                    "cannot read auto.json ({e}). Keeping all on-demand files"
                ))
            })?
            .map(|data| {
                serde_json::from_slice::<Manifest>(&data)
                    .ok()
                    .and_then(|m| m.restore)
                    .ok_or_else(|| {
                        Error::Other("invalid auto.json. Keeping all on-demand files".into())
                    })
            })
            .transpose()?;
        if disabled.is_none() && !files.has_jobs() {
            return Ok(None);
        }
        Ok(Some(Installation { files, disabled }))
    }

    pub(super) fn auto_enabled(&self) -> bool {
        AutoFiles::device_manifest(&self.device)
            .ok()
            .flatten()
            .is_some_and(|b| readable(&b))
    }

    pub(super) fn require_plain(&self) -> Result<()> {
        require_plain(&self.device)
    }

    fn check_orphans(&self, installation: &Installation) -> Result<()> {
        if installation.disabled.is_some() {
            return Ok(());
        }
        let disabled = self.stored_disabled()?;
        let mut blocked: Vec<_> = installation
            .files
            .orphan_labels()?
            .into_iter()
            .filter(|l| !leansim_core::catalog().managed().contains(l) && disabled.contains(l))
            .collect();
        if !blocked.is_empty() {
            blocked.sort();
            return Err(Error::Other(format!(
                "auto.json is missing and these services are still disabled: {}. Re-enable them by hand or erase the simulator",
                blocked.join(", ")
            )));
        }
        Ok(())
    }

    pub(super) fn remove_auto(&self, report: Report) -> Result<Option<Vec<RestoreLabel>>> {
        let Some(before) = self.installation()? else {
            return Ok(None);
        };
        self.check_orphans(&before)?;
        self.shutdown_for_auto(report)?;
        report("Removing on-demand services...");
        // Reopen the directories after shutdown, including jobs created while stopping.
        let current = self
            .installation()?
            .filter(|current| current.disabled == before.disabled)
            .ok_or_else(|| {
                Error::Other(
                    "on-demand services changed during shutdown, run the command again".into(),
                )
            })?;
        if !before.files.same_library(&current.files)? {
            return Err(Error::Other(
                "simulator data directory changed during shutdown".into(),
            ));
        }
        self.check_orphans(&current)?;
        let Installation { files, disabled } = current;
        if disabled.is_none() {
            report(
                "Warning: auto.json is missing. Removing orphan jobs only. Other overrides were left alone.",
            );
        }
        let disabled = disabled.unwrap_or_default();
        self.require_state("Shutdown")?;
        files.remove_jobs()?;
        if !disabled.is_empty() {
            self.restore_auto(&disabled).map_err(|e| Error::Other(format!(
                "could not restore disabled.plist ({e}). Kept auto.json for recovery. Please run the command again"
            )))?;
        }
        self.require_state("Shutdown")?;
        files.remove_state()?;
        Ok(Some(disabled))
    }

    pub(super) fn disabled_after_boot(
        &self,
        desired: &Labels,
        removed: Option<&[RestoreLabel]>,
    ) -> Result<Labels> {
        let Some(originals) = removed else {
            return self.disabled();
        };
        let (disabled, loaded) = self.state()?;
        if let Some(job) = loaded.iter().find(|l| l.starts_with("dev.simslim.auto.")) {
            return Err(Error::Other(format!(
                "on-demand job {job} is still loaded after boot"
            )));
        }
        if let Some(label) = originals
            .iter()
            .find(|l| disabled.contains(l.name()) && !desired.contains(l.name()))
        {
            return Err(Error::Other(format!(
                "service {} is still disabled after removing on-demand services",
                label.name()
            )));
        }
        Ok(disabled)
    }
}
