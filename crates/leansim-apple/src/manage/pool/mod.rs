//! Several slim clones of one golden simulator, for running tests in parallel.
//! Built on the clone, store and boot steps of `clone` and `on`. Each command
//! locks the pool's record, does its work and exits.
mod golden;
mod record;
#[cfg(test)]
mod tests;

pub use record::PoolName;
use record::{Found, Member, Pool, Store};

use super::{Checked, Manager, Operation, SHUTDOWN, clone, clone::Created, quote};
use crate::{
    Device, DeviceSets, Error, Result, Simctl,
    device::Listing,
    fs_writes::{clone::Paths, pools_root},
    launchd::{Labels, Timeouts, managed},
    simctl::{check_interrupted, cleanup},
};
use leansim_core::{Platform, Profile};
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread::ScopedJoinHandle,
    time::{Duration, Instant},
};

/// Free space that must remain before another member boots: 1 GiB for the
/// member and 5 GiB for everything else on the volume.
pub const DISK_FLOOR: u64 = 6 << 30;

type Report<'a> = &'a (dyn Fn(&str) + Sync);

pub struct Pools<'a> {
    simctl: &'a Simctl,
    sets: DeviceSets,
    timeouts: Timeouts,
    root: PathBuf,
    // The system boundaries that tests replace.
    pressure: fn() -> io::Result<u32>,
    disk: fn(&Path) -> io::Result<u64>,
    audit: fn(&Paths, Instant) -> Result<()>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Problem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub udid: Option<String>,
    pub reason: String,
}

/// What one `up`, `reset` or `down` did.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub name: String,
    /// Members this command had to make ready.
    pub wanted: usize,
    pub ready: Vec<String>,
    pub deleted: Vec<String>,
    /// Why no further members were started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// The golden's app database is out of date, so new members are slow at first.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outdated_golden: bool,
    pub failed: Vec<Problem>,
    /// Recorded simulators that no longer match their record, untouched.
    pub left_alone: Vec<Problem>,
    /// Interrupted clones that may still appear. Not a failure: a later command
    /// deletes them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    /// `reset` promises clean members, so stopping early is not a success.
    #[serde(skip)]
    pub needs_all: bool,
}

impl Outcome {
    fn new(name: &PoolName) -> Self {
        Self {
            name: name.as_str().into(),
            ..Self::default()
        }
    }
    fn fail(&mut self, udid: Option<&str>, e: Error) {
        self.failed.push(Problem {
            udid: udid.map(Into::into),
            reason: e.to_string(),
        });
    }
    /// `up` that stops for pressure or disk still succeeds with one member ready.
    pub fn ok(&self) -> bool {
        self.failed.is_empty()
            && self.left_alone.is_empty()
            && if self.needs_all {
                self.ready.len() == self.wanted
            } else {
                self.wanted == 0 || !self.ready.is_empty()
            }
    }
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub name: String,
    pub golden: String,
    pub runtime: String,
    pub set: String,
    pub count: usize,
    pub members: Vec<MemberStatus>,
}

#[derive(Debug, Serialize)]
pub struct MemberStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub udid: Option<String>,
    /// ready, down, not slim, unfinished, gone or changed.
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub struct Up<'a> {
    pub golden: &'a str,
    pub name: PoolName,
    pub count: usize,
    pub boot_jobs: usize,
    pub profile: Profile,
}

enum Job {
    /// An existing member. Leaves it alone if booting it fails.
    Boot {
        udid: String,
        booted: bool,
    },
    Clone {
        replaces: Option<String>,
    },
}

/// A member that is ready except for its first boot.
struct Cloned {
    device: Device,
    label: String,
    paths: Paths,
}

impl<'a> Pools<'a> {
    pub fn new(simctl: &'a Simctl, sets: &DeviceSets, timeouts: Timeouts) -> Result<Self> {
        Ok(Self {
            simctl,
            sets: sets.clone(),
            timeouts,
            root: pools_root()?,
            pressure: leansim_host::resources::pressure,
            disk: |path| Ok(leansim_host::resources::volume(path)?.available),
            audit: clone::audit,
        })
    }

