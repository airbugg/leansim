//! Guest-only Android package slimming and recovery.
mod catalog;
mod journal;
mod plan;
mod request;
mod state;

pub use catalog::{CATEGORIES, Category};
pub use journal::{Journal, Phase};
pub(crate) use request::Request;

use crate::{Paths, adb, adb::Result, running};
use leansim_host::cancel;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io,
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

type Name = &'static str;
type Entries = BTreeMap<Name, u8>;
type Packages = BTreeMap<Name, Package>;

pub(crate) const LIMIT: Duration = Duration::from_secs(90);

#[derive(Default)]
pub struct SlimOptions {
    pub except: Vec<String>,
    pub aggressive: bool,
    pub keep: Vec<String>,
}

impl SlimOptions {
    pub(crate) fn validate(&self) -> io::Result<()> {
        plan::desired(self).map_err(io::Error::other)?;
        Ok(())
    }
}

pub enum SlimAction {
    On(SlimOptions),
    Off,
    Status,
}

pub(crate) enum PreparedMarker {
    Clear,
    Write(usize),
    Verify(usize),
}

#[derive(Debug, Serialize)]
pub struct Package {
    pub enabled: bool,
    #[serde(rename = "override")]
    pub user_override: u8,
}

#[derive(Debug, Default, Serialize)]
pub struct SlimReport {
    pub avd: String,
    pub serial: String,
    pub journal: Option<Journal>,
    pub changed: Vec<Name>,
    pub failed: Vec<Name>,
    pub still_enabled: Vec<Name>,
    pub re_enabled: Vec<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<Packages>,
}

pub fn slim(target: &str, action: &SlimAction) -> io::Result<SlimReport> {
    let addr = adb::configured().map_err(io::Error::other)?;
    let connect = |a, left| TcpStream::connect_timeout(&a, left);
    Paths::local()?.slim(target, action, addr, connect)
}

impl Paths {
    pub(crate) fn slim<S: adb::Stream>(
        &self,
        target: &str,
        action: &SlimAction,
        addr: SocketAddr,
        connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    ) -> io::Result<SlimReport> {
        let avds = self.discover()?;
        let (avd, inst) = running(&avds, target)?;
        let end = Instant::now() + LIMIT;
        self.slim_instance(avd, inst, action, addr, end, connect)
    }

    pub(crate) fn slim_instance<S: adb::Stream>(
        &self,
        avd: &crate::Avd,
        inst: &crate::Instance,
        action: &SlimAction,
        addr: SocketAddr,
        end: Instant,
        mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    ) -> io::Result<SlimReport> {
        let current = || self.current(avd, inst);
        let mut guest = Guest(|req: &Request| {
            adb::slim_request(addr, &inst.serial, &mut connect, current, end, req)
        });
        let mut report = SlimReport {
            avd: avd.name.clone(),
            serial: inst.serial.clone(),
            ..SlimReport::default()
        };
        let result = guest.run(action, &mut report);
        cancel::check_cancelled()?;
        result.map_err(io::Error::other)?;
        if !matches!(action, SlimAction::Status) {
            let saved = guest.persist();
            cancel::check_cancelled()?;
            saved.map_err(|e| {
                // The serial may belong to another emulator by now.
                io::Error::other(format!(
                    "leansim_slim journal may not be on disk yet: {e}. If `leansim android list` \
                     still shows {} on {} with pid {}, run the same command again",
                    avd.name, inst.serial, inst.pid
                ))
            })?;
        }
        Ok(report)
    }

    pub(crate) fn prepared_marker<S: adb::Stream>(
        &self,
        avd: &crate::Avd,
        inst: &crate::Instance,
        action: PreparedMarker,
        addr: SocketAddr,
        mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    ) -> io::Result<()> {
        let end = Instant::now() + adb::LIMIT;
        let current = || self.current(avd, inst);
        let mut guest = Guest(|req: &Request| {
            adb::slim_request(addr, &inst.serial, &mut connect, current, end, req)
        });
        guest.prepared(action).map_err(io::Error::other)
    }
}

struct Guest<F>(F);

