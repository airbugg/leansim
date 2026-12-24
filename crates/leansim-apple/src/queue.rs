pub use crate::fs_writes::queue::valid_id;
use crate::fs_writes::{
    queue::{QueueDir, metrics_file},
    read_plist_bytes,
};
use EntryState::{Granted, Waiting};
use leansim_core::queue::*;
use leansim_host::{account_home, proc, resources};
pub use leansim_host::{cancel, queue as host, runner::has_exited};
use serde_json::json;
use std::{
    io,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The last reading of `measure`, shared by all processes of this build and newer ones.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Measured {
    boot_session: String,
    /// Awake seconds.
    at: u64,
    /// Bytes by the start time of the simulator's launchd or the emulator.
    memory: Vec<((u64, u64), u64)>,
}

/// Since when (awake seconds) grants have had an empty place, by ID.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Empty {
    boot_session: String,
    at: u64,
    since: std::collections::BTreeMap<String, u64>,
    /// The number of places then. A job that gets more starts again.
    places: std::collections::BTreeMap<String, u32>,
}

/// A simulator start that is under way at the memory warning. Only one at a time.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Starting {
    boot_session: String,
    owner: Option<(i32, WallTime)>,
    job: String,
    since: Duration,
    /// Over, but memory must be read again before the next one.
    ended: bool,
}

impl Starting {
    const LONGEST: Duration = Duration::from_secs(600);
}

/// Lets others start at the memory warning again once it is dropped. Keep it until the
/// simulator has settled or failed. It also ends with this process.
#[must_use]
pub struct Start {
    dir: PathBuf,
    note: Starting,
}

impl Drop for Start {
    fn drop(&mut self) {
        let _ = (|| -> io::Result<()> {
            let lock = QueueDir::lock(&self.dir)?;
            if Queue::read_json::<Starting>(&self.dir)? == self.note {
                self.note.ended = true;
                lock.store(&serde_json::to_vec(&self.note)?)?;
            }
            Ok(())
        })();
    }
}

/// What still runs of a job that has ended.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Left {
    pub id: String,
    pub project: String,
    /// By start time.
    pub simulators: Vec<(u64, u64)>,
    pub processes: Vec<LeftProcess>,
    /// Now, for status.
    pub memory_mb: u64,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeftProcess {
    pub pid: i32,
    pub start: (u64, u64),
    pub name: String,
    pub memory_mb: u64,
}

impl Left {
    /// Keeps what still runs, with its memory now. Tells whether anything does.
    fn refresh(&mut self, h: &Host) -> bool {
        let sims: Vec<_> = h
            .booted
            .iter()
            .filter(|b| b.started.is_some_and(|s| self.simulators.contains(&s)))
            .collect();
        self.simulators = sims.iter().filter_map(|b| b.started).collect();
        self.processes.retain_mut(|p| {
            p.memory_mb = proc::usage(p.pid).map_or(0, |u| u.bytes >> 20);
            proc::start_time(p.pid).is_ok_and(|s| s == p.start)
        });
        self.processes
            .sort_by_key(|p| std::cmp::Reverse(p.memory_mb));
        self.memory_mb = sims.iter().map(|b| b.memory_mb).sum::<u64>()
            + self.processes.iter().map(|p| p.memory_mb).sum::<u64>();
        !self.simulators.is_empty() || !self.processes.is_empty()
    }
}

impl Measured {
    /// Seconds after which an emulator's reading is too old.
    const STALE: u64 = 30;
}

pub struct Status {
    pub state: State,
    pub decision: Decision,
    /// Jobs that ended and still have processes or simulators running.
    pub left: Vec<Left>,
    pub host: io::Result<Host>,
    pub outside: Option<usize>,
    pub metrics_error: Option<String>,
    pub measured: Option<u64>,
    /// The guarded service is bad for so long that jobs start all the same.
    pub guard_gave_up: bool,
    /// With `warningAnswers`: whether a simulator may start at the memory warning.
    pub at_warning: Option<Result<(), warning::No>>,
}

pub struct Queue {
    dir: PathBuf,
    config: PathBuf,
    boot: String,
    pub testing: bool,
}

pub fn wall() -> WallTime {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (t.as_secs(), t.subsec_micros().into())
}

pub fn owner(pid: u32) -> io::Result<Owner> {
    let pid = pid as i32;
    Ok(Owner {
        pid,
        start: proc::start_time(pid)?,
    })
}
fn alive(o: &Owner) -> bool {
    host::alive(o.pid, o.start)
}

fn valid(s: &State) -> bool {
    let mut ids = std::collections::HashSet::new();
    let valid_owner = |o: &Owner| o.pid > 0 && o.start.1 < 1_000_000;
    s.version == 1
        && !s.boot_session.is_empty()
        && s.finished.len() <= 50
        && s.entries.iter().all(|e| {
            valid_project(&e.project)
                && !e.id.is_empty()
                && ids.insert(&e.id)
                && e.seq < s.next_seq
                && (e.needs.memory_mb > 0
                    || (e.needs.sims == 0
                        && e.needs.disk_gb == 0
                        && matches!(e.state, Granted { ttl: Some(_), .. })))
                && e.grow.as_ref().is_none_or(|g| {
                    matches!(e.state, Granted { ttl: Some(_), .. })
                        && valid_owner(&g.owner)
                        && g.needs.sims > 0
                        && g.needs.memory_mb > 0
                })
                && match &e.state {
                    Waiting {
                        owner: Some(o),
                        child,
                    } => valid_owner(o) && child.as_ref().is_none_or(valid_owner),
                    Granted {
                        owner: Some(o),
                        child: Some(c),
                        expires_at: None,
                        ttl: None,
                        grown,
                        ..
                    } => grown.is_empty() && valid_owner(o) && valid_owner(c),
                    Granted {
                        owner: None,
                        child: None,
                        expires_at: Some(_),
                        ttl: Some(t),
                        at,
                        grown,
                        ..
                    } => {
                        let mut left = e.needs.sims;
                        let mut last = *at;
                        !t.is_zero()
                            && grown.iter().all(|&(when, wall, sims)| {
                                if when < last || wall.1 >= 1_000_000 || sims == 0 || sims > left {
                                    return false;
                                }
                                last = when;
                                left -= sims;
                                true
                            })
                    }
                    _ => false,
                }
        })
}