    fn operation(&self) -> Operation<'_> {
        let budget = self.timeouts.boot + 2 * SHUTDOWN;
        Operation {
            audit: self.audit,
            same_name: true,
            ..Manager::new(self.simctl, &self.sets, self.timeouts).operation(budget)
        }
    }

    pub fn up(&mut self, request: Up<'_>, report: Report) -> Result<Outcome> {
        let name = &request.name;
        if request.count == 0 || request.boot_jobs == 0 {
            return Err(Error::Other(
                "-n and --boot-jobs must be at least 1 (use `leansim pool down` to remove a pool)"
                    .into(),
            ));
        }
        let golden = self.golden(request.golden, &request.profile)?;
        if !matches!(golden.set.as_str(), "default" | "testing")
            && !Path::new(&golden.set).is_absolute()
        {
            return Err(Error::Other(format!(
                "give device set {} as an absolute path, so that later pool commands find it",
                golden.set
            )));
        }
        let dir = Store::lock(&self.root, name)?;
        let new = Pool::new(name, &golden, &request.profile)?;
        let pool = self.load(name)?.unwrap_or_else(|| new.clone());
        for (what, same) in [
            ("golden simulator", pool.golden == new.golden),
            ("runtime", pool.runtime == new.runtime),
            ("device set", pool.set == new.set),
            (
                "profile",
                pool.except == new.except && pool.keep == new.keep,
            ),
        ] {
            if !same {
                return Err(Error::Other(format!(
                    "pool {} already exists with another {what}; run `leansim pool down {}` first",
                    quote(name.as_str()),
                    quote(name.as_str())
                )));
            }
        }
        let store = Store::new(dir, pool);
        let mut out = Outcome::new(name);
        let checked = self.reconcile(&store, &mut out).and_then(|list| {
            refuse_namesakes(&store.get(), name, &list)?;
            Ok(list)
        });
        let list = match checked {
            Ok(list) => list,
            Err(e) => {
                if store.get().members.is_empty() {
                    store.remove()?;
                }
                return Err(e);
            }
        };
        store.update(|p| p.count = request.count)?;

        let mut ready: Vec<_> = store.get().members;
        ready.retain(|m| m.is_ready() && store.get().identify(m, &list) == Found::Ours);
        for surplus in ready.split_off(ready.len().min(request.count)) {
            self.delete(&store, &surplus, &mut out);
        }
        // Booted members need no admission, so check them before starting others.
        let mut jobs: Vec<_> = ready
            .iter()
            .filter_map(Member::udid)
            .map(|udid| Job::Boot {
                udid: udid.into(),
                booted: list.find(&golden.set, udid).is_ok_and(|d| d.is_booted()),
            })
            .collect();
        jobs.sort_by_key(|j| !matches!(j, Job::Boot { booted: true, .. }));
        jobs.resize_with(request.count, || Job::Clone { replaces: None });
        self.run(&store, &golden, jobs, request.boot_jobs, report, &mut out);
        out.pending = pending(&store.get(), &list);
        Ok(out)
    }

    /// Replaces one member, or all of them, with fresh clones.
    pub fn reset(
        &mut self,
        name: &PoolName,
        only: Option<&str>,
        report: Report,
    ) -> Result<Outcome> {
        let store = self.open(name)?.ok_or_else(|| no_pool(name))?;
        let pool = store.get();
        if let Some(id) = only
            && !pool.members.iter().any(|m| m.udid() == Some(id))
        {
            return Err(Error::Other(format!(
                "{id} is not a member of pool {}",
                quote(name.as_str())
            )));
        }
        // Prove that replacements can be made before deleting anything.
        let golden = self.golden(&pool.golden, &pool.profile())?;
        let mut out = Outcome::new(name);
        out.needs_all = true;
        let before = pool;
        let list = self.reconcile(&store, &mut out)?;
        if !out.failed.is_empty() {
            return Ok(out);
        }
        let pool = store.get();
        refuse_namesakes(&pool, name, &list)?;
        let mut old: Vec<_> = pool.members.iter().collect();
        old.retain(|m| m.is_ready() && pool.identify(m, &list) == Found::Ours);
        let jobs = if let Some(id) = only {
            if out.left_alone.iter().any(|p| p.udid.as_deref() == Some(id)) {
                return Ok(out);
            }
            if old.len() > pool.count {
                return Err(Error::Other(format!(
                    "an interrupted command left pool {} with {} members instead of {}; run `leansim pool up` with -n {} first",
                    quote(name.as_str()),
                    old.len(),
                    pool.count,
                    pool.count
                )));
            }
            // After an interrupted reset, `id` can be the old member or its
            // replacement, and only one of them is left by now.
            let of = |m: &&Member| m.replaces().as_deref() == Some(id);
            let successors = before.members.iter().filter(of).filter_map(Member::udid);
            let same = |m: &&Member| m.udid() == Some(id);
            let predecessor = before.members.iter().find(same).unwrap().replaces();
            let left = |id: &&str| old.iter().any(|m| m.udid() == Some(*id));
            let replaces = successors
                .chain([id])
                .chain(predecessor.as_deref())
                .find(left)
                .map(String::from);
            if replaces.is_none() && old.len() == pool.count {
                return Err(Error::Other(format!(
                    "{id} is gone after an interrupted command, and pool {} is complete without it; see `leansim pool status {}` for its members",
                    quote(name.as_str()),
                    quote(name.as_str())
                )));
            }
            vec![Job::Clone { replaces }]
        } else {
            // A crash can leave an old member next to its replacement.
            for surplus in old.split_off(old.len().min(pool.count)) {
                self.delete(&store, surplus, &mut out);
            }
            let mut old = old.iter().filter_map(|m| m.udid()).map(String::from);
            std::iter::repeat_with(|| Job::Clone {
                replaces: old.next(),
            })
            .take(pool.count)
            .collect()
        };
        self.run(&store, &golden, jobs, DEFAULT_BOOT_JOBS, report, &mut out);
        out.pending = pending(&store.get(), &list);
        Ok(out)
    }

    /// Deletes the members and then the record. A missing pool is already down.
    pub fn down(&mut self, name: &PoolName) -> Result<Outcome> {
        let mut out = Outcome::new(name);
        let Some(store) = self.open(name)? else {
            return Ok(out);
        };
        let list = self.reconcile(&store, &mut out)?;
        for member in store.get().members {
            crate::simctl::check_cancelled()?;
            let known = |p: &Problem| p.udid.as_deref() == member.udid();
            if member.is_ready() && !out.left_alone.iter().any(known) {
                self.delete(&store, &member, &mut out);
            }
        }
        let pool = store.get();
        if pool.members.is_empty() {
            store.remove()?;
        } else {
            let pending = pending(&pool, &list).into_iter();
            out.left_alone
                .extend(pending.map(|reason| Problem { udid: None, reason }));
        }
        Ok(out)
    }

    pub fn status(&mut self, name: &PoolName) -> Result<Status> {
        let pool = self.load(name)?.ok_or_else(|| no_pool(name))?;
        let list = self.listing(&pool)?;
        let members = pool.members.iter().map(|m| {
            let found = pool.identify(m, &list);
            let booted = m
                .udid()
                .is_some_and(|id| list.find(&pool.set, id).is_ok_and(|d| d.is_booted()));
            let (state, reason) = match (m, found) {
                (Member::Ready { udid, .. }, Found::Ours) => {
                    match self.not_slim(&pool, udid, &list) {
                        Some(why) => ("not slim", Some(why)),
                        None if booted => ("ready", None),
                        None => ("down", None),
                    }
                }
                (_, Found::Gone) => ("gone", None),
                (Member::Ready { .. }, Found::Changed(why)) => ("changed", Some(why)),
                (_, Found::Changed(why)) => ("unfinished", Some(why)),
                (_, Found::Ours) => ("unfinished", None),
            };
            MemberStatus {
                udid: m.udid().map(Into::into),
                state,
                reason,
            }
        });
        let members = members.collect();
        crate::simctl::check_cancelled()?;
        Ok(Status {
            members,
            name: pool.name.clone(),
            golden: pool.golden.clone(),
            runtime: pool.runtime.clone(),
            set: pool.set.clone(),
            count: pool.count,
        })
    }

    /// The members a test runner can use now. Both runners look for simulators
    /// in the default set only, and Detox takes any that has the pool's name.
    pub fn members_for_tests(&mut self, name: &PoolName) -> Result<Vec<String>> {
        let pool = self.load(name)?.ok_or_else(|| no_pool(name))?;
        if pool.set != "default" {
            return Err(Error::Other(format!(
                "pool {} is in device set {}; test runners only look in the default set",
                quote(name.as_str()),
                pool.set
            )));
        }
        self.usable(&pool, name)
    }

    fn usable(&self, pool: &Pool, name: &PoolName) -> Result<Vec<String>> {
        let list = self.listing(pool)?;
        refuse_namesakes(pool, name, &list)?;
        let ids: Vec<String> = pool
            .members
            .iter()
            .filter(|m| m.is_ready() && pool.identify(m, &list) == Found::Ours)
            .filter_map(|m| m.udid().map(Into::into))
            .collect();
        if ids.is_empty() {
            return Err(Error::Other(format!(
                "pool {} has no ready members; run `leansim pool up` again",
                quote(name.as_str())
            )));
        }
        for id in &ids {
            if let Some(why) = self.not_slim(pool, id, &list) {
                return Err(Error::Other(format!(
                    "{id} in pool {} is not slim: {why}; run `leansim pool up` again, or replace it with `leansim pool reset {} {id}`",
                    quote(name.as_str()),
                    quote(name.as_str())
                )));
            }
        }
        Ok(ids)
    }

    /// Why a member would not run tests slim, read from the simulator itself:
    /// an erase or `leansim off` does not change the pool's record.
    fn not_slim(&self, pool: &Pool, id: &str, list: &Listing) -> Option<String> {
        let drift = || {
            let device = list.find(&pool.set, id)?;
            let op = self.operation();
            let guard = Checked {
                op: &op,
                device: &device,
            };
            op.session(&guard)?
                .drift(&desired(&pool.profile(), device.platform)?)
        };
        match drift() {
            Ok(plan) if plan.is_empty() => None,
            Ok(plan) => Some(format!(
                "{} services differ from the pool's profile",
                plan.to_disable.len() + plan.to_enable.len()
            )),
            Err(e) => Some(format!("cannot read its services: {e}")),
        }
    }

    /// Lock an existing pool.
    fn open(&mut self, name: &PoolName) -> Result<Option<Store>> {
        if self.load(name)?.is_none() {
            return Ok(None);
        }
        let dir = Store::lock(&self.root, name)?;
        // Another command may have removed it in the meantime.
        match self.load(name)? {
            Some(pool) => Ok(Some(Store::new(dir, pool))),
            None => {
                dir.remove()?;
                Ok(None)
            }
        }
    }

    /// Also brings the pool's own device set into scope for this command.
    fn load(&mut self, name: &PoolName) -> Result<Option<Pool>> {
        let Some(pool) = Pool::load(&self.root, name)? else {
            return Ok(None);
        };
        self.sets.register(pool.anchor().set_token());
        if !self.sets.names().any(|s| s == pool.set) {
            return Err(Error::Other(format!(
                "pool {} is in device set {}, which --only-set leaves out",
                quote(name.as_str()),
                pool.set
            )));
        }
        if !pool.in_place() {
            return Err(Error::Other(format!(
                "device set {} is no longer the folder {}, which has the simulators of pool {}; run this again once it is. To give up the pool and keep its simulators, delete {}",
                pool.set,
                pool.folder.display(),
                quote(name.as_str()),
                self.root.join(name.as_str()).display()
            )));
        }
        Ok(Some(pool))
    }

    fn listing(&self, pool: &Pool) -> Result<Listing> {
        self.operation()
            .mutation_listing(&pool.anchor(), &pool.golden)
    }

    fn golden(&self, id: &str, profile: &Profile) -> Result<Device> {
        // Its name can come from a file that is not up to date yet.
        let op = Operation {
            same_name: false,
            ..self.operation()
        };
        let golden = Manager::new(self.simctl, &self.sets, self.timeouts).find(&op, id)?;
        if golden.state != "Shutdown" {
            return Err(Error::Other(format!(
                "the golden simulator {id} is {}; run `leansim shutdown {id}` first",
                golden.state
            )));
        }
        op.plain(&golden)?;
        let guard = Checked {
            op: &op,
            device: &golden,
        };
        op.session(&guard)?
            .check_persistable(&desired(profile, golden.platform)?)?;
        Ok(golden)
    }

    /// Bring the record in line with the device set after crashes and outside
    /// changes. Afterwards every member is ready, changed or still being cloned.
    fn reconcile(&self, store: &Store, out: &mut Outcome) -> Result<Listing> {
        let list = self.listing(&store.get())?;
        store.update(|p| p.recover(&list, |_| true))?;
        let pool = store.get();
        for member in &pool.members {
            match (pool.identify(member, &list), member.udid()) {
                (Found::Gone, Some(id)) => store.forget(id)?,
                (Found::Changed(reason), Some(id)) => out.left_alone.push(Problem {
                    udid: Some(id.into()),
                    reason,
                }),
                (Found::Ours, _) if !member.is_ready() => self.delete(store, member, out),
                _ => {}
            }
        }
        // Finish a reset that stopped between the replacement and the deletion.
        for member in &pool.members {
            if let Member::Ready {
                replaces: Some(id), ..
            } = member
                && pool.identify(member, &list) == Found::Ours
                && let Some(old) = pool.members.iter().find(|m| m.udid() == Some(id))
                && pool.identify(old, &list) == Found::Ours
            {
                self.delete(store, old, out);
            }
        }
        if out.deleted.is_empty() {
            return Ok(list);
        }
        self.listing(&store.get())
    }

    fn delete(&self, store: &Store, member: &Member, out: &mut Outcome) {
        let Some(id) = member.udid() else { return };
        match self.delete_recorded(store, member) {
            Ok(()) => out.deleted.push(id.into()),
            Err(e) => out.fail(Some(id), e),
        }
    }

    /// The only way a pool deletes a simulator: recorded, and identical in UDID,
    /// runtime, set and name in the listings taken before stop and before delete.
    fn delete_recorded(&self, store: &Store, member: &Member) -> Result<()> {
        let pool = store.get();
        let id = member.udid().expect("only cloned members are deleted");
        let check = |list: &Listing| check_ours(&pool, id, list);
        clone::delete_clone(&self.operation(), &pool.anchor(), id, &check)?;
        store.forget(id)
    }

    /// A member that is about to be changed, only if it still matches its record.
    /// From here on the operation stops if it is renamed.
    fn member(
        &self,
        op: &Operation<'_>,
        store: &Store,
        golden: &Device,
        id: &str,
    ) -> Result<Device> {
        let list = op.lookup(golden, id)?;
        check_ours(&store.get(), id, &list)?;
        list.find(&golden.set, id)
    }

    fn admit(&self, set: &str) -> std::result::Result<(), String> {
        match (self.pressure)() {
            Ok(1) => {}
            Ok(2) => return Err("memory pressure is at the warning level".into()),
            Ok(4) => return Err("memory pressure is critical".into()),
            Ok(n) => return Err(format!("unknown memory pressure level {n}")),
            Err(e) => return Err(format!("cannot read the memory pressure: {e}")),
        }
        let token = if set == "default" { "" } else { set };
        let free = crate::device::set_path(token)
            .and_then(|p| Ok((self.disk)(&p)?))
            .map_err(|e| format!("cannot read the free disk space: {e}"))?;
        if free < DISK_FLOOR {
            return Err(format!(
                "only {:.1} GiB of disk is free, and a member needs {} GiB to start",
                free as f64 / (1u64 << 30) as f64,
                DISK_FLOOR >> 30
            ));
        }
        Ok(())
    }

    /// Clone on this thread, one at a time, and boot on at most `boot_jobs` others.
    /// The next clone is made while those boot, so that it can start at once.
    fn run(
        &self,
        store: &Store,
        golden: &Device,
        jobs: Vec<Job>,
        boot_jobs: usize,
        report: Report,
        out: &mut Outcome,
    ) {
        out.wanted = jobs.len();
        if jobs.iter().any(|j| matches!(j, Job::Clone { .. })) {
            out.outdated_golden = self.check_app_database(golden, report);
        }
        let failed_before = out.failed.len();
        // `reset` keeps the members it has left once a replacement fails.
        let replacing = jobs
            .iter()
            .any(|j| matches!(j, Job::Clone { replaces: Some(_) }));
        // Set before a failed clone is cleaned up, which can take seconds.
        let boot_failed = AtomicBool::new(false);
        let boot_failed = &boot_failed;
        std::thread::scope(|scope| {
            type Booting<'s> = (String, Option<String>, ScopedJoinHandle<'s, Result<()>>);
            let mut booting: Vec<Booting> = vec![];
            let wait_for_one = |booting: &mut Vec<_>, out: &mut Outcome| {
                let done = loop {
                    let finished = |(_, _, h): &Booting| h.is_finished();
                    match booting.iter().position(finished) {
                        Some(i) => break i,
                        None => std::thread::sleep(Duration::from_millis(20)),
                    }
                };
                let (udid, replaces, handle) = booting.swap_remove(done);
                match handle.join().expect("member thread panicked") {
                    Ok(()) => {
                        report(&format!("{udid} is ready"));
                        out.ready.push(udid);
                        // Only now is there a working simulator in its place.
                        if let Some(udid) = replaces {
                            let old = Member::Ready {
                                udid,
                                replaces: None,
                            };
                            self.delete(store, &old, out);
                        }
                    }
                    Err(e) => out.fail(Some(&udid), e),
                }
            };
            // Takes in every boot that is done, then waits until at most `most` run.
            let settle = |booting: &mut Vec<_>, out: &mut Outcome, most: usize| {
                let finished = |(_, _, h): &Booting| h.is_finished();
                while booting.len() > most || booting.iter().any(finished) {
                    wait_for_one(booting, out);
                }
            };
            // Whether one more may start. Boots raise the pressure for a while, so it
            // counts only once none is running.
            let may_start = |booting: &mut Vec<_>, out: &mut Outcome, checked: bool| {
                loop {
                    let failed = boot_failed.load(Ordering::Relaxed);
                    if replacing && (failed || out.failed.len() > failed_before) {
                        return Err("a replacement failed, so the other members stay".into());
                    }
                    if !checked {
                        return Ok(());
                    }
                    let Err(why) = self.admit(&golden.set) else {
                        return Ok(());
                    };
                    if booting.is_empty() {
                        return Err(why);
                    }
                    let fewer = booting.len() - 1;
                    settle(booting, out, fewer);
                }
            };
            for job in jobs {
                let boots_now = matches!(job, Job::Boot { .. });
                settle(&mut booting, out, boot_jobs - usize::from(boots_now));
                let checked = !matches!(job, Job::Boot { booted: true, .. });
                if let Err(why) = may_start(&mut booting, out, checked) {
                    out.stopped = Some(why);
                    break;
                }
                if check_interrupted().is_err() {
                    break;
                }
                match job {
                    Job::Boot { udid, .. } => {
                        report(&format!("Starting {udid}"));
                        let id = udid.clone();
                        let boot = scope.spawn(move || self.boot(store, golden, &id));
                        booting.push((udid, None, boot));
                    }
                    Job::Clone { replaces } => {
                        report(&format!("Cloning {}", golden.udid));
                        let cloned = match self.clone_member(store, golden, replaces.clone()) {
                            Ok(cloned) => cloned,
                            // The golden is the likely cause, so more clones would fail too.
                            Err(e) => {
                                out.fail(None, e);
                                break;
                            }
                        };
                        settle(&mut booting, out, boot_jobs - 1);
                        // The host changed while it was cloned.
                        if let Err(why) = may_start(&mut booting, out, true) {
                            out.stopped = Some(why);
                            if let Err(e) = self.clean_up(store, &cloned.label) {
                                let e = format!(
                                    "could not delete this clone, which never started: {e}"
                                );
                                out.fail(Some(&cloned.device.udid), Error::Other(e));
                            }
                            break;
                        }
                        // It stays on record, and the next command deletes it.
                        if check_interrupted().is_err() {
                            break;
                        }
                        let udid = cloned.device.udid.clone();
                        report(&format!("Starting {udid}"));
                        let boot = scope.spawn(move || self.first_boot(store, cloned, boot_failed));
                        booting.push((udid, replaces, boot));
                    }
                }
            }
            while !booting.is_empty() {
                wait_for_one(&mut booting, out);
            }
        });
        if check_interrupted().is_err() {
            out.stopped = Some("interrupted; run the command again to continue".into());
        }
    }

    fn boot(&self, store: &Store, golden: &Device, udid: &str) -> Result<()> {
        let op = self.operation();
        let device = self.member(&op, store, golden, udid)?;
        op.apply(&device, &store.get().profile(), "start the member")
            .map_err(|e| {
                Error::Other(format!(
                    "{e}; `leansim pool reset` replaces this member unless you renamed it"
                ))
            })
    }

    fn clone_member(
        &self,
        store: &Store,
        golden: &Device,
        replaces: Option<String>,
    ) -> Result<Cloned> {
        let op = self.operation();
        let (label, intent) = Member::cloning(replaces);
        store.update(|p| p.members.push(intent))?;
        self.prepare(&op, store, golden, &label).map_err(|e| {
            let e = explain(golden, e);
            self.discard(store, &label, e)
        })
    }

    /// Clone, record, detach from the golden, slim and name, all while shut down.
    fn prepare(
        &self,
        op: &Operation<'_>,
        store: &Store,
        golden: &Device,
        label: &str,
    ) -> Result<Cloned> {
        let created = Created::run(op, golden, label)?;
        let udid = created.id();
        let next = Member::Unfinished {
            udid: udid.into(),
            label: label.into(),
            replaces: None,
        };
        store.advance(label, udid, next)?;
        let pool = store.get();
        let device = self.member(op, store, golden, udid)?;
        let paths = op.detach(golden, &device)?;
        let guard = Checked {
            op,
            device: &device,
        };
        let desired = desired(&pool.profile(), golden.platform)?;
        let (session, desired) = (op.session(&guard)?, managed(&desired)?);
        loop {
            match session.seed_store(&desired) {
                // `leansim watch` is slimming the same new simulator.
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {
                    op.remaining()?;
                    std::thread::sleep(Duration::from_millis(50));
                }
                done => {
                    done?;
                    break;
                }
            }
        }
        op.mutate(&device, &["rename", udid, &pool.name])?;
        let device = self.member(op, store, golden, udid)?;
        Ok(Cloned {
            device,
            label: label.into(),
            paths,
        })
    }

    fn first_boot(&self, store: &Store, cloned: Cloned, failed: &AtomicBool) -> Result<()> {
        let Cloned {
            device,
            label,
            paths,
        } = cloned;
        let udid = device.udid.clone();
        let started = self
            .operation()
            .start(
                &paths,
                &device,
                &store.get().profile(),
                "start the new member",
            )
            .and_then(|()| {
                let ready = Member::Ready {
                    udid: udid.clone(),
                    replaces: None,
                };
                store.advance(&label, &udid, ready)
            });
        started.map_err(|e| {
            failed.store(true, Ordering::Relaxed);
            self.discard(store, &label, e)
        })
    }

    fn discard(&self, store: &Store, label: &str, e: Error) -> Error {
        match self.clean_up(store, label) {
            Ok(()) => e,
            Err(why) => Error::Other(format!("{e}; additionally could not clean it up: {why}")),
        }
    }

    /// Delete one member that failed or may not start. After Ctrl-C it stays on
    /// record as unfinished, and the next pool command deletes it.
    fn clean_up(&self, store: &Store, label: &str) -> Result<()> {
        if check_interrupted().is_err() {
            return Ok(());
        }
        cleanup(|| {
            let list = self.listing(&store.get())?;
            // Other clones may be running, so only this member may change.
            store.update(|p| p.recover(&list, |m| m.has_label(label)))?;
            // simctl's service can finish a clone after its command failed. The
            // record keeps such a clone, and the outcome lists it as pending.
            let ours = |m: &&Member| m.has_label(label) && m.udid().is_some();
            match store.get().members.iter().find(ours) {
                Some(m) => self.delete_recorded(store, m),
                None => Ok(()),
            }
        })
    }
}

