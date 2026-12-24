//! Management operations use launchd's normal boot, shutdown and profile
//! machinery, with a fresh simctl identity check at the mutation boundary.
use crate::launchd::{Runner, Session, Timeouts, check_id, command_error};
use crate::{Device, DeviceSets, Error, Result, Simctl};
use crate::{device::Listing, disk::dir::Dir};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod clone;
pub mod pool;
#[cfg(test)]
mod tests;

const SHUTDOWN: Duration = Duration::from_secs(30);

pub fn normalize_name(name: &str) -> Result<&str> {
    let name = name.trim();
    let reason = if name.is_empty() {
        "be empty"
    } else if name.chars().count() > 128 {
        "exceed 128 characters"
    } else if name.chars().any(char::is_control) {
        "contain control characters"
    } else {
        return Ok(name);
    };
    Err(Error::Other(format!("simulator name cannot {reason}")))
}

/// Go's %q, for simulator names and invalid simctl responses.
pub fn quote(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c)
            }
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0b' => out.push_str("\\v"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_ascii_control() => write!(out, "\\x{:02x}", c as u32).unwrap(),
            // A prefix keeps combining marks printable in Rust's debug escaping.
            c if !c.is_ascii() && format!(" {c}").escape_debug().nth(1) == Some('\\') => {
                if c as u32 > 0xffff {
                    write!(out, "\\U{:08x}", c as u32).unwrap()
                } else {
                    write!(out, "\\u{:04x}", c as u32).unwrap()
                }
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub struct Manager<'a> {
    simctl: &'a Simctl,
    sets: &'a DeviceSets,
    timeouts: Timeouts,
}

impl<'a> Manager<'a> {
    pub fn new(simctl: &'a Simctl, sets: &'a DeviceSets, timeouts: Timeouts) -> Self {
        Self {
            simctl,
            sets,
            timeouts,
        }
    }
    fn candidate(&self, id: &str) -> Result<Device> {
        check_id(id)?;
        self.sets.find(self.simctl, id)
    }
    fn find(&self, op: &Operation, id: &str) -> Result<Device> {
        Ok(op.confirm(&self.candidate(id)?)?.0)
    }
    fn operation(&self, budget: Duration) -> Operation<'a> {
        Operation {
            sets: self.sets.clone(),
            pins: Default::default(),
            runner: self.simctl,
            timeouts: self.timeouts,
            deadline: Instant::now() + budget,
            store_root: self.simctl.store_root(),
            audit: clone::audit,
            same_name: false,
        }
    }
    pub fn rename(&self, id: &str, name: &str) -> Result<()> {
        let op = self.operation(SHUTDOWN);
        let d = self.candidate(id)?;
        let name = normalize_name(name).or_else(|err| {
            // Device errors take precedence even when we won't reach mutate.
            op.confirm(&d)?;
            Err(err)
        })?;
        op.mutate(&d, &["rename", &d.udid, name]).map(drop)
    }
    pub fn erase(&self, id: &str) -> Result<()> {
        let op = self.operation(self.timeouts.boot);
        op.remove(&self.find(&op, id)?, "erase")
    }
    pub fn delete(&self, id: &str) -> Result<()> {
        let op = self.operation(self.timeouts.boot);
        op.remove(&self.find(&op, id)?, "delete")
    }
    pub fn clone_device(&self, id: &str, name: &str) -> Result<String> {
        let name = normalize_name(name)?;
        let op = self.operation(3 * self.timeouts.boot + 2 * SHUTDOWN);
        op.clone_device(&self.find(&op, id)?, name)
    }
    pub fn repair_clone(&self, source: &str, target: &str) -> Result<()> {
        if source.eq_ignore_ascii_case(target) {
            return Err(Error::Other(clone::DISTINCT.into()));
        }
        let op = self.operation(3 * self.timeouts.boot + 2 * SHUTDOWN);
        op.repair(&self.find(&op, source)?, &self.find(&op, target)?)
    }
}

#[derive(Clone)]
struct Operation<'a> {
    sets: DeviceSets,
    pins: Arc<Mutex<BTreeMap<String, Arc<Dir>>>>,
    runner: &'a dyn Runner,
    timeouts: Timeouts,
    deadline: Instant,
    store_root: &'a Path,
    audit: fn(&crate::fs_writes::clone::Paths, Instant) -> Result<()>,
    /// Also stop when the simulator was renamed since the operation looked it up.
    same_name: bool,
}

