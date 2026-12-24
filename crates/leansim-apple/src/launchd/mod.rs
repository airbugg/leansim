//! Launchd commands pinned to one resolved simulator and device set.
mod batch;
mod boot;
mod control;
pub(crate) mod legacy;
mod live;
mod managed;
mod record;
mod runtime;
mod slim;
mod store;
#[cfg(test)]
mod tests;

pub use live::{Services, ServicesOutput, profile_error};
pub use slim::{Dropped, Status, Verify};

use crate::{Device, DeviceSets, Error, Result, Simctl};
pub(crate) use managed::{ManagedLabel, managed};
use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) type Labels = BTreeSet<String>;
type Report<'a> = &'a dyn Fn(&str);

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub boot: Duration,
    pub spawn: Duration,
}

pub(crate) trait Runner: Sync {
    fn cancel_flag(&self) -> Option<&std::sync::atomic::AtomicBool> {
        None
    }
    fn launchd_alive(&self, udid: &str) -> Result<Option<bool>>;
    fn confirm(&self, sets: &DeviceSets, d: &Device, limit: Duration) -> Result<Device>;
    fn run(&self, set: &str, args: &[&str], limit: Duration) -> Result<Vec<u8>>;
    fn read_job(&self, path: &Path) -> Option<Vec<u8>> {
        crate::fs_writes::read_plist_bytes(path).ok()
    }
}
impl Runner for Simctl {
    fn cancel_flag(&self) -> Option<&std::sync::atomic::AtomicBool> {
        self.cancel_flag()
    }
    fn launchd_alive(&self, udid: &str) -> Result<Option<bool>> {
        Ok(crate::measure::Roots::capture()?.alive_udid(udid))
    }
    fn confirm(&self, sets: &DeviceSets, d: &Device, limit: Duration) -> Result<Device> {
        sets.find_for_mutation(&self.bounded(limit), &d.udid, &d.set)
    }
    fn run(&self, set: &str, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        if args.first() == Some(&"list") {
            self.run(set, args, Some(limit))
        } else {
            self.run_combined(set, args, Some(limit))
        }
    }
}

#[derive(Clone)]
pub struct Session<'a> {
    pub(crate) device: Device,
    pub(crate) sets: DeviceSets,
    pub(crate) runtime_hint: std::sync::OnceLock<std::path::PathBuf>,
    pub(crate) watching: bool,
    pub(crate) pinned: Option<std::sync::Arc<crate::disk::dir::Dir>>,
    pub(crate) runner: &'a dyn Runner,
    pub(crate) timeouts: Timeouts,
    pub(crate) deadline: Instant,
    pub(crate) store_root: &'a Path,
}

pub(crate) fn check_id(id: &str) -> Result<()> {
    if !crate::device::valid_udid(id) {
        return Err(Error::NoSuchDevice(id.into()));
    }
    Ok(())
}
fn check_device(d: &Device) -> Result<()> {
    check_id(&d.udid)?;
    if !d.data_path.is_absolute() {
        return Err(Error::Other(format!(
            "cannot check simulator {} without its data path",
            d.udid
        )));
    }
    Ok(())
}
impl<'a> Session<'a> {
    pub fn find(
        simctl: &'a Simctl,
        sets: &DeviceSets,
        id: &str,
        timeouts: Timeouts,
    ) -> Result<Self> {
        let start = Instant::now();
        let device = sets.find(simctl, id)?;
        check_device(&device)?;
        Ok(Self::resolved(
            device,
            sets,
            simctl,
            timeouts,
            simctl.store_root(),
            start,
        ))
    }

    pub fn listed(
        simctl: &'a Simctl,
        sets: &DeviceSets,
        device: Device,
        timeouts: Timeouts,
    ) -> Result<Self> {
        check_id(&device.udid)?;
        Ok(Self::resolved(
            device,
            sets,
            simctl,
            timeouts,
            simctl.store_root(),
            Instant::now(),
        ))
    }