pub const DEFAULT_BOOT_JOBS: usize = 2;

/// What to disable. A profile that disables nothing would make normal simulators.
fn desired(profile: &Profile, platform: Platform) -> Result<Labels> {
    let desired = profile.desired_for(platform);
    if desired.is_empty() {
        return Err(Error::Other(
            "this profile disables nothing, so the pool's simulators would not be slim".into(),
        ));
    }
    Ok(desired)
}

fn check_ours(pool: &Pool, id: &str, list: &Listing) -> Result<()> {
    let member = pool.members.iter().find(|m| m.udid() == Some(id));
    match member.map(|m| pool.identify(m, list)) {
        Some(Found::Ours) => Ok(()),
        Some(Found::Changed(why)) => Err(Error::Other(format!("left {id} alone: {why}"))),
        _ => Err(Error::NoSuchDevice(id.into())),
    }
}

/// The clones that never reported a UDID and may still appear.
fn pending(pool: &Pool, list: &Listing) -> Vec<String> {
    let lost = pool.members.iter().filter(|m| m.udid().is_none());
    lost.filter_map(|m| match pool.identify(m, list) {
        Found::Changed(why) => Some(why),
        _ => None,
    })
    .collect()
}

fn no_pool(name: &PoolName) -> Error {
    Error::Other(format!(
        "no pool named {}; create it with `leansim pool up`",
        quote(name.as_str())
    ))
}

