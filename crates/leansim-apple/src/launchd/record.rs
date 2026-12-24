use super::{Labels, Report, Session, managed};
use crate::{Error, Result, disk::open_parent, fs_writes};
use leansim_core::Profile;
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    /// A copied folder brings its source's record along, which says nothing about the copy.
    udid: String,
    disabled: Labels,
}

impl Session<'_> {
    /// Only what leansim may switch off on this platform.
    pub(crate) fn slimmable_only(&self, mut labels: Labels) -> Labels {
        let allowed = Profile::default().desired_for(self.device.platform);
        labels.retain(|l| allowed.contains(l));
        labels
    }

    /// What leansim last switched off for good.
    pub(crate) fn recorded(&self) -> Result<Option<Labels>> {
        let bad = |e: String| {
            Error::Other(format!(
                "cannot read which services leansim switched off in {} ({e}); `leansim on` or `leansim off` writes that again",
                self.device.udid
            ))
        };
        let device = open_parent(&self.device)?;
        let Some(bytes) = fs_writes::read_slim_record(&device).map_err(|e| bad(e.to_string()))?
        else {
            return Ok(None);
        };
        let record: Record = serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))?;
        if record.version != VERSION {
            return Err(bad(format!("format {}", record.version)));
        }
        Ok(record
            .udid
            .eq_ignore_ascii_case(&self.device.udid)
            .then(|| self.slimmable_only(record.disabled)))
    }

    /// Call it as soon as iOS's list has changed: a failure after that must not leave an old
    /// record. The change has been made, so a failure here is only reported.
    pub(crate) fn remember(&self, disabled: &Labels, report: Report) {
        let write = || -> Result<()> {
            self.check_pin()?;
            let device = open_parent(&self.device)?;
            if disabled.is_empty() {
                return Ok(fs_writes::remove_slim_record(&device)?);
            }
            if !self.persistent() || self.recorded().is_ok_and(|r| r.as_ref() == Some(disabled)) {
                return Ok(());
            }
            let bytes = serde_json::to_vec(&Record {
                version: VERSION,
                udid: self.device.udid.clone(),
                disabled: disabled.clone(),
            })
            .map_err(std::io::Error::other)?;
            Ok(fs_writes::write_slim_record(&device, &bytes)?)
        };
        if let Err(e) = write() {
            report(&format!(
                "Could not note which services are off, so leansim won't notice if a macOS update loses them: {e}"
            ));
        }
    }

    /// What leansim switched off and iOS's list no longer mentions. A service that was switched
    /// on again on purpose is still in the list, as enabled.
    pub(crate) fn lost(&self) -> Result<Labels> {
        if !self.persistent() {
            return Ok(Labels::new());
        }
        let Some(mut labels) = self.recorded()? else {
            return Ok(Labels::new());
        };
        let listed = self.stored_labels()?;
        labels.retain(|l| !listed.contains(l));
        Ok(labels)
    }

    /// Switch off again, before the next boot, what a macOS update switched on.
    pub fn restore_lost(&self) -> Result<usize> {
        // What another tool switched on since then has to survive the next loss too.
        if let Some(mut off) = self.recorded()? {
            let on = self.stored_enabled()?;
            off.retain(|l| !on.contains(l));
            self.remember(&off, &|_| {});
        }
        let lost = self.lost()?;
        if lost.is_empty() {
            return Ok(0);
        }
        self.add_missing(&managed(&lost)?)
            .map_err(|e| Error::Other(format!("make {} slim again: {e}", self.device.udid)))
    }

    pub fn lost_services(&self) -> Result<usize> {
        Ok(self.lost()?.len())
    }
}