impl Queue {
    pub fn new() -> io::Result<Self> {
        if cfg!(debug_assertions)
            && let Some(path) = std::env::var_os("LEANSIM_QUEUE_TEST_DIR")
        {
            let dir = PathBuf::from(path);
            return Ok(Self {
                config: dir.join("queue.json"),
                dir,
                boot: "test".into(),
                testing: true,
            });
        }
        let home = account_home().ok_or(io::Error::other("missing account home"))?;
        Ok(Self {
            config: home.join(".config/leansim/queue.json"),
            dir: home.join("Library/Application Support/leansim/queue"),
            boot: host::boot()?,
            testing: false,
        })
    }
    pub fn policy(&self) -> io::Result<Policy> {
        let bytes = match read_plist_bytes(&self.config) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => b"{}".to_vec(),
            Err(e) => return Err(io::Error::other(format!("{}: {e}", self.config.display()))),
            Ok(b) => b,
        };
        let mb = if self.testing {
            16384
        } else {
            host::physical_mb()?
        };
        let limits = self.config.with_file_name("limits.json");
        let limits = match read_plist_bytes(&limits) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => b"{}".to_vec(),
            Err(e) => return Err(io::Error::other(format!("{}: {e}", limits.display()))),
            Ok(b) => b,
        };
        Policy::with_limits(
            Some(std::str::from_utf8(&bytes).map_err(io::Error::other)?),
            Some(std::str::from_utf8(&limits).map_err(io::Error::other)?),
            mb,
        )
        .map_err(|e| io::Error::other(format!("{}: {e}", self.config.display())))
    }
    fn guard(&self) -> Guard {
        QueueDir::read(&self.dir.join("guard"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Reads the memory of the running simulators and emulators when the shared reading is
    /// old. It takes too long for the queue's lock, and one process can do it for all.
    fn measure(&self) -> io::Result<()> {
        let age = |m: &Measured| {
            (m.boot_session == self.boot && m.at > 0)
                .then(|| host::awake().as_secs().saturating_sub(m.at))
        };
        let seen = age(&self.measured());
        if self.testing || seen.is_some_and(|t| t < 5) {
            return Ok(());
        }
        let dir = self.dir.join("measured");
        let lock = if seen.is_some() {
            match QueueDir::try_lock(&dir)? {
                Some(lock) => lock,
                None => return Ok(()),
            }
        } else {
            QueueDir::lock(&dir)?
        };
        if age(&self.measured()).is_some_and(|t| t < 5) {
            return Ok(());
        }
        let emulators = host::measured()?
            .into_iter()
            .filter_map(|b| Some((b.start?, b.emulator_bytes?)));
        let memory = crate::measure::simulators()?
            .into_iter()
            .chain(emulators)
            .collect();
        lock.store(&serde_json::to_vec(&Measured {
            boot_session: self.boot.clone(),
            at: host::awake().as_secs(),
            memory,
        })?)
    }

    /// Notes for how long places have been empty. After a pause without readings, it starts
    /// again, because something may have run in between.
    fn note_empty(&self, p: &Policy) -> io::Result<()> {
        let recent = |e: &Empty| host::awake().as_secs().saturating_sub(e.at) < 5;
        if self.testing || p.lend_minutes.is_none() || recent(&self.empty()) {
            return Ok(());
        }
        let Some(lock) = QueueDir::try_lock(&self.dir.join("empty"))? else {
            return Ok(());
        };
        let old = self.empty();
        if recent(&old) {
            return Ok(());
        }
        let h = self.sample(p)?;
        let entries = self.snapshot()?.entries;
        let at = host::awake().as_secs();
        let places = empty_places(p, &h, &entries);
        let since = places
            .iter()
            .map(|(id, n)| {
                let same = old.places.get(id) == Some(n);
                let since = old.since.get(id).filter(|_| same);
                (id.clone(), since.copied().unwrap_or(at))
            })
            .collect();
        lock.store(&serde_json::to_vec(&Empty {
            boot_session: self.boot.clone(),
            at,
            since,
            places,
        })?)
    }

    /// Nothing if the last note is old.
    fn empty(&self) -> Empty {
        QueueDir::read(&self.dir.join("empty"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Empty>(&b).ok())
            .filter(|e| {
                e.boot_session == self.boot
                    && host::awake().as_secs().saturating_sub(e.at) < Measured::STALE
            })
            .unwrap_or_default()
    }

    /// Notes what the processes of running jobs use.
    fn note_overuse(&self, p: &Policy) -> io::Result<()> {
        let recent = |o: &Overuse| host::awake().as_secs().saturating_sub(o.at) < 5;
        if self.testing || !p.count_overuse || recent(&self.overuse()) {
            return Ok(());
        }
        let Some(lock) = QueueDir::try_lock(&self.dir.join("overuse"))? else {
            return Ok(());
        };
        let old = self.overuse();
        if recent(&old) {
            return Ok(());
        }
        let jobs: Vec<_> = self
            .snapshot()?
            .entries
            .into_iter()
            .filter_map(|e| match e.state {
                Granted { child: Some(c), .. } => Some((e.id, e.needs.memory_mb, (c.pid, c.start))),
                _ => None,
            })
            .collect();
        // They count by their place.
        let emulators = host::booted()?
            .into_iter()
            .filter(|b| b.emulator_bytes.is_some())
            .filter_map(|b| b.start)
            .collect();
        let roots: Vec<_> = jobs.iter().map(|j| j.2).collect();
        let used = jobs
            .into_iter()
            .zip(crate::measure::trees(&roots, &emulators)?)
            .filter_map(|((id, asked, _), bytes)| Some((id, (bytes? >> 20, asked))))
            .collect();
        let new = Overuse {
            boot_session: self.boot.clone(),
            ..old
        };
        lock.store(&serde_json::to_vec(
            &new.next(host::awake().as_secs(), used),
        )?)
    }

    fn overuse(&self) -> Overuse {
        QueueDir::read(&self.dir.join("overuse"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Overuse>(&b).ok())
            .filter(|o| o.boot_session == self.boot)
            .unwrap_or_default()
    }

    /// The default if there is no file yet.
    fn read_json<T: Default + serde::de::DeserializeOwned>(dir: &std::path::Path) -> io::Result<T> {
        match QueueDir::read(dir)? {
            Some(b) => Ok(serde_json::from_slice(&b)?),
            None => Ok(T::default()),
        }
    }

    /// Notes available memory, swapping and the service's answers. Another program asks
    /// the service, so leansim adds no request.
    fn note_warning(&self, p: &Policy) -> io::Result<()> {
        let Some(file) = &p.warning_answers else {
            return Ok(());
        };
        let every = if self.testing { 0 } else { 5 };
        let recent = |w: &Warning| {
            let now = host::awake().as_secs();
            now.saturating_sub(w.at) < every && !w.outdated(now, wall().0)
        };
        let over = |s: &Starting| {
            let gone = |(pid, start)| !host::alive(pid, start);
            // Its process may have failed to note the end.
            let long = host::awake().saturating_sub(s.since) > Starting::LONGEST;
            s.boot_session == self.boot && (s.ended || long || s.owner.is_some_and(gone))
        };
        let starts = self.dir.join("start");
        if recent(&self.warning()) && !Self::read_json(&starts).is_ok_and(|s| over(&s)) {
            return Ok(());
        }
        let Some(lock) = QueueDir::try_lock(&self.dir.join("warning"))? else {
            return Ok(());
        };
        let old = Self::read_json::<Warning>(&self.dir.join("warning"))?;
        let old = Some(old).filter(|w| w.boot_session == self.boot);
        let old = old.unwrap_or_default();
        let last: Starting = Self::read_json(&starts)?;
        // Asked before the reading. One that ends during it needs another reading.
        let over = over(&last);
        if recent(&old) && !over {
            return Ok(());
        }
        let store = |w: &Warning| lock.store(&serde_json::to_vec(w)?);
        let answers = read_plist_bytes(std::path::Path::new(file))
            .ok()
            .and_then(|b| warning::answers(std::str::from_utf8(&b).ok()?))
            .unwrap_or_default();
        let memory = if self.testing {
            read_plist_bytes(&self.dir.join("memory.json"))
                .and_then(|b| Ok(serde_json::from_slice(&b)?))
        } else {
            resources::available_percent().and_then(|a| Ok((a, resources::swap_outs()?)))
        };
        let now = host::awake().as_secs();
        let (available, swap_outs) = match memory {
            Ok(m) => m,
            Err(e) => {
                // The earlier reading must not count any longer.
                store(&Warning { at: 0, ..old })?;
                return Err(e);
            }
        };
        let mut new = old.next(warning::Look {
            now,
            wall: wall().0,
            available,
            swap_outs,
            answers,
        });
        new.boot_session.clone_from(&self.boot);
        store(&new)?;
        if over {
            // This reading is newer than that start.
            let starts = QueueDir::lock(&starts)?;
            if Self::read_json::<Starting>(&self.dir.join("start"))? == last {
                starts.store(&serde_json::to_vec(&Starting::default())?)?;
            }
        }
        if !new.untold {
            return Ok(());
        }
        // Rather twice than never: whoever takes over from a dead process tells it again.
        self.update(
            |tx, _, _| {
                let mut event = at_warning(&new);
                event["time"] = json!(wall().0);
                event["event"] = json!("warning paused");
                event["seconds"] = json!(new.paused_until.saturating_sub(now));
                tx.events.push(event);
                Ok(())
            },
            false,
        )?;
        new.untold = false;
        store(&new)
    }

    fn warning(&self) -> Warning {
        Self::read_json(&self.dir.join("warning"))
            .ok()
            .filter(|w: &Warning| w.boot_session == self.boot)
            .unwrap_or_default()
    }

    /// Also if that can't be read. `note_warning` clears it once the start is over.
    fn starting(&self) -> bool {
        Self::read_json(&self.dir.join("start")).map_or(true, |s: Starting| {
            s.boot_session == self.boot && s.owner.is_some()
        })
    }

    /// For a job that starts a simulator in its own place while memory pressure is at the
    /// warning (level 2). `sims` counts its simulators with this one. None: wait and ask
    /// again.
    pub fn start_at_warning(&self, id: &str, sims: usize) -> io::Result<Option<Start>> {
        let p = self.policy()?;
        if p.warning_answers.is_none() {
            return Ok(None);
        }
        self.note_warning(&p)?;
        let me = owner(std::process::id())?;
        self.update(
            |tx, p, h| {
                let (p, Some(h)) = (p?, h) else {
                    return Ok(None);
                };
                if p.warning_answers.is_none() || !tx.s.may_start(tx.now, &p, h, id, sims) {
                    return Ok(None);
                }
                let dir = self.dir.join("start");
                let note = Starting {
                    boot_session: self.boot.clone(),
                    owner: Some((me.pid, me.start)),
                    job: id.into(),
                    since: tx.now,
                    ended: false,
                };
                QueueDir::lock(&dir)?.store(&serde_json::to_vec(&note)?)?;
                let e = &tx.s.entries[tx.index(id).expect("it holds places")];
                let mut event = record(e, "start", None);
                event["atWarning"] = at_warning(h.warning.as_ref().expect("it was asked"));
                tx.events.push(event);
                Ok(Some(Start { dir, note }))
            },
            true,
        )
    }

    /// Notes what a job leaves running. Call it before the job's place is given back,
    /// because simulators belong to places. It stops nothing.
    pub fn note_left(&self, id: &str, processes: Vec<(i32, (u64, u64))>) -> io::Result<()> {
        let p = self.policy()?;
        // First the lock: an older look would miss what other jobs have left since.
        let lock = QueueDir::lock(&self.dir.join("left"))?;
        let h = self.sample(&p)?;
        let s = self.snapshot()?;
        let Some(e) = s.entries.iter().find(|e| e.id == id) else {
            return Ok(());
        };
        let mut buf = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let mut left = Left {
            id: id.into(),
            project: e.project.clone(),
            simulators: simulators_of(&p, &h, &s.entries, id),
            processes: processes
                .into_iter()
                .filter_map(|(pid, start)| {
                    let path = proc::path(pid, &mut buf).ok()?;
                    let name = path.rsplit(|b| *b == b'/').next()?;
                    Some(LeftProcess {
                        pid,
                        start,
                        name: String::from_utf8_lossy(name).into(),
                        memory_mb: 0,
                    })
                })
                .collect(),
            memory_mb: 0,
        };
        if !left.refresh(&h) {
            return Ok(());
        }
        let mut all = self.left(&h);
        all.push(left.clone());
        let extra = all.len().saturating_sub(20);
        lock.store(&serde_json::to_vec(&all[extra..])?)?;
        drop(lock);
        self.update(
            |tx, _, _| {
                let mut event = json!(left);
                event["time"] = json!(wall().0);
                event["event"] = json!("left");
                tx.events.push(event);
                Ok(())
            },
            false,
        )
    }

    fn left(&self, h: &Host) -> Vec<Left> {
        let all: Vec<Left> = QueueDir::read(&self.dir.join("left"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        all.into_iter()
            .filter_map(|mut l| l.refresh(h).then_some(l))
            .collect()
    }

    fn measured(&self) -> Measured {
        QueueDir::read(&self.dir.join("measured"))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Takes a new reading when the shared one is old. Runs outside the queue's lock,
    /// because the service may take its time. One process reads, the others use the result.
    fn watch(&self, p: &Policy) -> io::Result<()> {
        if p.max_busy_percent.is_none() && p.guard_url.is_none() {
            return Ok(());
        }
        let every = if self.testing { 0 } else { 5 };
        let recent = |g: &Guard| {
            g.fresh(host::awake().as_secs(), &self.boot, p)
                && host::awake().as_secs().saturating_sub(g.at) < every
        };
        let seen = self.guard();
        if recent(&seen) {
            return Ok(());
        }
        let dir = self.dir.join("guard");
        let lock = if seen.fresh(host::awake().as_secs(), &self.boot, p) {
            match QueueDir::try_lock(&dir)? {
                Some(lock) => lock,
                None => return Ok(()),
            }
        } else {
            QueueDir::lock(&dir)?
        };
        let mut g = self.guard();
        if recent(&g) {
            return Ok(());
        }
        let known = g.fresh(host::awake().as_secs(), &self.boot, p);
        let down = g
            .down_since
            .filter(|_| g.boot_session == self.boot && g.url == p.guard_url);
        if !known {
            g = Guard {
                boot_session: self.boot.clone(),
                url: p.guard_url.clone(),
                ticks: self.ticks()?,
                ..Guard::default()
            };
            cancel::pause(Duration::from_millis(if self.testing { 10 } else { 1000 }))?;
        }
        let ask = || {
            p.guard_url
                .as_deref()
                .map(|url| answers(url, Duration::from_millis(p.guard_ms.into())))
                .transpose()
        };
        let good = ask()?;
        g = g.next(host::awake().as_secs(), self.ticks()?, good, known, p);
        if !known && good == Some(false) {
            let ticks = g.ticks;
            let busy = g.busy_since;
            g = g.next(host::awake().as_secs(), ticks, ask()?, known, p);
            g.busy_since = busy;
            // Still down after a time without readings: its limit doesn't start again.
            g.down_since = down.or(g.down_since);
        }
        lock.store(&serde_json::to_vec(&g)?)
    }

    fn ticks(&self) -> io::Result<Ticks> {
        let (busy, idle) = if self.testing {
            read_plist_bytes(&self.dir.join("ticks.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default()
        } else {
            resources::processor()?
        };
        Ok(Ticks { busy, idle })
    }

    fn sample(&self, p: &Policy) -> io::Result<Host> {
        let mut h = self.sample_host(p)?;
        if p.max_busy_percent.is_some() || p.guard_url.is_some() {
            let now = host::awake().as_secs();
            let g = self.guard();
            h.hold = if g.fresh(now, &self.boot, p) {
                g.hold(now, p)
            } else {
                Some(Reason::Host)
            };
        }
        Ok(h)
    }

    fn sample_host(&self, p: &Policy) -> io::Result<Host> {
        if self.testing {
            return match read_plist_bytes(&self.dir.join("host.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Host {
                    pressure: 1,
                    free_disk_mb: 102400,
                    booted: vec![],
                    alone_left: None,
                    hold: None,
                    empty_since: Default::default(),
                    overuse: Default::default(),
                    warning: None,
                    starting: false,
                }),
                other => Ok(serde_json::from_slice(&other?)?),
            }
            .map(|h: Host| self.with_warning(p, h));
        }
        // A starting simulator uses more for a moment. It counts by its grant until then.
        let settled = wall().0.saturating_sub(120);
        // An old reading is better than none for a simulator. An emulator then counts by what
        // macOS reports, which is never too little.
        let mut m = self.measured();
        if m.boot_session != self.boot {
            m = Measured::default();
        }
        let fresh = host::awake().as_secs().saturating_sub(m.at) < Measured::STALE;
        let memory: std::collections::HashMap<_, _> = m.memory.into_iter().collect();
        let booted = host::booted()?
            .into_iter()
            .map(|b| Booted {
                started: b.start,
                kind: if b.emulator_bytes.is_some() {
                    Kind::Emulator
                } else {
                    Kind::Simulator
                },
                memory_mb: b
                    .start
                    .filter(|s| match b.emulator_bytes {
                        Some(_) => fresh,
                        None => s.0 < settled,
                    })
                    .and_then(|start| memory.get(&start).copied())
                    .or(b.emulator_bytes)
                    .unwrap_or_default()
                    .div_ceil(1 << 20),
            })
            .collect();
        let alone_left = match &p.alone_hours {
            Some(h) => host::alone_left(h, wall().0 as i64)?,
            None => None,
        };
        let h = Host {
            pressure: resources::pressure()?,
            free_disk_mb: resources::volume(&account_home().ok_or(io::ErrorKind::NotFound)?)?
                .available
                >> 20,
            booted,
            alone_left,
            hold: None,
            empty_since: self.empty().since,
            overuse: if p.count_overuse {
                self.overuse().counted(host::awake().as_secs())
            } else {
                Default::default()
            },
            warning: None,
            starting: false,
        };
        Ok(self.with_warning(p, h))
    }

    fn with_warning(&self, p: &Policy, mut h: Host) -> Host {
        if p.warning_answers.is_some() {
            // In this order: a start is cleared only after the newer reading is stored.
            h.starting = self.starting();
            let w = self.warning();
            let old = w.outdated(host::awake().as_secs(), wall().0);
            h.warning = (!old).then_some(w);
        }
        h
    }

    fn load(&self, data: io::Result<Option<Vec<u8>>>) -> io::Result<Transaction> {
        let bad = |why: String| {
            io::Error::other(format!(
                "{}: {why}. Delete only when no queue job is running",
                self.dir.join("state.json").display()
            ))
        };
        let mut s = match data.map_err(|e| bad(e.to_string()))? {
            None => State::new(self.boot.clone()),
            Some(b) => serde_json::from_slice(&b).map_err(|e| bad(e.to_string()))?,
        };
        if !valid(&s) {
            return Err(bad("invalid state or unsupported version".into()));
        }
        let reboot = s.boot_session != self.boot;
        if reboot {
            s = State {
                counters: s.counters,
                finished: s.finished,
                next_seq: s.next_seq,
                ..State::new(self.boot.clone())
            };
        }
        let now = host::awake();
        let mut events = vec![];
        s.entries.retain_mut(|e| {
            if e.grow.as_ref().is_some_and(|g| !alive(&g.owner)) {
                e.account_wait(s.tick_at, now.as_secs(), &mut s.counters);
                events.push(record(e, "lost", None));
                e.grow = None;
                e.reason = None;
            }
            let event = match &e.state {
                Waiting { owner: Some(o), .. } if !alive(o) => "lost",
                Granted {
                    expires_at: Some(t),
                    ..
                } if *t <= now => "expired",
                Granted {
                    owner: Some(o),
                    child: Some(c),
                    ..
                } if !alive(o) && !alive(c) => "lost",
                _ => return true,
            };
            e.account_wait(s.tick_at, now.as_secs(), &mut s.counters);
            e.on_remove(now.as_secs(), &mut s.short_rest_until);
            events.push(record(e, event, None));
            false
        });
        Ok(Transaction {
            s,
            dirty: reboot || !events.is_empty(),
            events,
            now,
        })
    }
    pub fn snapshot(&self) -> io::Result<State> {
        Ok(self.load(QueueDir::read(&self.dir))?.s)
    }
    pub fn log(&self, id: &str) -> io::Result<(std::fs::File, PathBuf)> {
        let dir = QueueDir::lock(&self.dir)?;
        let state = self.load(dir.load())?.s;
        dir.log(id, &state)
    }
    pub fn status(&self) -> io::Result<Status> {
        let mut s = self.snapshot()?;
        let p = self.policy()?;
        // Nobody may have taken a reading yet, for example if all waiting builds are older.
        let _ = self.watch(&p);
        let _ = self.measure();
        let _ = self.note_warning(&p);
        let h = self.sample(&p);
        let now = host::awake().as_secs();
        let d = decide(now, &p, h.as_ref().ok(), &s);
        let left = h.as_ref().ok().and_then(|h| h.alone_left);
        s.entries
            .sort_by_key(|e| e.order(&p, left, now < d.short_rest_until));
        let outside = h.as_ref().ok().map(|h| outside_count(&p, h, &s.entries));
        let measured = h.as_ref().ok().and_then(|h| {
            if self.testing {
                Some(h.booted.iter().map(|b| b.memory_mb).sum())
            } else {
                let emulators = h
                    .booted
                    .iter()
                    .filter(|b| matches!(b.kind, Kind::Emulator))
                    .map(|b| b.memory_mb)
                    .sum::<u64>();
                if h.booted.iter().any(|b| matches!(b.kind, Kind::Simulator)) {
                    Some(
                        emulators
                            + (crate::measure::simulators().ok()?.values().sum::<u64>() >> 20),
                    )
                } else {
                    Some(emulators)
                }
            }
        });
        let now = host::awake().as_secs();
        let g = self.guard();
        Ok(Status {
            guard_gave_up: p.guard_url.is_some()
                && g.fresh(now, &self.boot, &p)
                && g.gave_up(now, &p),
            at_warning: h
                .as_ref()
                .ok()
                .filter(|_| p.warning_answers.is_some())
                .map(|h| s.at_warning(now, h)),
            decision: d,
            left: h.as_ref().map(|h| self.left(h)).unwrap_or_default(),
            host: h,
            outside,
            measured,
            metrics_error: p.metrics_file.as_deref().and_then(|path| {
                metrics_file(path, None)
                    .err()
                    .map(|e| format!("{path}: {e}"))
            }),
            state: s,
        })
    }

    fn update<T>(
        &self,
        change: impl FnOnce(&mut Transaction, io::Result<Policy>, Option<&Host>) -> io::Result<T>,
        sample: bool,
    ) -> io::Result<T> {
        let dir = QueueDir::lock(&self.dir)?;
        let mut tx = self.load(dir.load())?;
        let policy = self.policy();
        let h = policy
            .as_ref()
            .ok()
            .filter(|_| sample)
            .and_then(|p| self.sample(p).ok());
        let published = policy
            .as_ref()
            .ok()
            .and_then(|p| Some((p.metrics_file.clone()?, p.clone())));
        tx.now = host::awake();
        // Sampling can straddle a lease deadline. Never revive it on renew.
        tx.s.entries.retain_mut(|e| {
            if matches!(e.state, Granted { expires_at: Some(end), .. } if end <= tx.now) {
                e.account_wait(tx.s.tick_at, tx.now.as_secs(), &mut tx.s.counters);
                e.on_remove(tx.now.as_secs(), &mut tx.s.short_rest_until);
                tx.events.push(record(e, "expired", None));
                false
            } else {
                true
            }
        });
        let result = change(&mut tx, policy, h.as_ref());
        if tx.dirty || !tx.events.is_empty() {
            if !valid(&tx.s) {
                return Err(io::Error::other("invalid queue transition"));
            }
            dir.store(&serde_json::to_vec(&tx.s)?)?;
            if let Some((path, p)) = &published {
                // The change may have given places: nothing runs in them yet.
                let d = h
                    .as_ref()
                    .map(|h| decide(tx.now.as_secs(), p, Some(h), &tx.s));
                let _ = metrics_file(
                    path,
                    Some(&metrics(
                        tx.now.as_secs(),
                        p.max_sims,
                        p.goal_sims,
                        &tx.s,
                        &d.unwrap_or_default(),
                    )),
                );
            }
            for event in tx.events {
                let mut line = serde_json::to_vec(&event)?;
                line.push(b'\n');
                let _ = dir.append(&line);
            }
        }
        result
    }

    pub fn refuse_submit(&self, entry: Entry) -> io::Result<()> {
        self.update(
            |tx, _, _| {
                tx.refuse(&entry, 65, Refusal::TooBig);
                Ok(())
            },
            false,
        )
    }

    pub fn poll(
        &self,
        id: &str,
        new: Option<Entry>,
        ttl: Option<Duration>,
        deadline: Option<Duration>,
        grow_from: Option<Needs>,
    ) -> io::Result<Outcome> {
        if let Ok(p) = self.policy() {
            // Without a reading, `sample` lets nothing start.
            let _ = self.watch(&p);
            let _ = self.measure();
            let _ = self.note_empty(&p);
            let _ = self.note_overuse(&p);
            let _ = self.note_warning(&p);
            cancel::check_cancelled()?;
        }
        self.update(
            |tx, p, h| {
                let p = &p?;
                let enrolled = new.is_none();
                let now = tx.now.as_secs();
                if let Some(held) = grow_from {
                    let empty = held.memory_mb == 0;
                    let Some(i) = tx.index(id) else {
                        if enrolled && empty {
                            return Ok(Outcome::Exit(130));
                        }
                        return Err(io::Error::other("no live queue entry"));
                    };
                    let grant = &mut tx.s.entries[i];
                    if let Some(mut waiter) = new {
                        if !matches!(grant.state, Granted { ttl: Some(_), .. })
                            || grant.needs != held
                            || grant.grow.is_some()
                        {
                            return Err(io::Error::other("grant changed or already growing"));
                        }
                        waiter.seq = grant.seq;
                        waiter.queued_at = now;
                        waiter.heartbeat_at = now;
                        if empty {
                            *grant = waiter;
                        } else {
                            let Waiting {
                                owner: Some(owner), ..
                            } = waiter.state
                            else {
                                unreachable!()
                            };
                            grant.grow = Some(Grow {
                                owner,
                                needs: waiter.needs,
                            });
                            grant.queued_at = now;
                            grant.heartbeat_at = now;
                            grant.next_since = None;
                            grant.waited.clear();
                        }
                        tx.events.push(record(grant, "queued", None));
                    } else if !owns_wait(grant) {
                        return Ok(Outcome::Exit(130));
                    }
                } else if let Some(mut e) = new {
                    if tx.index(id).is_some() || tx.s.finished.iter().any(|f| f.id == id) {
                        return Err(io::Error::other("duplicate job ID"));
                    }
                    e.seq = tx.s.next_seq;
                    tx.s.next_seq = e
                        .seq
                        .checked_add(1)
                        .ok_or(io::Error::other("queue sequence exhausted"))?;
                    e.queued_at = now;
                    e.heartbeat_at = now;
                    tx.events.push(record(&e, "queued", None));
                    tx.s.entries.push(e);
                }
                let Some(i) = tx.index(id) else {
                    return Ok(Outcome::Exit(130));
                };
                let e = &mut tx.s.entries[i];
                if now.saturating_sub(e.heartbeat_at) >= 15 {
                    e.heartbeat_at = now;
                    tx.dirty = true;
                }
                let mut d = tx.tick(p, h);
                let mut v = d
                    .verdicts
                    .remove(id)
                    .ok_or(io::Error::other("already granted"))?;
                let max_ttl = Duration::from_secs(u64::from(p.acquire_max_minutes) * 60);
                if tx.s.entries[i].grow.is_none() && ttl.is_some_and(|t| t > max_ttl) {
                    v = Verdict::TooBig(format!("acquireMaxMinutes is {}", p.acquire_max_minutes));
                }
                match v {
                    _ if grow_from.is_some() && cancel::check_interrupted().is_err() => {
                        tx.end_wait(i, enrolled, 130, Refusal::Cancelled);
                        Ok(Outcome::Exit(130))
                    }
                    Verdict::TooBig(msg) => {
                        tx.end_wait(i, enrolled, 65, Refusal::TooBig);
                        Ok(Outcome::TooBig(msg))
                    }
                    _ if deadline.is_some_and(|end| tx.now >= end) => {
                        tx.end_wait(i, enrolled, 75, Refusal::Timeout);
                        Ok(Outcome::Exit(75))
                    }
                    Verdict::Wait(r) => Ok(Outcome::Wait(r)),
                    Verdict::Start => {
                        let e = &mut tx.s.entries[i];
                        let wall_at = wall();
                        if !e.apply_growth(p, now, wall_at) {
                            let Waiting { owner, child } = &mut e.state else {
                                unreachable!()
                            };
                            e.state = Granted {
                                at: now,
                                wall_at,
                                grown: vec![],
                                owner: if ttl.is_some() { None } else { owner.take() },
                                child: child.take(),
                                expires_at: ttl.map(|t| tx.now + t),
                                ttl,
                                cancelled: false,
                                short_rest_seconds: e
                                    .needs
                                    .short_rest_seconds(p, h.and_then(|h| h.alone_left)),
                            };
                        }
                        e.reason = None;
                        if e.needs.sims > 0 {
                            tx.s.last_sim_start = Some(now)
                        }
                        tx.s.counters.grants = tx.s.counters.grants.saturating_add(1);
                        let mut event = record(e, "granted", None);
                        if let Some(h) = h.filter(|h| h.pressure != 1)
                            && let Some(w) = &h.warning
                        {
                            event["atWarning"] = at_warning(w);
                        }
                        tx.events.push(event);
                        Ok(Outcome::Start)
                    }
                }
            },
            true,
        )
    }

    pub fn action(&self, id: &str, action: Action) -> io::Result<()> {
        self.update(
            |tx, p, h| {
                let i = tx
                    .index(id)
                    .ok_or(io::Error::other("no live queue entry"))?;
                if matches!(action, Action::First) {
                    if !tx.s.move_first(id) {
                        return Err(io::Error::other("this job is not waiting"));
                    }
                    tx.dirty = true;
                    tx.events.push(record(&tx.s.entries[i], "first", None));
                    if let Ok(p) = &p {
                        tx.tick(p, h);
                    }
                    return Ok(());
                }
                let e = &mut tx.s.entries[i];
                if matches!(action, Action::StopGrow { .. }) && !owns_wait(e) {
                    return Ok(());
                }
                match (action, &mut e.state) {
                    (
                        Action::Renew(sims),
                        Granted {
                            expires_at: Some(end),
                            ttl: Some(t),
                            grown,
                            ..
                        },
                    ) => {
                        if sims == Some(0) && e.needs.sims > 0 && e.grow.is_some() {
                            return Err(io::Error::other("cannot shrink to 0 while growing"));
                        }
                        let limit = match p {
                            Ok(ref policy) => policy.acquire_max_minutes,
                            Err(e) => return Err(e),
                        };
                        *end = tx.now + (*t).min(Duration::from_secs(u64::from(limit) * 60));
                        if let Some(sims) = sims {
                            let mut remove = e.needs.sims.saturating_sub(sims);
                            while let Some((_, _, count)) = grown.last_mut() {
                                if remove < *count {
                                    *count -= remove;
                                    break;
                                }
                                remove -= *count;
                                grown.pop();
                            }
                            e.needs.shrink(sims);
                        }
                        tx.dirty = true;
                    }
                    (Action::Release, Granted { ttl: Some(_), .. }) => {
                        e.account_wait(tx.s.tick_at, tx.now.as_secs(), &mut tx.s.counters);
                        tx.release(i, None);
                    }
                    (Action::Cancel, Granted { .. }) if e.grow.is_some() => {
                        e.account_wait(tx.s.tick_at, tx.now.as_secs(), &mut tx.s.counters);
                        tx.end_wait(i, true, 130, Refusal::Cancelled);
                    }
                    (Action::Cancel, Waiting { .. })
                    | (Action::Interrupt | Action::Abort | Action::StopGrow { .. }, _) => {
                        e.account_wait(tx.s.tick_at, tx.now.as_secs(), &mut tx.s.counters);
                        if matches!(
                            action,
                            Action::Abort | Action::StopGrow { interrupted: false }
                        ) {
                            tx.end_wait(i, true, 1, Refusal::Error)
                        } else {
                            tx.end_wait(i, true, 130, Refusal::Cancelled)
                        }
                    }
                    (
                        Action::Cancel,
                        Granted {
                            owner: Some(o),
                            child: Some(c),
                            cancelled,
                            ..
                        },
                    ) => {
                        if !alive(o) {
                            return Err(io::Error::other(format!(
                                "supervisor gone, job PID {}",
                                c.pid
                            )));
                        }
                        if !*cancelled {
                            *cancelled = true;
                            tx.events.push(record(e, "cancelled", None));
                        }
                    }
                    (Action::Finish(code), Granted { .. }) => tx.release(i, Some(code)),
                    _ => return Err(io::Error::other("wrong queue entry type")),
                }
                if let Ok(p) = &p {
                    tx.tick(p, h);
                }
                Ok(())
            },
            true,
        )
    }
}

/// Whether the service sends a good status within the time. Reads no more than that.
/// An error means that this process was cancelled, which says nothing about the service.
fn answers(url: &str, limit: Duration) -> io::Result<bool> {
    use std::io::{Read, Write};
    let end = std::time::Instant::now() + limit;
    let ask = || -> io::Result<bool> {
        let (host, address, path) = local_url(url).ok_or(io::ErrorKind::InvalidInput)?;
        let mut s = std::net::TcpStream::connect_timeout(&address, limit)?;
        s.set_write_timeout(Some(limit))?;
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )?;
        let mut head = [0; 12]; // "HTTP/1.1 200"
        let mut got = 0;
        while got < head.len() {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            s.set_read_timeout(Some(left))?;
            match s.read(&mut head[got..]) {
                Ok(0) => return Ok(false),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => cancel::check_cancelled()?,
                Err(e) => return Err(e),
            }
        }
        Ok(head.starts_with(b"HTTP/1.") && matches!(head[9], b'2' | b'3'))
    };
    let good = ask().unwrap_or(false) && std::time::Instant::now() < end;
    cancel::check_cancelled()?;
    Ok(good)
}

#[derive(Clone, Copy)]
pub enum Action {
    Cancel,
    /// Move a waiting job to the front of its kind.
    First,
    /// Optionally with fewer simulators.
    Renew(Option<u32>),
    Release,
    Finish(u8),
    /// Only the caller's pending grow can be interrupted or aborted.
    StopGrow {
        interrupted: bool,
    },
    /// Before the job started: leansim was interrupted, or failed.
    Interrupt,
    Abort,
}
pub enum Outcome {
    Wait(Reason),
    Start,
    Exit(u8),
    TooBig(String),
}

struct Transaction {
    s: State,
    now: Duration,
    dirty: bool,
    events: Vec<serde_json::Value>,
}
fn owns_wait(e: &Entry) -> bool {
    let owner = match &e.state {
        Waiting { owner, .. } => owner.as_ref(),
        Granted { .. } => e.grow.as_ref().map(|g| &g.owner),
    };
    owner.is_some_and(|o| o.pid == std::process::id() as i32)
}

/// What was known at a start at the memory warning, for the events.
fn at_warning(w: &Warning) -> serde_json::Value {
    let last = &w.answers[w.answers.len().saturating_sub(3)..];
    json!({
        "available": w.available, "swapOuts": w.swap_outs,
        "answersMs": last.iter().map(|a| a.ms).collect::<Vec<_>>()
    })
}

fn record(e: &Entry, event: &str, code: Option<u8>) -> serde_json::Value {
    let mut value = json!({
        "time": wall().0, "event": event, "id": e.id, "project": e.project,
        "needs": e.needs, "exitCode": code, "waitSeconds": e.waited
    });
    if let Some(g) = &e.grow {
        value["grow"] = json!(g.needs);
    }
    value
}
impl Transaction {
    fn index(&self, id: &str) -> Option<usize> {
        self.s.entries.iter().position(|e| e.id == id)
    }
    fn remove(&mut self, i: usize, finished: Option<u8>) -> Entry {
        let e = self.s.entries.remove(i);
        e.on_remove(self.now.as_secs(), &mut self.s.short_rest_until);
        if let Some(code) = finished
            && matches!(
                e.state,
                Waiting { child: Some(_), .. } | Granted { child: Some(_), .. }
            )
        {
            self.s.record_finished(Finished {
                id: e.id.clone(),
                project: e.project.clone(),
                exit_code: code.into(),
            });
        }
        e
    }
    fn release(&mut self, i: usize, code: Option<u8>) {
        let e = self.remove(i, code);
        self.events.push(record(&e, "released", code));
    }
    fn end_wait(&mut self, i: usize, enrolled: bool, code: u8, reason: Refusal) {
        let e = if self.s.entries[i].grow.is_some() {
            let e = &mut self.s.entries[i];
            let waiting = e.clone();
            e.grow = None;
            e.reason = None;
            waiting
        } else {
            self.remove(i, enrolled.then_some(code))
        };
        self.refuse(&e, code, reason);
    }
    fn refuse(&mut self, e: &Entry, code: u8, reason: Refusal) {
        let event = if reason == Refusal::Cancelled {
            "cancelled"
        } else {
            "refused"
        };
        self.events.push(record(e, event, Some(code)));
        let n = self.s.counters.refusals.entry(reason).or_default();
        *n = n.saturating_add(1);
    }
    fn tick(&mut self, p: &Policy, h: Option<&Host>) -> Decision {
        let markers = |s: &State| {
            (
                s.drain,
                s.drain_rest_until,
                s.short_rest_until,
                s.last_abnormal_pressure,
                s.entries
                    .iter()
                    .map(|e| (e.next_since, e.reason))
                    .collect::<Vec<_>>(),
            )
        };
        let before = markers(&self.s);
        let d = tick(self.now.as_secs(), p, h, &mut self.s);
        self.dirty |= before != markers(&self.s);
        d
    }
}

#[cfg(test)]
fn waiter(id: &str) -> Entry {
    Entry {
        id: id.into(),
        project: "a".into(),
        seq: 0,
        queued_at: 0,
        heartbeat_at: 0,
        next_since: None,
        grow: None,
        state: Waiting {
            owner: Some(owner(std::process::id()).unwrap()),
            child: None,
        },
        needs: Needs {
            memory_mb: 5,
            ..Default::default()
        },
        reason: None,
        waited: Default::default(),
    }
}

#[test]
fn queue_release_preserves_or_refreshes_waits() {
    for (action, broken) in [
        (Action::Release, false),
        (Action::Renew(Some(1)), false),
        (Action::Release, true),
    ] {
        let dir = crate::fs_writes::fixtures::Temp::new();
        let q = Queue {
            config: dir.0.join("queue.json"),
            dir: dir.0.clone(),
            boot: "test".into(),
            testing: true,
        };
        let path = dir.0.join("queue.prom");
        dir.write(
            "queue.json",
            json!({"maxSims":2,"settleSeconds":0,"metricsFile":path}).to_string(),
        );
        let ttl = Some(Duration::from_secs(60));
        for (id, sims) in [("a", 2), ("b", 1)] {
            let mut e = waiter(id);
            e.needs.sims = sims;
            q.poll(id, Some(e), ttl, None, None).unwrap();
        }
        let mut before = q.snapshot().unwrap();
        before.tick_at -= 3;
        before.entries[1].queued_at = before.tick_at;
        dir.write("state.json", serde_json::to_string(&before).unwrap());
        if broken {
            dir.write("queue.json", "{");
        }
        q.action("a", action).unwrap();
        let after = q.snapshot().unwrap();
        if broken {
            assert_eq!(after.tick_at, before.tick_at);
            assert_eq!(after.entries.last().unwrap().reason, Some(Reason::Full));
            assert!(after.counters.wait_seconds.is_empty());
            dir.write("queue.json", "{}");
            q.action("b", Action::Cancel).unwrap();
            assert!(q.snapshot().unwrap().counters.wait_seconds[&Reason::Full] >= 3);
        } else {
            assert_eq!(after.entries.last().unwrap().reason, Some(Reason::Order));
            assert_eq!(
                after.counters.wait_seconds[&Reason::Full],
                after.tick_at - before.tick_at
            );
            assert!(
                std::fs::read_to_string(path)
                    .unwrap()
                    .contains("mac_sim_jobs_waiting{reason=\"full\"} 0")
            );
        }
        assert!(q.snapshot().unwrap().finished.is_empty());
    }
}

#[test]
fn queue_waiter_skips_unchanged_polls() {
    use std::os::unix::fs::MetadataExt;
    let dir = crate::fs_writes::fixtures::Temp::new();
    let q = Queue {
        config: dir.0.join("queue.json"),
        dir: dir.0.clone(),
        boot: "test".into(),
        testing: true,
    };
    dir.write(
        "host.json",
        r#"{"pressure":2,"freeDiskMb":80000,"booted":[]}"#,
    );
    let entry = waiter("a");
    let ttl = Some(Duration::from_secs(1));
    assert!(matches!(
        q.poll("a", Some(entry), ttl, None, None).unwrap(),
        Outcome::Wait(_)
    ));
    dir.write(
        "host.json",
        r#"{"pressure":1,"freeDiskMb":80000,"booted":[]}"#,
    );
    let original = std::fs::File::open(dir.0.join("state.json")).unwrap();
    assert!(matches!(
        q.poll("a", None, ttl, None, None).unwrap(),
        Outcome::Wait(_)
    ));
    assert_eq!(
        original.metadata().unwrap().ino(),
        dir.0.join("state.json").metadata().unwrap().ino()
    );
    q.action("a", Action::Cancel).unwrap();
    assert!(q.snapshot().unwrap().entries.is_empty());
}

#[test]
fn queue_short_rest_survives_window_changes_and_lost_owners() {
    for end in ["finish", "lost", "expired"] {
        let dir = crate::fs_writes::fixtures::Temp::new();
        let q = Queue {
            config: dir.0.join("queue.json"),
            dir: dir.0.clone(),
            boot: "test".into(),
            testing: true,
        };
        dir.write("queue.json", r#"{"aloneHours":"10:00-10:01","aloneShortMinutes":1,"drainMinutes":1,"settleSeconds":0}"#);
        let short = |id| {
            let mut e = waiter(id);
            e.needs.alone = true;
            e.needs.max_time_seconds = Some(60);
            e.state = Waiting {
                owner: Some(owner(std::process::id()).unwrap()),
                child: Some(owner(std::process::id()).unwrap()),
            };
            e
        };
        assert!(matches!(
            q.poll("a", Some(short("a")), None, None, None).unwrap(),
            Outcome::Start
        ));
        // The window opens while A runs, then closes before B polls again.
        dir.write(
            "host.json",
            r#"{"pressure":1,"freeDiskMb":80000,"booted":[],"aloneLeft":60}"#,
        );
        let mut ordinary = waiter("c");
        ordinary.needs.memory_mb = 200;
        let ttl = Some(Duration::from_secs(60));
        for (e, lease) in [(short("b"), None), (ordinary, ttl)] {
            let id = e.id.clone();
            assert!(matches!(
                q.poll(&id, Some(e), lease, None, None).unwrap(),
                Outcome::Wait(Reason::Alone)
            ));
        }
        if end == "finish" {
            q.action("a", Action::Finish(0)).unwrap();
        } else {
            let mut s = q.snapshot().unwrap();
            let Granted {
                owner,
                child,
                expires_at,
                ttl: lease,
                ..
            } = &mut s.entries[0].state
            else {
                unreachable!()
            };
            if end == "lost" {
                owner.as_mut().unwrap().start = (0, 0);
                child.as_mut().unwrap().start = (0, 0);
            } else {
                *owner = None;
                *child = None;
                *lease = ttl;
                *expires_at = Some(Duration::ZERO);
            }
            dir.write("state.json", serde_json::to_string(&s).unwrap());
        }
        dir.write(
            "host.json",
            r#"{"pressure":1,"freeDiskMb":80000,"booted":[]}"#,
        );
        assert!(matches!(
            q.poll("b", None, None, None, None).unwrap(),
            Outcome::Wait(Reason::Alone)
        ));
        assert!(matches!(
            q.poll("c", None, ttl, None, None).unwrap(),
            Outcome::Start
        ));
    }
}

#[test]
fn one_start_at_a_time_at_the_memory_warning() {
    let dir = crate::fs_writes::fixtures::Temp::new();
    let q = Queue {
        config: dir.0.join("queue.json"),
        dir: dir.0.clone(),
        boot: "test".into(),
        testing: true,
    };
    let answers = dir.0.join("answers");
    let minutes = |ms: &str| {
        let now = wall().0;
        let line = |i: u64| format!("{},{ms}\n", now - 60 * i);
        dir.write("answers", [2, 1, 0].map(line).concat());
    };
    let memory = |available: u32, swap_outs: u64| {
        dir.write("memory.json", json!([available, swap_outs]).to_string());
    };
    let level = |n: u32| {
        let h = json!({"pressure": n, "freeDiskMb": 90000, "booted": []});
        dir.write("host.json", h.to_string());
    };
    let events = |name: &str| -> Vec<serde_json::Value> {
        let all = std::fs::read_to_string(dir.0.join("events.jsonl")).unwrap();
        let all = all.lines().map(|l| serde_json::from_str(l).unwrap());
        all.filter(|e: &serde_json::Value| e["event"] == name)
            .collect()
    };
    // Quiet for long enough, without waiting for it here.
    let quiet = || {
        let mut w = q.warning();
        w.quiet_since = 0;
        w.paused_until = 0;
        w.untold = false;
        let lock = QueueDir::lock(&dir.0.join("warning")).unwrap();
        lock.store(&serde_json::to_vec(&w).unwrap()).unwrap();
    };
    dir.write("queue.json", json!({"settleSeconds": 0}).to_string());
    minutes("40");
    memory(25, 7);
    level(1);
    let mut e = waiter("a");
    e.needs.sims = 2;
    let ttl = Some(Duration::from_secs(60));
    q.poll("a", Some(e), ttl, None, None).unwrap();
    level(2);
    assert!(
        q.start_at_warning("a", 1).unwrap().is_none(),
        "off by default"
    );
    assert!(!dir.0.join("warning").exists());
    dir.write(
        "limits.json",
        json!({"warningAnswers": answers}).to_string(),
    );
    assert!(q.start_at_warning("a", 1).unwrap().is_none(), "just seen");
    quiet();
    let start = q.start_at_warning("a", 1).unwrap().unwrap();
    assert!(q.start_at_warning("a", 2).unwrap().is_none(), "under way");
    drop(start);
    // One that ended without a word doesn't count.
    let mut dead = std::process::Command::new("/bin/sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let gone = owner(dead.id()).unwrap();
    dead.kill().unwrap();
    dead.wait().unwrap();
    let note = Starting {
        boot_session: "test".into(),
        owner: Some((gone.pid, gone.start)),
        since: host::awake(),
        ..Starting::default()
    };
    let lock = QueueDir::lock(&dir.0.join("start")).unwrap();
    lock.store(&serde_json::to_vec(&note).unwrap()).unwrap();
    drop(lock);
    let second = q.start_at_warning("a", 2).unwrap().unwrap();
    // The end of an earlier one doesn't end it.
    drop(Start {
        dir: dir.0.join("start"),
        note,
    });
    let stored: Starting = Queue::read_json(&dir.0.join("start")).unwrap();
    assert!(stored == second.note && !stored.ended);
    // Its process lives on, but failed to note the end.
    // A Mac that has just started has no such time yet.
    let long_ago = host::awake().checked_sub(Starting::LONGEST + Duration::from_secs(1));
    if let Some(since) = long_ago {
        let stuck = Starting {
            since,
            ..second.note.clone()
        };
        let lock = QueueDir::lock(&dir.0.join("start")).unwrap();
        lock.store(&serde_json::to_vec(&stuck).unwrap()).unwrap();
        drop(lock);
        assert!(q.starting());
        q.note_warning(&q.policy().unwrap()).unwrap();
        assert!(!q.starting());
    }
    drop(second);
    assert!(q.start_at_warning("a", 3).unwrap().is_none(), "too many");
    let started = events("start");
    assert_eq!(started.len(), 2);
    assert_eq!(started[0]["id"], "a");
    assert_eq!(
        started[0]["atWarning"],
        json!({"available": 25, "swapOuts": 7, "answersMs": [40, 40, 40]})
    );
    // The queue's own start at the warning tells the same.
    let settled = || {
        let mut s = q.snapshot().unwrap();
        s.last_sim_start = None;
        dir.write("state.json", serde_json::to_string(&s).unwrap());
    };
    settled();
    let mut e = waiter("b");
    e.needs.sims = 1;
    assert!(matches!(
        q.poll("b", Some(e), ttl, None, None).unwrap(),
        Outcome::Start
    ));
    let granted = events("granted");
    assert!(granted[0]["atWarning"].is_null());
    assert_eq!(granted[1]["atWarning"], started[0]["atWarning"]);
    let ask = || q.start_at_warning("a", 1).unwrap().is_some();
    assert!(!ask(), "the other one is starting");
    settled();
    assert!(ask());
    // Swapping starts: one event, however often it is asked.
    memory(25, 8);
    for _ in 0..2 {
        assert!(q.start_at_warning("a", 1).unwrap().is_none());
    }
    assert_eq!(events("warning paused").len(), 1);
    assert_eq!(events("warning paused")[0]["seconds"], 600);
    // Whoever stored the pause may have died before it was in the events.
    let mut w = q.warning();
    w.untold = true;
    let lock = QueueDir::lock(&dir.0.join("warning")).unwrap();
    lock.store(&serde_json::to_vec(&w).unwrap()).unwrap();
    drop(lock);
    assert!(q.start_at_warning("a", 1).unwrap().is_none());
    assert_eq!(events("warning paused").len(), 2);
    quiet();
    minutes("");
    assert!(!ask(), "no answers");
    assert_eq!(events("warning paused").len(), 3);
    minutes("40");
    q.note_warning(&q.policy().unwrap()).unwrap();
    quiet();
    assert!(ask());
    std::fs::remove_file(&answers).unwrap();
    assert!(!ask(), "no file");
    // Without a reading, the one before doesn't count, and nor does it after a sleep.
    minutes("40");
    let ok = || {
        q.sample(&q.policy().unwrap())
            .unwrap()
            .at_warning(host::awake().as_secs())
    };
    q.note_warning(&q.policy().unwrap()).unwrap();
    quiet();
    assert_eq!(ok(), Ok(()));
    let mut slept = q.warning();
    slept.wall -= 3600;
    let lock = QueueDir::lock(&dir.0.join("warning")).unwrap();
    lock.store(&serde_json::to_vec(&slept).unwrap()).unwrap();
    drop(lock);
    assert_eq!(ok(), Err(warning::No::Reading));
    q.note_warning(&q.policy().unwrap()).unwrap();
    quiet();
    assert_eq!(ok(), Ok(()));
    std::fs::remove_file(dir.0.join("memory.json")).unwrap();
    assert!(q.note_warning(&q.policy().unwrap()).is_err());
    assert_eq!(ok(), Err(warning::No::Reading));
    // A pause isn't forgotten because the note of it can't be read once.
    dir.write("warning/state.json", "{");
    memory(25, 8);
    assert!(q.note_warning(&q.policy().unwrap()).is_err());
    let kept = std::fs::read(dir.0.join("warning/state.json")).unwrap();
    assert_eq!(kept, b"{");
    // Nobody can tell whether a start is under way.
    dir.write("start/state.json", "{");
    assert!(q.starting());
}
