use super::{Checked, Listing, Operation, check_id, quote};
use crate::{Device, Error, Result, fs_writes::clone::Paths};
use leansim_core::{Profile, catalog};
use std::{path::Path, time::Instant};

mod audit;
pub(super) use audit::audit;
pub(super) const DISTINCT: &str = "clone source and destination UDIDs must be distinct";

fn context(prefix: &str, e: Error) -> Error {
    Error::Other(format!("{prefix}: {e}"))
}

fn same_runtime(source: &Device, d: &Device) -> Result<()> {
    if source.platform != d.platform || source.os_version != d.os_version {
        return Err(Error::Other(format!(
            "source and clone runtimes differ ({} {} and {} {})",
            source.platform.as_str(),
            source.os_version,
            d.platform.as_str(),
            d.os_version
        )));
    }
    Ok(())
}

pub(super) fn profile(disabled: &crate::launchd::Labels) -> Profile {
    Profile {
        keep: catalog()
            .slimmable()
            .difference(disabled)
            .cloned()
            .collect(),
        ..Profile::default()
    }
}

// The only constructor takes the output and full preflight snapshot of the
// same successful clone command. Repair never owns a rollback target.
pub(super) struct Created(String);
impl Created {
    pub(super) fn id(&self) -> &str {
        &self.0
    }

    pub(super) fn run(op: &Operation<'_>, source: &Device, name: &str) -> Result<Self> {
        let (bytes, before) = op.mutate(source, &["clone", &source.udid, name])?;
        let text = String::from_utf8_lossy(&bytes);
        let id = text.trim();
        if check_id(id).is_err() {
            return Err(op.uncertain(
                source,
                &before,
                Error::Other(format!(
                    "simctl clone returned an invalid UDID {}",
                    quote(id)
                )),
            ));
        }
        if source.udid.eq_ignore_ascii_case(id) || before.contains(id) {
            return Err(Error::Other(format!(
                "simctl clone returned an existing UDID {}",
                quote(id)
            )));
        }
        Ok(Self(id.into()))
    }
}

/// Delete one clone. `check` sees the listing taken just before each change.
pub(super) fn delete_clone(
    op: &Operation<'_>,
    source: &Device,
    id: &str,
    check: &dyn Fn(&Listing) -> Result<()>,
) -> Result<()> {
    if source.udid.eq_ignore_ascii_case(id) {
        return Err(Error::Other(DISTINCT.into()));
    }
    let lookup = || {
        let list = op.lookup(source, id)?;
        check(&list)?;
        Ok::<_, Error>(list)
    };
    let list = lookup()?;
    // Only use the normal shutdown helper when its device.plist path is trusted.
    let mut stop = Ok(());
    if let Ok(d) = list.find(&source.set, id)
        && d.data_path.ends_with(Path::new(&d.udid).join("data"))
        && d.data_path.is_absolute()
    {
        stop = op.stop(&d, "", "");
    }
    let list = lookup()?;
    let (_, listed) = list.raw(id)?;
    let args = ["delete", &listed.udid];
    op.execute(source, &args).map(drop).map_err(|e| {
        let e = Operation::command_failure(source, &args, e);
        match stop {
            Ok(()) => e,
            Err(stop) => Error::Other(format!("stop clone: {stop}; delete clone: {e}")),
        }
    })
}

