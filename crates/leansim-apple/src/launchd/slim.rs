use super::{Labels, Report, Session, managed};
use crate::{Error, Result};
use leansim_core::{Delta, Platform, Profile, catalog, delta};
use serde::Serialize;

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub managed_disabled: usize,
    pub managed_total: usize,
    pub booted: bool,
    pub persistent: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    pub verdict: &'static str,
    /// Services leansim switched off that are on again.
    #[serde(skip_serializing_if = "is_zero")]
    pub lost_services: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<Dropped>,
}
#[derive(Serialize, Debug)]
pub struct Dropped {
    pub id: &'static str,
    pub name: &'static str,
    pub downside: &'static str,
    pub labels: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct Verify {
    pub udid: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

const BOOT: &str = "Booting the simulator (a first boot can take up to a minute)...";
fn minimum(platform: Platform) -> u32 {
    match platform {
        Platform::WatchOs => 11,
        Platform::VisionOs => 2,
        _ => 18,
    }
}

impl Session<'_> {
    pub fn persistent(&self) -> bool {
        let mut parts = self.device.os_version.split('.');
        let mut number = || parts.next()?.parse::<u32>().ok();
        matches!((number(),number()),(Some(a),Some(b)) if (a,b)>=(minimum(self.device.platform),5))
    }
    pub fn read_disabled(&self) -> Result<Labels> {
        if !self.device.is_booted() {
            return Err(Error::Other(format!(
                "simulator must be booted to read its state (it is {})",
                self.device.state
            )));
        }
        self.disabled()
    }
    /// From launchd while booted, from the override store while shut down.
    fn current_disabled(&self) -> Result<Labels> {
        if self.device.state == "Shutdown" {
            return Ok(self.stored_disabled()?);
        }
        self.read_disabled()
    }
    pub(crate) fn drift(&self, desired: &Labels) -> Result<Delta> {
        Ok(delta(&self.current_disabled()?, desired))
    }
    pub fn counts(&self) -> Result<(usize, usize)> {
        Ok(self.managed_counts(&self.current_disabled()?))
    }
    fn managed_counts(&self, disabled: &Labels) -> (usize, usize) {
        let managed = Profile::default().desired_for(self.device.platform);
        (managed.intersection(disabled).count(), managed.len())
    }
    pub fn status(&self, show: bool) -> Result<Status> {
        let auto = self.auto_enabled();
        let disabled = self.read_disabled()?;
        let (managed_disabled, managed_total) = self.managed_counts(&disabled);
        let verdict = if managed_disabled == managed_total {
            "slim"
        } else if managed_disabled > 0 {
            "partially slim"
        } else {
            "stock"
        };
        let mut dropped = vec![];
        if show {
            for c in &catalog().categories {
                let mut labels: Vec<_> = c
                    .labels
                    .iter()
                    .filter(|l| disabled.contains(*l))
                    .cloned()
                    .collect();
                if !labels.is_empty() {
                    labels.sort();
                    dropped.push(Dropped {
                        id: &c.id,
                        name: &c.name,
                        downside: &c.downside,
                        labels,
                    });
                }
            }
        }
        Ok(Status {
            managed_disabled,
            managed_total,
            booted: true,
            persistent: self.persistent(),
            auto,
            verdict,
            lost_services: self.lost()?.difference(&disabled).count(),
            dropped,
        })
    }
    pub fn verify(&self, p: &Profile) -> Result<Verify> {
        let plan = delta(&self.read_disabled()?, &p.desired_for(self.device.platform));
        Ok(Verify {
            udid: self.device.udid.clone(),
            ok: plan.is_empty(),
            missing: plan.to_disable,
            extra: plan.to_enable,
        })
    }
    pub fn no_reboot(&mut self, p: &Profile, report: Report) -> Result<bool> {
        self.begin(self.timeouts.boot);
        self.require_plain()?;
        let desired = p.desired_for(self.device.platform);
        report(BOOT);
        if self.watching {
            self.require_state("Booted")?;
            self.bootstatus(false)?;
            self.require_state("Booted")?;
        } else {
            self.ready(self.device.is_booted(), &mut false)?;
        }
        let disabled = self.disabled()?;
        let plan = delta(&disabled, &desired);
        if !plan.to_enable.is_empty() {
            report(&format!(
                "Leaving {} services disabled beyond this profile; only `leansim off` re-enables them.",
                plan.to_enable.len()
            ));
        }
        report(&format!(
            "Stopping {} background services for this boot session...",
            desired.len()
        ));
        self.stop_services(&managed(&desired)?, &disabled, report)?;
        let mut off = desired;
        off.extend(self.slimmable_only(disabled));
        self.remember(&off, report);
        Ok(!plan.to_disable.is_empty())
    }

    /// None restores stock, including overrides left by older catalogs.
    pub fn configure(
        &mut self,
        p: Option<&Profile>,
        preserve: bool,
        report: Report,
    ) -> Result<bool> {
        self.begin(self.timeouts.boot);
        let desired = p
            .map(|p| p.desired_for(self.device.platform))
            .unwrap_or_default();
        // Reject an unsupported persistent request before legacy removal can
        // shut the device down or touch its files (simslim checks afterwards).
        self.check_persistable(&desired)?;
        let mut attempted = false;
        let result = self.remove_auto(report).and_then(|removed| {
            self.ensure(&desired, removed.as_deref(), report, &mut attempted)
                .map(|changed| changed || removed.is_some())
        });
        if result.is_ok() {
            self.remember(&desired, report);
        }
        if preserve
            && attempted
            && self.device.state == "Shutdown"
            && let Err(e) = crate::simctl::cleanup(|| self.shutdown())
        {
            let prefix = match result {
                Ok(_) => "restore original shutdown state".into(),
                Err(err) => format!(
                    "{err}; additionally could not restore original shutdown state: restore original shutdown state"
                ),
            };
            return Err(Error::Other(format!("{prefix}: {e}")));
        }
        result
    }
    pub(crate) fn check_persistable(&self, desired: &Labels) -> Result<()> {
        let d = &self.device;
        if desired.is_empty() || self.persistent() {
            return Ok(());
        }
        let platform = d.platform.as_str();
        Err(Error::Other(format!(
            "{platform} {} runtime cannot persist launchd disable overrides across reboot; leansim requires {platform} {}.5 or newer, or `leansim on --no-reboot` to slim the current boot session only",
            d.os_version,
            minimum(d.platform)
        )))
    }
    fn ensure(
        &self,
        desired: &Labels,
        removed: Option<&[super::legacy::RestoreLabel]>,
        report: Report,
        attempted: &mut bool,
    ) -> Result<bool> {
        let d = &self.device;
        let persistent = self.persistent();
        self.check_persistable(desired)?;
        if removed.is_none() && !d.is_booted() && !self.listed_shutdown(self.timeouts.boot)? {
            return Err(Error::Other(format!("{} is no longer shut down", d.udid)));
        }
        let mut booted = d.is_booted() && removed.is_none();
        if booted && persistent {
            self.ready(true, attempted)?;
            if delta(&self.disabled()?, desired).is_empty() {
                return Ok(false);
            }
            report("Shutting the simulator down to reconfigure it offline...");
            self.stop("shutdown before reconfigure: ")?;
            booted = false;
        }
        if persistent && (removed.is_some() || d.is_booted() || d.state == "Shutdown") {
            match self.configure_store(&managed(desired)?, report) {
                Err(Error::Io(e)) if e.kind() != std::io::ErrorKind::Interrupted => {
                    self.check_cancelled()?
                }
                Err(e) => return Err(e),
                Ok(changed) => {
                    self.remember(desired, report);
                    report(BOOT);
                    self.ready(false, attempted)?;
                    booted = true;
                    if delta(&self.disabled_after_boot(desired, removed)?, desired).is_empty() {
                        return Ok(changed || d.is_booted());
                    }
                }
            }
            report(
                "Could not apply the changes while the simulator was off; reconfiguring it while booted instead...",
            );
        }
        report(BOOT);
        self.ready(booted, attempted)?;
        let plan = delta(&self.disabled_after_boot(desired, removed)?, desired);
        if plan.is_empty() {
            return Ok(false);
        }
        for (verb, n) in [
            ("Disabling", plan.to_disable.len()),
            ("Re-enabling", plan.to_enable.len()),
        ] {
            if n > 0 {
                report(&format!("{verb} {n} background services..."))
            }
        }
        self.apply(
            &managed(&plan.to_disable)?,
            &managed(&plan.to_enable)?,
            false,
            report,
        )?;
        self.remember(desired, report);
        report("Rebooting the simulator to apply the changes...");
        self.stop("shutdown before reboot: ")?;
        self.ready(false, attempted)?;
        let after = delta(&self.disabled_after_boot(desired, removed)?, desired);
        if !after.is_empty() {
            return Err(Error::Other(format!(
                "the disable overrides did not survive the reboot ({} of {} changes lost)",
                after.to_disable.len() + after.to_enable.len(),
                plan.to_disable.len() + plan.to_enable.len()
            )));
        }
        Ok(true)
    }
}