    pub(crate) fn resolved(
        device: Device,
        sets: &DeviceSets,
        runner: &'a dyn Runner,
        timeouts: Timeouts,
        store_root: &'a Path,
        start: Instant,
    ) -> Self {
        Self {
            device,
            sets: sets.clone(),
            runtime_hint: Default::default(),
            watching: false,
            pinned: None,
            runner,
            timeouts,
            store_root,
            deadline: start + timeouts.boot,
        }
    }
    pub fn find_for_mutation(
        simctl: &'a Simctl,
        sets: &DeviceSets,
        id: &str,
        timeouts: Timeouts,
    ) -> Result<Self> {
        let mut s = Self::find(simctl, sets, id, timeouts)?;
        s.pinned = Some(crate::disk::open_data(&s.device)?.into());
        s.device = s.confirm()?;
        Ok(s)
    }

    // Holding the directory open also detects deletion and recreation with
    // identical simctl fields, even when the path string did not change.
    fn check_cancelled(&self) -> std::io::Result<()> {
        crate::simctl::check_operation(self.runner.cancel_flag())
    }
    fn pause(&self, duration: Duration) -> std::io::Result<()> {
        crate::simctl::pause_operation(self.limit(duration), self.runner.cancel_flag())
    }
    fn check_pin(&self) -> Result<()> {
        self.check_cancelled()?;
        self.sets.validate()?;
        self.sets.check_outside(&self.device.udid)?;
        if self.watching && !crate::watch::plain(&self.device) {
            return Err(Error::NoSuchDevice(self.device.udid.clone()));
        }
        let missing = || Error::NoSuchDevice(self.device.udid.clone());
        let original = self.pinned.as_ref().ok_or_else(missing)?;
        let current = crate::disk::open_data(&self.device);
        self.check_cancelled()?;
        let current = current.map_err(|_| missing())?;
        if original.identity != current.identity {
            return Err(missing());
        }
        Ok(())
    }

    fn checked(&self, current: Device) -> Result<Device> {
        self.sets.check_path(&current)?;
        let d = &self.device;
        if (current.data_path != d.data_path
            && !crate::disk::open_data(&current).is_ok_and(|dir| {
                self.pinned
                    .as_ref()
                    .is_some_and(|pin| pin.identity == dir.identity)
            }))
            || current.runtime_id != d.runtime_id
            || current.udid != d.udid
            || current.set != d.set
        {
            return Err(Error::NoSuchDevice(d.udid.clone()));
        }
        self.check_pin()?;
        Ok(current)
    }

    pub(crate) fn confirm(&self) -> Result<Device> {
        self.check_cancelled()?;
        self.checked(self.runner.confirm(
            &self.sets,
            &self.device,
            self.limit(self.timeouts.boot),
        )?)
    }

    fn require_state(&self, state: &str) -> Result<()> {
        let current = self.confirm()?;
        if current.state != state {
            return Err(Error::Other(format!(
                "simulator {} is {}, expected {state}",
                current.udid, current.state
            )));
        }
        Ok(())
    }

    pub fn device(&self) -> &Device {
        &self.device
    }
    fn begin(&mut self, budget: Duration) {
        self.deadline = Instant::now() + budget
    }
    fn limit(&self, limit: Duration) -> Duration {
        limit.min(self.deadline.saturating_duration_since(Instant::now()))
    }
    fn run(&self, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        self.check_cancelled()?;
        let limit = self.limit(limit);
        if limit.is_zero() {
            return Err(Error::Other("context deadline exceeded".into()));
        }
        self.runner.run(self.device.set_token(), args, limit)
    }
}

pub(crate) fn command_error(prefix: &str, e: Error) -> Error {
    match e {
        Error::Simctl { status, output, .. } => {
            Error::Other(format!("{prefix}: {status}: {output}"))
        }
        Error::Timeout { .. } => Error::Other(format!("{prefix}: signal: killed: ")),
        _ => Error::Other(format!("{prefix}: {e}: ")),
    }
}