impl Operation<'_> {
    pub(super) fn lookup(&self, source: &Device, id: &str) -> Result<Listing> {
        let list = self.mutation_listing(source, id)?;
        let (_, d) = list.raw(id)?;
        self.pin(
            &Device {
                udid: d.udid.clone(),
                data_path: d.data_path.clone(),
                ..source.clone()
            },
            true,
        )?;
        Ok(list)
    }
    pub(super) fn uncertain(&self, source: &Device, before: &Listing, failure: Error) -> Error {
        let added = match self.cleanup(|op| op.list(source)) {
            Ok(after) => {
                let mut names: Vec<_> = after
                    .devices
                    .values()
                    .flatten()
                    .filter(|d| !before.contains(&d.udid))
                    .map(|d| format!("{} ({})", quote(&d.name), d.udid))
                    .collect();
                names.sort();
                if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                }
            }
            Err(e) => format!("could not list devices: {e}"),
        };
        Error::Other(format!(
            "{failure}; deleted nothing; new devices in set {}: {added}",
            source.set
        ))
    }
    fn cleanup<T>(&self, run: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        crate::simctl::cleanup(|| {
            run(&Self {
                deadline: Instant::now() + self.timeouts.boot,
                ..self.clone()
            })
        })
    }
    pub(super) fn plain(&self, d: &Device) -> Result<()> {
        check_id(&d.udid)?;
        if d.data_path.as_os_str().is_empty() {
            return Err(Error::Other(format!(
                "simctl reported no data path for {}",
                d.udid
            )));
        }
        let meta = d.data_path.symlink_metadata().map_err(|e| {
            let message = e.to_string();
            let reason = message
                .split(" (os error ")
                .next()
                .unwrap_or(&message)
                .to_lowercase();
            Error::Other(format!(
                "locate simulator data: lstat {}: {reason}",
                d.data_path.display()
            ))
        })?;
        if !meta.is_dir() {
            return Err(Error::Other(format!(
                "simulator data path is not a real directory: {}",
                d.data_path.display()
            )));
        }
        if !d.data_path.is_absolute() || !d.data_path.ends_with(Path::new(&d.udid).join("data")) {
            return Err(Error::Other(format!(
                "cannot check simulator {} without its data path",
                d.udid
            )));
        }
        crate::launchd::legacy::require_plain(d)
    }
    fn restore(&self, d: &Device, boot: bool) -> Result<()> {
        let (now, _) = self.confirm(d)?;
        let guard = Checked {
            op: self,
            device: &now,
        };
        let session = self.session(&guard)?;
        if now.state == "Shutting Down" {
            session.wait_shutdown()?;
        }
        if boot && !now.is_booted() {
            // It can only fail to be slim, which `status` reports; it has to come back up.
            let _ = session.restore_lost();
            session.ready(false, &mut false)?;
        } else if !boot && !matches!(now.state.as_str(), "Shutdown" | "Shutting Down") {
            session.stop("")?;
        }
        Ok(())
    }
    fn finish<T>(
        &self,
        source: &Device,
        result: Result<T>,
        success: impl FnOnce(&T) -> String,
    ) -> Result<T> {
        if let Err(e) = self.cleanup(|op| op.restore(source, source.is_booted())) {
            let prefix = match result {
                Err(err) => format!("{err}; additionally"),
                Ok(ref value) => format!("{}, but", success(value)),
            };
            return Err(Error::Other(format!(
                "{prefix} could not restore the source boot state: {e}"
            )));
        }
        result
    }
    fn capture(&self, d: &Device, subject: &str) -> Result<Profile> {
        let guard = Checked {
            op: self,
            device: d,
        };
        let session = self.session(&guard)?;
        if d.state == "Shutdown" {
            session.restore_lost()?;
        }
        session
            .ready(false, &mut false)
            .map_err(|e| context(&format!("boot {subject} to capture its service profile"), e))?;
        let label = if subject == "source" {
            "source"
        } else {
            "cloned"
        };
        let mut disabled = session
            .disabled()
            .map_err(|e| context(&format!("capture {label} service profile"), e))?;
        disabled.extend(session.lost()?);
        Ok(profile(&disabled))
    }
    /// Detach a shut-down clone from its source before it boots.
    pub(super) fn detach(&self, source: &Device, d: &Device) -> Result<Paths> {
        for device in [source, d] {
            let (current, _) = self.confirm(device)?;
            if current.state != "Shutdown" {
                return Err(Error::Other(format!(
                    "simulator {} is not shutdown",
                    device.udid
                )));
            }
            self.plain(device)?;
        }
        same_runtime(source, d)?;
        let paths = Paths::new(source, d)?;
        for device in [source, d] {
            self.pin(device, false)?;
        }
        paths.sanitize()?;
        Ok(paths)
    }
    /// Apply the profile and leave the simulator booted.
    pub(super) fn apply(&self, d: &Device, desired: &Profile, what: &str) -> Result<()> {
        let (current, _) = self.confirm(d)?;
        self.plain(&current)?;
        let guard = Checked {
            op: self,
            device: &current,
        };
        self.session(&guard)?
            .configure(Some(desired), false, &|_| {})
            .map_err(|e| context(what, e))
            .map(drop)
    }
    /// Boot a detached clone and prove that no process has a source file open.
    pub(super) fn start(
        &self,
        paths: &Paths,
        d: &Device,
        desired: &Profile,
        what: &str,
    ) -> Result<()> {
        self.apply(d, desired, what)?;
        self.confirm(d)?;
        (self.audit)(paths, self.deadline)?;
        crate::simctl::check_cancelled()?;
        Ok(())
    }
    fn prepare(&self, source: &Device, d: &Device, desired: Option<Profile>) -> Result<()> {
        let paths = self.detach(source, d)?;
        let new = desired.is_some();
        let desired = match desired {
            Some(p) => p,
            None => self.capture(d, "clone")?,
        };
        self.start(
            &paths,
            d,
            &desired,
            if new {
                "restore cloned service profile"
            } else {
                "restore repaired clone service profile"
            },
        )?;
        if new {
            self.stop(
                d,
                "shutdown prepared clone: ",
                "wait for prepared clone shutdown: ",
            )?;
            paths.verify()?;
        } else if !d.is_booted() {
            self.restore(d, false)
                .map_err(|e| context("restore clone shutdown state", e))?;
        }
        crate::simctl::check_cancelled()?;
        Ok(())
    }
    pub(super) fn clone_device(&self, source: &Device, name: &str) -> Result<String> {
        self.plain(source)?;
        if !matches!(source.state.as_str(), "Shutdown" | "Booted") {
            return Err(Error::Other(format!(
                "simulator must be booted or shutdown before cloning (it is {})",
                source.state
            )));
        }
        let result = (|| {
            let desired = self.capture(source, "source")?;
            self.stop(
                source,
                "shutdown source before cloning: ",
                "wait for source shutdown before cloning: ",
            )?;
            self.plain(source)?;
            let created = Created::run(self, source, name)?;
            let result = self
                .lookup(source, &created.0)
                .and_then(|list| list.find(&source.set, &created.0))
                .and_then(|d| self.prepare(source, &d, Some(desired)));
            if let Err(e) = result {
                let cleanup = match self
                    .cleanup(|op| delete_clone(op, source, &created.0, &|_| Ok(())))
                {
                    Ok(()) => "deleted the unsafe clone".into(),
                    Err(err) => format!(
                        "additionally could not delete the unsafe clone: {err}; clone {} still exists",
                        created.0
                    ),
                };
                return Err(Error::Other(format!(
                    "prepare cloned simulator {}: {e}; {cleanup}",
                    created.0
                )));
            }
            Ok(created.0)
        })();
        self.finish(source, result, |id| format!("cloned simulator {id}"))
    }
    pub(super) fn repair(&self, source: &Device, d: &Device) -> Result<()> {
        if source.udid.eq_ignore_ascii_case(&d.udid) {
            return Err(Error::Other(DISTINCT.into()));
        }
        self.plain(source)?;
        self.plain(d)?;
        if source.set != d.set {
            return Err(Error::Other(
                "source and clone must belong to the same simulator set".into(),
            ));
        }
        same_runtime(source, d)?;
        for device in [source, d] {
            if !matches!(device.state.as_str(), "Booted" | "Shutdown") {
                return Err(Error::Other(format!(
                    "simulator {} must be booted or shutdown before repair (it is {})",
                    device.udid, device.state
                )));
            }
        }
        let result = (|| {
            self.restore(d, false)
                .map_err(|e| context("shutdown clone before repair", e))?;
            self.restore(source, false)
                .map_err(|e| context("shutdown source before clone repair", e))?;
            self.prepare(source, d, None)
        })();
        let result = match result {
            Err(e) if let Err(stop) = self.cleanup(|op| op.restore(d, false)) => Err(Error::Other(
                format!("{e}; additionally could not leave the clone safely shutdown: {stop}"),
            )),
            other => other,
        };
        self.finish(source, result, |_| "clone repaired".into())
    }
}