fn disabled_user(installed: &Packages, name: &str) -> bool {
    installed.get(name).is_some_and(|p| p.user_override == 3)
}

impl Journal {
    // Return whether any entries were pruned, even if no commands were needed.
    fn mark_applied(&mut self, installed: &Packages) -> bool {
        self.state = Phase::Applied;
        let count = self.originals.len();
        self.originals.retain(|p, _| disabled_user(installed, p));
        self.originals.len() != count
    }
}

fn enabled(installed: &Packages, names: impl Iterator<Item = Name>) -> Vec<Name> {
    names
        .filter(|&name| installed.get(name).is_some_and(|p| p.enabled))
        .collect()
}

impl<F: FnMut(&Request) -> Result<Vec<u8>>> Guest<F> {
    fn request(&mut self, req: &Request) -> Result<String> {
        let out = (self.0)(req)?;
        let text = std::str::from_utf8(&out).map_err(|_| "invalid Android shell output")?;
        Ok(text.replace("\r\n", "\n"))
    }

    fn setting(&mut self) -> Result<String> {
        let req = request::get()?;
        let out = self.request(&req)?;
        let body = req.frames(&out)?[0];
        let value = body.strip_suffix('\n').ok_or("missing leansim_slim")?;
        Ok(value.to_owned())
    }

    fn prepared(&mut self, action: PreparedMarker) -> Result<()> {
        let expected = match action {
            PreparedMarker::Clear => {
                let req = request::delete_prepared()?;
                let out = self.request(&req)?;
                let reply = req.frames(&out)?[0];
                if !matches!(reply, "Deleted 0 rows\n" | "Deleted 1 rows\n") {
                    return Err("unexpected output deleting leansim_prepared");
                }
                "null".to_owned()
            }
            PreparedMarker::Write(count) => {
                let req = request::put_prepared(count)?;
                let out = self.request(&req)?;
                if req.frames(&out)? != [""] {
                    return Err("unexpected output updating leansim_prepared");
                }
                request::prepared_value(count)
            }
            PreparedMarker::Verify(count) => request::prepared_value(count),
        };
        let req = request::get_prepared()?;
        let out = self.request(&req)?;
        let actual = req.frames(&out)?[0].strip_suffix('\n');
        if actual != Some(expected.as_str()) {
            if expected == "null" {
                return Err("failed to clear leansim_prepared");
            }
            return Err("leansim_prepared mismatch, template not prepared");
        }
        Ok(())
    }

    fn save(&mut self, before: &str, journal: Option<&Journal>) -> Result<String> {
        let (req, expected, reply) = if let Some(j) = journal {
            let (req, value) = request::put(j)?;
            (req, value, "")
        } else {
            (request::delete()?, "null".into(), "Deleted 1 rows\n")
        };
        // Guest settings have no compare-and-swap. Narrow the race on every
        // write, including the final put or delete after verification.
        if self.setting()? != before {
            return Err("another leansim run changed leansim_slim");
        }
        let out = self.request(&req)?;
        if req.frames(&out)? != [reply] {
            return Err("unexpected output updating leansim_slim");
        }
        if self.setting()? != expected {
            return Err("leansim_slim journal read-back mismatch");
        }
        Ok(expected)
    }

    // Android writes settings to disk some time after a change. An emulator
    // stopped before that cold boots with the previous journal. Commands with
    // nothing to change need this too: the run before may have failed here.
    fn persist(&mut self) -> Result<()> {
        let req = request::persist()?;
        let out = self.request(&req)?;
        if req.frames(&out)? != ["", ""] {
            return Err("unexpected output from sync");
        }
        Ok(())
    }

    fn packages(&mut self, only: Option<&Entries>) -> Result<Packages> {
        let req = request::list()?;
        let out = self.request(&req)?;
        let lists = req.frames(&out)?;
        let listed = state::listing(lists[0], lists[1])?
            .into_iter()
            .filter(|(name, _)| only.is_none_or(|entries| entries.contains_key(name)));
        let mut packages = Packages::new();
        for batch in request::dumps(listed)? {
            let out = self.request(&batch.request)?;
            let dumps = batch.request.frames(&out)?;
            for ((name, enabled), dump) in batch.entries.into_iter().zip(dumps) {
                let user_override = state::user_override(dump, name)?;
                packages.insert(
                    name,
                    Package {
                        enabled,
                        user_override,
                    },
                );
            }
        }
        Ok(packages)
    }

