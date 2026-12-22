use super::{Report, Session, command_error};
use crate::{Error, Result};
use std::time::{Duration, Instant};
const SHUTDOWN: Duration = Duration::from_secs(30);

impl Session<'_> {
    pub fn boot(&mut self) -> Result<()> {
        self.begin(self.timeouts.boot);
        if self.device.is_booted() {
            return Ok(());
        }
        self.ready(false, &mut false)
    }
    pub(crate) fn ready(&self, booted: bool, attempted: &mut bool) -> Result<()> {
        let d = &self.device;
        if !booted {
            self.confirm()?;
            *attempted |= !self.limit(self.timeouts.boot).is_zero();
            match self.run(&["boot", &d.udid], self.timeouts.boot) {
                Ok(_) => {}
                Err(Error::Simctl { output, .. })
                    if output.contains("already booted")
                        || output.contains("current state: Booted") => {}
                Err(e) => return Err(command_error("simctl boot", e)),
            }
        }
        self.confirm()?;
        self.bootstatus(true)
    }
    pub(super) fn bootstatus(&self, allow_boot: bool) -> Result<()> {
        let d = &self.device;
        let args = ["bootstatus", &d.udid, "-b"];
        self.run(
            if allow_boot { &args } else { &args[..2] },
            self.timeouts.boot,
        )
        .map_err(|e| {
            let set = if d.set_token().is_empty() {
                String::new()
            } else {
                format!("--set {} ", d.set_token())
            };
            command_error(&format!("xcrun simctl {set}bootstatus {} -b", d.udid), e)
        })?;
        Ok(())
    }

    pub fn shutdown_if_booted(&mut self) -> Result<bool> {
        if !self.device.is_booted() {
            return Ok(false);
        }
        self.shutdown()?;
        Ok(true)
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.begin(SHUTDOWN);
        self.stop("")
    }

    pub(super) fn shutdown_for_auto(&self, report: Report) -> Result<()> {
        if self.listed_shutdown(self.timeouts.boot)? {
            return Ok(());
        }
        report("Shutting the simulator down to reconfigure it...");
        self.stop("shutdown before reconfigure: ")
    }

    pub(crate) fn stop(&self, context: &str) -> Result<()> {
        let d = &self.device;
        self.confirm()?;
        match self.run(&["shutdown", &d.udid], SHUTDOWN) {
            Ok(_) => {}
            Err(Error::Simctl { output, .. }) if output.contains("current state: Shutdown") => {}
            Err(e) => return Err(command_error(&format!("{context}simctl shutdown"), e)),
        }
        self.wait_shutdown()
    }
    pub(crate) fn wait_shutdown(&self) -> Result<()> {
        let d = &self.device;
        let deadline = Instant::now() + self.limit(SHUTDOWN);
        let path = d.data_path.with_file_name("device.plist");
        while Instant::now() < deadline {
            if self.listed_shutdown(deadline.saturating_duration_since(Instant::now()))? {
                return Ok(());
            }
            // A local transition can bring forward the next authoritative check.
            let hint = || crate::device::raw_state(&path, &d.udid);
            let previous = hint();
            for _ in 0..5 {
                crate::simctl::pause(self.limit(Duration::from_millis(100)))?;
                if Instant::now() >= deadline || (previous != Some(1) && hint() == Some(1)) {
                    break;
                }
            }
        }
        Err(Error::Other(format!(
            "timed out waiting for {} to shut down",
            d.udid
        )))
    }

    pub(super) fn listed_shutdown(&self, limit: Duration) -> Result<bool> {
        let d = &self.device;
        self.check_pin()?;
        let current = self.sets.find_pinned(&d.udid, &d.set, |_| {
            self.run(&["list", "devices", "-j"], limit)
        })?;
        Ok(self.checked(current)?.state == "Shutdown")
    }
}

impl crate::disk::Lifecycle for Session<'_> {
    fn shutdown_and_wait(&self, _: &crate::Device) -> Result<()> {
        self.stop("")
    }

    fn check_idle(&self) -> Result<()> {
        crate::simctl::check_cancelled()?;
        if self.limit(self.timeouts.boot).is_zero() {
            return Err(Error::Other("context deadline exceeded".into()));
        }
        let id = &self.device.udid;
        self.sets.validate()?;
        self.sets.check_outside(id)?;
        if !self.sets.unique_on_disk(self.device.set_token(), id) {
            self.require_state("Shutdown")?;
        }
        match self.runner.launchd_alive(id)? {
            Some(false) => Ok(()),
            Some(true) => Err(Error::Other(format!(
                "refusing disk cleanup: launchd_sim is still running for {id}"
            ))),
            None => Err(Error::Other(format!(
                "refusing disk cleanup: cannot verify launchd_sim has stopped for {id}"
            ))),
        }
    }

    fn boot_and_wait(&self, _: &crate::Device, check_pin: &dyn Fn() -> Result<()>) -> Result<()> {
        let mut restore = self.clone();
        restore.begin(self.timeouts.boot);
        if crate::simctl::check_interrupted().is_err() {
            match restore.confirm()?.state.as_str() {
                "Booted" => return Ok(()),
                "Shutting Down" => restore.wait_shutdown()?,
                _ => {}
            }
        }
        check_pin()?;
        if crate::simctl::check_interrupted().is_err() {
            let until = Instant::now() + restore.limit(Duration::from_secs(3));
            while Instant::now() < until
                && restore.runner.launchd_alive(&self.device.udid)? == Some(true)
            {
                crate::simctl::pause(Duration::from_millis(50))?;
            }
            check_pin()?;
        }
        restore.check_idle()?;
        restore.require_state("Shutdown")?;
        // The session keeps the original Booted state for the cleanup result.
        restore.ready(false, &mut false)
    }
}