/// Detox takes any simulator that has the pool's name, so only ready members may.
fn refuse_namesakes(pool: &Pool, name: &PoolName, list: &Listing) -> Result<()> {
    for d in list.devices.values().flatten() {
        if !name.matches(&d.name) {
            continue;
        }
        let member = pool.members.iter().find(|m| m.udid() == Some(&d.udid));
        let (what, fix) = match member {
            Some(m) if m.is_ready() && pool.identify(m, list) == Found::Ours => continue,
            Some(_) => (
                "is not a ready member",
                "run `leansim pool up` again, or delete it",
            ),
            None => (
                "is not in the pool",
                "rename it or choose another pool name",
            ),
        };
        return Err(Error::Other(format!(
            "simulator {} is also named {} but {what}, so Detox could run tests on it; {fix}",
            d.udid,
            quote(&d.name)
        )));
    }
    Ok(())
}

/// Matches Apple's `*.sb-????????-??????`.
fn is_sandbox_leftover(name: &[u8]) -> bool {
    name.len() >= 19
        && matches!(&name[name.len() - 19..], [b'.', b's', b'b', b'-', rest @ ..] if rest[8] == b'-')
}

/// Name the files behind Apple's known iOS 27.2 clone failure, if there are any.
fn explain(golden: &Device, e: Error) -> Error {
    if check_interrupted().is_err() {
        return e;
    }
    let mut files = vec![];
    let scan = crate::disk::open_data(golden).and_then(|data| {
        Ok(data.walk(true, |dir, name, _| {
            use std::os::unix::ffi::OsStrExt;
            if is_sandbox_leftover(name.as_bytes()) {
                files.push(dir.path.join(name).display().to_string());
            }
            Ok(true)
        })?)
    });
    if scan.is_err() || files.is_empty() {
        return e;
    }
    files.sort();
    Error::Other(format!(
        "{e}\n\nThis may be a known bug: Apple's Xcode 27.2 release notes (188407822) say that cloning an iOS 27.2 simulator can fail because of the permissions of leftover files. The golden simulator has {} of them:\n  {}\nleansim did not change them. Keep the golden shut down, delete exactly these files, and run the command again. Apple's command for that is:\n  find {} -name '*.sb-????????-??????' -delete",
        files.len(),
        files.join("\n  "),
        leansim_core::build::shell_quote(&golden.data_path.display().to_string())
    ))
}