    fn apply(&mut self, changes: &Entries, report: &mut SlimReport) -> Result<()> {
        for batch in request::changes(changes)? {
            // Invalid bytes cannot match an exact ASCII pm reply. Keep the
            // other commands' results even if one diagnostic isn't UTF-8.
            let bytes = (self.0)(&batch.request)?;
            let out = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            let Some(replies) = batch.request.replies(&out) else {
                let names = batch.entries.into_iter().map(|(name, _)| name);
                report.failed.extend(names);
                continue;
            };
            for ((name, expected), reply) in batch.entries.into_iter().zip(replies) {
                if reply != Some(expected.as_str()) {
                    report.failed.push(name);
                }
            }
        }
        // Even recovery with no new writes may have inherited a pending
        // restrictions write. Wait past its delay before queuing the barrier.
        let req = request::flush()?;
        let out = self.request(&req)?;
        if req.frames(&out)? != ["", "Success\n"] {
            return Err("package flush failed, run 'leansim android off'");
        }
        Ok(())
    }

    fn run(&mut self, action: &SlimAction, report: &mut SlimReport) -> Result<()> {
        let selected = match action {
            SlimAction::On(options) => plan::desired(options)?,
            SlimAction::Status => plan::desired(&SlimOptions::default())?,
            SlimAction::Off => Default::default(),
        };
        let raw = self.setting()?;
        let previous = journal::parse(&raw)?;
        let (mut journal, changes) = match action {
            SlimAction::Status => {
                let installed = self.packages(None)?;
                report.still_enabled = enabled(&installed, selected.into_iter());
                if let Some(j) = &previous {
                    report.re_enabled = enabled(&installed, j.originals.keys().copied());
                }
                report.journal = previous;
                report.installed = Some(installed);
                return Ok(());
            }
            SlimAction::On(_) => {
                if let Some(j) = &previous
                    && j.state != Phase::Applied
                {
                    return Err("interrupted slim, run 'leansim android off' first");
                }
                let originals = previous.map(|j| j.originals).unwrap_or_default();
                let installed = self.packages(None)?;
                let (mut journal, changes) = plan::on(&selected, &installed, originals);
                if changes.is_empty() {
                    let pruned = journal.mark_applied(&installed);
                    report.journal = (!journal.originals.is_empty()).then_some(journal);
                    if pruned {
                        self.save(&raw, report.journal.as_ref())?;
                    }
                    report.still_enabled = enabled(&installed, selected.into_iter());
                    return Ok(());
                }
                (journal, changes)
            }
            SlimAction::Off => {
                self.prepared(PreparedMarker::Clear)?;
                let Some(j) = previous else {
                    return Ok(());
                };
                let installed = self.packages(Some(&j.originals))?;
                plan::off(&installed, j)
            }
        };
        let written = self.save(&raw, Some(&journal))?;
        self.apply(&changes, report)?;

        let restoring = journal.state == Phase::Restoring;
        let after = self.packages(restoring.then_some(&journal.originals))?;
        for (&name, &want) in &changes {
            if after.get(name).is_some_and(|p| p.user_override == want) {
                report.changed.push(name);
            } else if !report.failed.contains(&name) {
                report.failed.push(name);
            }
        }
        if restoring {
            // Release packages already changed by the user, even when their
            // new override differs from the original leansim recorded.
            journal.originals = changes;
            for name in &report.changed {
                journal.originals.remove(name);
            }
        } else {
            journal.mark_applied(&after);
            report.still_enabled = enabled(&after, selected.into_iter());
        }
        report.journal = (!journal.originals.is_empty()).then_some(journal);
        self.save(&written, report.journal.as_ref())?;
        Ok(())
    }
}