impl Operation<'_> {
    fn remaining(&self) -> Result<Duration> {
        crate::simctl::check_cancelled()?;
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| Error::Other("context deadline exceeded".into()))
    }
    fn list(&self, d: &Device) -> Result<Listing> {
        let data = self
            .runner
            .run(d.set_token(), &["list", "devices", "-j"], self.remaining()?)?;
        crate::device::listing(&data)
    }
    fn mutation_listing(&self, d: &Device, id: &str) -> Result<Listing> {
        self.pin_set(d)?;
        let list = self.sets.mutation_listing(id, &d.set, |token| {
            self.runner.run(
                token,
                &["list", "devices", "-j"],
                self.remaining()?.min(self.timeouts.spawn),
            )
        })?;
        self.pin_set(d)?;
        Ok(list)
    }
    // Rollback can precede the first usable clone data path. Keep its set pinned too.
    fn pin_set(&self, d: &Device) -> Result<()> {
        let current = crate::disk::open_root(d)?;
        let id = current.identity;
        let mut pins = self.pins.lock().unwrap();
        let original = pins
            .entry(format!("set:{}", d.set_token()))
            .or_insert_with(|| Arc::new(current));
        if original.identity != id {
            return Err(Error::Other("simulator set directory changed".into()));
        }
        Ok(())
    }
    // Cleanup keeps the original pins even when the operation deadline expires.
    fn pin(&self, d: &Device, rollback: bool) -> Result<Option<Arc<Dir>>> {
        let mut pins = self.pins.lock().unwrap();
        let key = d.udid.to_ascii_uppercase();
        let opened = crate::disk::open_data(d);
        if let Some(original) = pins.get(&key) {
            if original.identity != opened?.identity {
                return Err(Error::Other(format!(
                    "simulator {} data directory changed",
                    d.udid
                )));
            }
            return Ok(Some(original.clone()));
        }
        match opened {
            Ok(dir) => {
                let dir = Arc::new(dir);
                pins.insert(key, dir.clone());
                Ok(Some(dir))
            }
            // A failed clone may never have acquired a usable data directory.
            Err(_) if rollback => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn confirm(&self, d: &Device) -> Result<(Device, Listing)> {
        check_id(&d.udid)?;
        self.pin(d, false)?;
        let list = self.mutation_listing(d, &d.udid)?;
        let current = list.find(&d.set, &d.udid)?;
        if current.runtime_id != d.runtime_id {
            return Err(Error::NoSuchDevice(d.udid.clone()));
        }
        if self.same_name && current.name != d.name {
            return Err(Error::Other(format!(
                "left {} alone: its name is now {}",
                d.udid,
                quote(&current.name)
            )));
        }
        self.sets.check_path(&current)?;
        self.pin(&current, false)?;
        Ok((current, list))
    }
    fn session<'a>(&self, guard: &'a Checked<'a>) -> Result<Session<'a>> {
        Ok(Session {
            watching: false,
            runtime_hint: Default::default(),
            sets: self.sets.clone(),
            pinned: self.pin(guard.device, false)?,
            device: guard.device.clone(),
            runner: guard,
            timeouts: self.timeouts,
            deadline: self.deadline,
            store_root: guard.op.store_root,
        })
    }
    fn mutate(&self, d: &Device, args: &[&str]) -> Result<(Vec<u8>, Listing)> {
        let (current, before) = self.confirm(d)?;
        if args[1] != current.udid {
            return Err(Error::NoSuchDevice(args[1].into()));
        }
        if args[0] == "clone" && current.state != "Shutdown" {
            return Err(Error::Other(format!(
                "simulator {} is not shutdown",
                d.udid
            )));
        }
        let out = self.execute(d, args).map_err(|e| {
            if args[0] == "clone"
                && (matches!(e, Error::Timeout { .. }) || crate::simctl::check_cancelled().is_err())
            {
                self.uncertain(d, &before, Self::command_failure(d, args, e))
            } else {
                Self::command_failure(d, args, e)
            }
        })?;
        Ok((out, before))
    }
    fn execute(&self, d: &Device, args: &[&str]) -> Result<Vec<u8>> {
        self.pin_set(d)?;
        self.runner.run(d.set_token(), args, self.remaining()?)
    }
    fn command_failure(d: &Device, args: &[&str], e: Error) -> Error {
        let set = if d.set_token().is_empty() {
            String::new()
        } else {
            format!("--set {} ", d.set)
        };
        command_error(&format!("xcrun simctl {set}{}", args.join(" ")), e)
    }
    fn remove(&self, d: &Device, verb: &str) -> Result<()> {
        if d.is_booted() {
            self.stop(d, "", "")?;
        }
        self.mutate(d, &[verb, &d.udid]).map(drop)
    }
    fn stop(&self, d: &Device, stop: &str, wait: &str) -> Result<()> {
        let guard = Checked {
            op: self,
            device: d,
        };
        self.session(&guard)?.stop("").map_err(|e| {
            let msg = e.to_string();
            let context = if msg.starts_with("simctl shutdown:") {
                stop
            } else {
                wait
            };
            Error::Other(format!("{context}{msg}"))
        })
    }
}

struct Checked<'a> {
    op: &'a Operation<'a>,
    device: &'a Device,
}
impl Runner for Checked<'_> {
    fn launchd_alive(&self, id: &str) -> Result<Option<bool>> {
        self.op.runner.launchd_alive(id)
    }
    fn confirm(&self, _: &DeviceSets, d: &Device, _: Duration) -> Result<Device> {
        Ok(self.op.confirm(d)?.0)
    }
    fn run(&self, set: &str, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        if args.first() != Some(&"list") {
            let d = self.device;
            if set != d.set_token() || args.get(1) != Some(&d.udid.as_str()) {
                return Err(Error::NoSuchDevice(d.udid.clone()));
            }
            if args.first() == Some(&"spawn")
                && !matches!(
                    args,
                    ["spawn", _, "launchctl", "print-disabled" | "list", ..]
                )
            {
                self.op.confirm(d)?;
            }
        }
        self.op
            .runner
            .run(set, args, limit.min(self.op.remaining()?))
    }
}
