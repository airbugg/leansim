//! Admission for `leansim queue`. All times except process starts and wall_at
//! are seconds on the awake clock.
mod guard;
mod policy;
#[cfg(test)]
mod tests;
pub mod warning;

pub use guard::{Guard, Ticks, local_url};
pub use policy::Policy;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub use warning::Warning;

pub type WallTime = (u64, u64);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    pub pid: i32,
    pub start: WallTime,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Needs {
    pub sims: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    pub background: bool,
    pub alone: bool,
    pub max_time_seconds: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Run,
    Submit,
    Acquire,
}

/// Called only when the enclosing grant is live.
pub fn check_nested(command: Command, request: Needs, grant: Needs) -> Result<(), &'static str> {
    if command != Command::Run || request.alone {
        return Err("only run without --alone can share a grant");
    }
    if request.sims > grant.sims
        || request.memory_mb > grant.memory_mb
        || request.disk_gb > grant.disk_gb
    {
        return Err("nested run exceeds its grant");
    }
    Ok(())
}

impl Needs {
    /// A job without simulators that may start at the memory warning.
    fn small(self, p: &Policy) -> bool {
        self.sims == 0
            && !self.alone
            && self.max_time_seconds.is_some()
            && p.warning_job_mb.is_some_and(|max| self.memory_mb <= max)
    }

    pub fn short_rest_seconds(self, p: &Policy, left: Option<u64>) -> Option<u64> {
        (!self.background && self.short(p) && left < self.max_time_seconds)
            .then_some(u64::from(p.drain_minutes) * 60)
    }

    /// An `--alone` job that goes last and holds nobody back.
    fn yields(self, p: &Policy, left: Option<u64>, rest: bool) -> bool {
        (self.alone && self.background) || (rest && self.short_rest_seconds(p, left).is_some())
    }

    /// Gives back simulators with their share of memory and disk. Never takes more.
    pub fn shrink(&mut self, sims: u32) {
        if sims < self.sims {
            let share =
                |n: u64| (u128::from(n) * u128::from(sims)).div_ceil(u128::from(self.sims)) as u64;
            (self.memory_mb, self.disk_gb) = (share(self.memory_mb), share(self.disk_gb));
            self.sims = sims;
        }
    }

    /// An `--alone` job that doesn't fit the time left in `aloneHours`.
    fn outside_hours(self, p: &Policy, left: Option<u64>) -> bool {
        self.alone && !self.short(p) && left < self.max_time_seconds
    }

    fn short(self, p: &Policy) -> bool {
        self.alone
            && self
                .max_time_seconds
                .is_some_and(|t| t > 0 && t <= u64::from(p.alone_short_minutes) * 60)
    }

    pub fn too_big(&self, p: &Policy) -> Option<String> {
        if self.sims > p.max_sims {
            return Some(format!("maxSims is {}", p.max_sims));
        }
        if self.background && !self.alone && self.sims > p.fill_to {
            return Some(format!("fillTo is {}", p.fill_to));
        }
        if self.memory_mb > p.memory_budget_mb {
            return Some(format!("memoryBudgetMb is {}", p.memory_budget_mb));
        }
        if self.alone {
            let Some(seconds @ 1..) = self.max_time_seconds else {
                return Some("--alone requires a positive --max-time".into());
            };
            if seconds > u64::from(p.alone_max_minutes) * 60 {
                return Some(format!("aloneMaxMinutes is {}", p.alone_max_minutes));
            }
            if !self.short(p) && seconds > p.window_seconds().unwrap_or(0) {
                return Some("--max-time does not fit aloneHours".into());
            }
        }
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EntryState {
    Waiting {
        owner: Option<Owner>,
        child: Option<Owner>,
    },
    Granted {
        at: u64,
        wall_at: WallTime,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        grown: Vec<(u64, WallTime, u32)>,
        owner: Option<Owner>,
        child: Option<Owner>,
        expires_at: Option<std::time::Duration>,
        ttl: Option<std::time::Duration>,
        cancelled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        short_rest_seconds: Option<u64>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grow {
    pub owner: Owner,
    pub needs: Needs,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub project: String,
    pub needs: Needs,
    pub seq: u64,
    pub queued_at: u64,
    pub heartbeat_at: u64,
    pub next_since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grow: Option<Grow>,
    pub state: EntryState,
    pub waited: BTreeMap<Reason, u64>,
    pub reason: Option<Reason>,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub id: String,
    pub since: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Finished {
    pub id: String,
    pub project: String,
    pub exit_code: i32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct State {
    pub version: u32,
    pub boot_session: String,
    pub entries: Vec<Entry>,
    pub next_seq: u64,
    pub last_sim_start: Option<u64>,
    pub last_abnormal_pressure: Option<u64>,
    /// When the running drain began. All `--alone` jobs share it.
    pub drain: Option<u64>,
    pub drain_rest_until: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub short_rest_until: u64,
    pub counters: Counters,
    pub tick_at: u64,
    pub finished: Vec<Finished>,
}

fn is_zero(t: &u64) -> bool {
    *t == 0
}

impl State {
    /// Moves a waiting job before all others of its kind. Normal jobs still precede
    /// background ones, and a grant that asks for more keeps its place. Trades places, so
    /// older builds can read the result.
    pub fn move_first(&mut self, id: &str) -> bool {
        let mut line: Vec<_> = self
            .entries
            .iter_mut()
            .filter(|e| matches!(e.state, EntryState::Waiting { .. }))
            .collect();
        line.sort_by_key(|e| e.seq);
        let Some(at) = line.iter().position(|e| e.id == id) else {
            return false;
        };
        let places: Vec<_> = line.iter().map(|e| e.seq).collect();
        // The time after which nobody may pass the head keeps running.
        if let Some(since) = line[..at].iter().filter_map(|e| e.next_since).min() {
            line[at].next_since = Some(since);
        }
        line[..=at].rotate_right(1);
        for (e, seq) in line.into_iter().zip(places) {
            e.seq = seq;
        }
        true
    }

    pub fn new(boot_session: String) -> Self {
        Self {
            version: 1,
            boot_session,
            entries: vec![],
            next_seq: 0,
            last_sim_start: None,
            last_abnormal_pressure: None,
            drain: None,
            drain_rest_until: 0,
            short_rest_until: 0,
            counters: Counters::default(),
            tick_at: 0,
            finished: vec![],
        }
    }

    /// Whether this job has a live grant of at least `sims` places.
    pub fn holds(&self, now: std::time::Duration, id: &str, sims: usize) -> bool {
        self.entries.iter().any(|e| {
            e.id == id
                && e.needs.sims as usize >= sims
                && matches!(e.state, EntryState::Granted { cancelled: false, expires_at, .. }
                    if expires_at.is_none_or(|t| t > now))
        })
    }

    /// `holds`, without a place that another job uses now, and with no other start under
    /// way. For a start at the memory warning.
    pub fn may_start(
        &self,
        now: std::time::Duration,
        p: &Policy,
        h: &Host,
        id: &str,
        sims: usize,
    ) -> bool {
        let secs = now.as_secs();
        let d = decide(secs, p, Some(h), self);
        let mine = self.entries.iter().find(|e| e.id == id);
        let lent = d.taken && mine.is_some_and(|e| d.lent == Some(e.seq));
        // This job's own place is for this simulator, if no other job got one just then.
        let latest = |e: &&Entry| {
            matches!(&e.state, EntryState::Granted { at, grown, .. }
                if e.needs.sims > 0
                    && (Some(*at) == self.last_sim_start
                        || grown.iter().any(|g| Some(g.0) == self.last_sim_start)))
        };
        let mut latest = self.entries.iter().filter(latest);
        let own = latest.next().is_some_and(|e| e.id == id) && latest.next().is_none();
        sims > 0
            && (own || !self.just_started(secs))
            && !self.job_started(secs)
            && self.holds(now, id, sims + usize::from(lent))
            && h.at_warning(secs).is_ok()
    }

    /// Whether the queue may let one simulator or small job start at the memory warning.
    pub fn at_warning(&self, now: u64, h: &Host) -> Result<(), warning::No> {
        h.at_warning(now)?;
        if self.just_started(now) || self.job_started(now) {
            return Err(warning::No::Starting);
        }
        Ok(())
    }

    fn just_started(&self, now: u64) -> bool {
        self.last_sim_start
            .is_some_and(|t| now.saturating_sub(t) < warning::STARTING)
    }

    /// A job without simulators has no `last_sim_start`, but its grant says when it started.
    /// Whatever its size: the settings may have changed since.
    fn job_started(&self, now: u64) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.state, EntryState::Granted { at, .. }
                if now.saturating_sub(at) < warning::STARTING)
                && e.needs.sims == 0
        })
    }

    pub fn record_finished(&mut self, job: Finished) {
        self.finished.push(job);
        self.finished
            .drain(..self.finished.len().saturating_sub(50));
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Simulator,
    Emulator,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Booted {
    pub started: Option<WallTime>,
    pub kind: Kind,
    /// Measured. 0 for a simulator that is still starting.
    pub memory_mb: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub pressure: u32,
    pub free_disk_mb: u64,
    pub booted: Vec<Booted>,
    pub alone_left: Option<u64>,
    /// Why nothing new may start at the moment.
    #[serde(default)]
    pub hold: Option<Reason>,
    /// Since when (awake seconds) a grant has had a place in which nothing runs, by ID.
    #[serde(default)]
    pub empty_since: BTreeMap<String, u64>,
    /// MB that the processes of jobs use which have long used far more than asked, by ID.
    /// Without simulators and emulators.
    #[serde(default)]
    pub overuse: BTreeMap<String, u64>,
    /// Only with `warningAnswers`.
    #[serde(default)]
    pub warning: Option<Warning>,
    /// A start that `Queue::start_at_warning` allowed is under way.
    #[serde(default)]
    pub starting: bool,
}

impl Host {
    /// Whether one simulator may start although memory pressure isn't normal.
    pub fn at_warning(&self, now: u64) -> Result<(), warning::No> {
        let w = self.warning.as_ref().ok_or(warning::No::Reading)?;
        w.allows(now, self.pressure, self.starting)
    }
}

/// What the processes of the running jobs use. One waiting process notes it for all.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overuse {
    pub boot_session: String,
    pub at: u64,
    pub jobs: BTreeMap<String, Use>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Use {
    pub mb: u64,
    /// Since when it has been more than 1.5 times the request.
    pub since: Option<u64>,
}

impl Overuse {
    /// Older readings say nothing about what happened since.
    const STALE: u64 = 30;
    const LONG: u64 = 60;

    /// `used`: MB in use and MB asked for, by ID.
    pub fn next(&self, now: u64, used: BTreeMap<String, (u64, u64)>) -> Self {
        let known = now.saturating_sub(self.at) <= Self::STALE;
        let jobs = used.into_iter().map(|(id, (mb, asked))| {
            let old = self.jobs.get(&id).and_then(|u| u.since).filter(|_| known);
            let counted = old.is_some_and(|t| self.at.saturating_sub(t) >= Self::LONG);
            let since = if mb > asked.saturating_add(asked / 2) {
                old.or(Some(now))
            } else {
                old.filter(|_| counted && mb > asked)
            };
            (id, Use { mb, since })
        });
        Self {
            boot_session: self.boot_session.clone(),
            at: now,
            jobs: jobs.collect(),
        }
    }

    pub fn counted(&self, now: u64) -> BTreeMap<String, u64> {
        let long = |u: &Use| {
            u.since
                .is_some_and(|t| self.at.saturating_sub(t) >= Self::LONG)
        };
        self.jobs
            .iter()
            .filter(|(_, u)| now.saturating_sub(self.at) <= Self::STALE && long(u))
            .map(|(id, u)| (id.clone(), u.mb))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Start,
    Wait(Reason),
    TooBig(String),
}

#[derive(Clone, Debug, Default)]
pub struct Decision {
    pub verdicts: BTreeMap<String, Verdict>,
    pub next: Option<Marker>,
    pub drain: Option<u64>,
    pub drain_rest_until: u64,
    pub short_rest_until: u64,
    pub last_abnormal_pressure: Option<u64>,
    /// Places in which no simulator or emulator runs, by the grant's `seq`.
    pub empty: BTreeMap<u64, u32>,
    /// The grant, by `seq`, of which one empty place doesn't count at the moment.
    pub lent: Option<u64>,
    /// Another job uses what is lent.
    pub taken: bool,
    /// MB in use by grants that count at that instead of their request, by `seq`.
    pub uses: BTreeMap<u64, u64>,
}

#[derive(Default, Clone, Copy)]
struct Usage {
    sims: u128,
    memory_mb: u128,
    disk_gb: u128,
    /// Without simulators.
    jobs: u32,
    granted: bool,
    alone: bool,
}

impl Usage {
    fn reserve(&mut self, n: Needs) {
        self.sims += u128::from(n.sims);
        self.memory_mb += u128::from(n.memory_mb);
        self.disk_gb += u128::from(n.disk_gb);
        self.granted = true;
        self.alone |= n.alone;
    }

    fn blocked(self, n: Needs, p: &Policy, h: &Host, calm: bool, settling: bool) -> Option<Reason> {
        if n.outside_hours(p, h.alone_left) {
            return Some(Reason::Window);
        }
        if n.alone && (self.granted || self.sims != 0) {
            return Some(Reason::Alone);
        }
        let limit = if n.background && !n.alone {
            p.fill_to
        } else {
            p.max_sims
        };
        if self.sims + u128::from(n.sims) > u128::from(limit) {
            return Some(Reason::Full);
        }
        if h.hold.is_some() {
            return h.hold;
        }
        if !calm {
            return Some(Reason::Memory);
        }
        if self.memory_mb + u128::from(n.memory_mb) > u128::from(p.memory_budget_mb) {
            return Some(Reason::Budget);
        }
        if self.disk_gb + u128::from(n.disk_gb) + u128::from(p.min_free_disk_gb)
            > u128::from(h.free_disk_mb / 1024)
        {
            return Some(Reason::Disk);
        }
        if n.sims > 0 && settling {
            return Some(Reason::Order);
        }
        None
    }
}

/// How the running simulators and emulators fit the grants.
#[derive(Default)]
struct Matched {
    outside: Usage,
    /// MB that simulators of grants use beyond their share.
    excess: u128,
    /// Places in which nothing runs, by the grant's `seq`.
    empty: BTreeMap<u64, u32>,
    /// Simulators in places, with the grant's `seq`.
    placed: Vec<(u64, WallTime)>,
    /// MB that they use of their share and beyond it, by the grant's `seq`.
    memory: BTreeMap<u64, (u64, u64)>,
}

fn matched(p: &Policy, h: &Host, entries: &[Entry]) -> Matched {
    let mut slots = vec![];
    for e in entries {
        if let EntryState::Granted {
            at,
            wall_at,
            grown,
            child,
            ..
        } = &e.state
        {
            let mut original = e.needs.sims;
            let share = e.needs.memory_mb / u64::from(original.max(1));
            for &(when, wall, sims) in grown {
                original = original.saturating_sub(sims);
                slots.push((when, e.seq, wall, sims, share, None));
            }
            let own = child.as_ref().map(|c| c.start);
            slots.push((*at, e.seq, *wall_at, original, share, own));
        }
    }
    slots.sort_unstable();
    // A job can be the emulator itself. Its process was made while the job still waited.
    let own = |s: &(_, _, _, u32, _, Option<WallTime>), b: &Booted| {
        matches!(b.kind, Kind::Emulator) && s.3 > 0 && s.5.is_some() && s.5 == b.started
    };
    let mut boots: Vec<_> = h.booted.iter().collect();
    boots.sort_by_key(|b| (!slots.iter().any(|s| own(s, b)), b.started));
    let mut usage = Usage::default();
    let mut excess = 0;
    let mut placed = vec![];
    let mut memory = BTreeMap::<_, (u64, u64)>::new();
    for b in boots {
        if let Some(start) = b.started
            && let Some(i) = slots
                .iter()
                .position(|s| own(s, b))
                .or_else(|| slots.iter().position(|s| s.2 < start && s.3 > 0))
        {
            slots[i].3 -= 1;
            if matches!(b.kind, Kind::Simulator) {
                placed.push((slots[i].1, start));
            }
            let share = b.memory_mb.min(slots[i].4);
            excess += u128::from(b.memory_mb - share);
            let own = memory.entry(slots[i].1).or_default();
            own.1 += b.memory_mb - share;
            // Not measured yet: it counts with its usual share.
            own.0 += if b.memory_mb == 0 {
                slots[i].4.min(p.sim_memory_mb.into())
            } else {
                share
            };
            continue;
        }
        usage.sims += 1;
        usage.memory_mb += u128::from(b.memory_mb.max(p.sim_memory_mb.into()));
    }
    let mut empty = BTreeMap::new();
    for s in slots.iter().filter(|s| s.3 > 0) {
        *empty.entry(s.1).or_default() += s.3;
    }
    Matched {
        outside: usage,
        excess,
        empty,
        placed,
        memory,
    }
}

/// Grants with a place in which nothing runs, by ID, with the number of their places.
pub fn empty_places(p: &Policy, h: &Host, entries: &[Entry]) -> BTreeMap<String, u32> {
    let empty = matched(p, h, entries).empty;
    let mine = entries.iter().filter(|e| empty.contains_key(&e.seq));
    mine.map(|e| (e.id.clone(), e.needs.sims)).collect()
}

/// Start times of the simulators that run in the places of a grant.
pub fn simulators_of(p: &Policy, h: &Host, entries: &[Entry], id: &str) -> Vec<WallTime> {
    let seq = entries.iter().find(|e| e.id == id).map(|e| e.seq);
    let placed = matched(p, h, entries).placed;
    let mine = placed.into_iter().filter(|(s, _)| Some(*s) == seq);
    mine.map(|(_, start)| start).collect()
}

pub fn outside_count(p: &Policy, h: &Host, entries: &[Entry]) -> usize {
    matched(p, h, entries).outside.sims as usize
}

/// The `--alone` job that has yielded for so long that it may now hold back the others.
///
/// It gets the first `drainMinutes` of a period of `aloneWaitMinutes`. The periods are the
/// same for all processes and jobs, so this needs no state, and however many jobs wait, no
/// more than one drain is lost in each period. After a drain that brought nothing, a job
/// yields for as long as it had waited.
fn turn<'a>(now: u64, p: &Policy, left: Option<u64>, entries: &'a [Entry]) -> Option<&'a str> {
    let period = u64::from(p.alone_wait_minutes?) * 60;
    let drain = u64::from(p.drain_minutes) * 60;
    let start = now - now % period;
    if now - start >= drain {
        return None;
    }
    let has_turn = |e: &&Entry| {
        let mut from = e.queued_at.saturating_add(period);
        loop {
            let window = from.div_ceil(period).saturating_mul(period);
            if window >= start {
                return window == start;
            }
            let end = window + drain;
            from = end + (end - e.queued_at);
        }
    };
    entries
        .iter()
        .filter(|e| matches!(e.state, EntryState::Waiting { .. }))
        .filter(|e| e.needs.alone && e.needs.background && !e.needs.outside_hours(p, left))
        .filter(|e| now.saturating_sub(e.heartbeat_at) < 60)
        .filter(has_turn)
        .min_by_key(|e| e.seq)
        .map(|e| e.id.as_str())
}

pub fn decide(now: u64, p: &Policy, host: Option<&Host>, state: &State) -> Decision {
    let mut d = Decision {
        last_abnormal_pressure: state.last_abnormal_pressure,
        drain_rest_until: state.drain_rest_until,
        ..Decision::default()
    };
    if host.is_some_and(|h| h.pressure != 1) {
        d.last_abnormal_pressure = Some(now);
    }
    let calm = host.is_some_and(|h| h.pressure == 1)
        && d.last_abnormal_pressure
            .is_none_or(|t| now.saturating_sub(t) >= p.calm_seconds.into());
    let mut settling = state
        .last_sim_start
        .is_some_and(|t| now.saturating_sub(t) < p.settle_seconds.into());
    let Matched {
        outside: base,
        excess,
        empty,
        placed: _,
        memory,
    } = host
        .map(|h| matched(p, h, &state.entries))
        .unwrap_or_default();
    d.empty = empty;
    let drain_seconds = u64::from(p.drain_minutes) * 60;
    let left = host.and_then(|h| h.alone_left);
    if now < state.short_rest_until && p.alone_short_minutes > 0 {
        d.short_rest_until = state.short_rest_until;
    }
    let mut used = base;
    used.memory_mb += excess;
    let mut waiting = vec![];
    for e in &state.entries {
        match e.state {
            EntryState::Granted { .. } => {
                // Older versions allowed giving back the last place during growth.
                if e.grow.is_none() || e.needs.memory_mb > 0 {
                    used.reserve(e.needs);
                    used.jobs += u32::from(e.needs.sims == 0);
                }
                if let Some(mb) = host.and_then(|h| h.overuse.get(&e.id)) {
                    let (share, beyond) = memory.get(&e.seq).copied().unwrap_or_default();
                    let own = mb.saturating_add(share);
                    used.memory_mb += u128::from(own.saturating_sub(e.needs.memory_mb));
                    d.uses.insert(e.seq, own.saturating_add(beyond));
                }
                if e.grow.is_some() {
                    waiting.push(e);
                }
            }
            EntryState::Waiting { .. } => waiting.push(e),
        }
    }
    // One place at most, so that several late boots can't overload the Mac.
    if let (Some(minutes), Some(h)) = (p.lend_minutes, host)
        && let Some(e) = state.entries.iter().find(|e| {
            let since = h.empty_since.get(&e.id);
            d.empty.contains_key(&e.seq)
                && since.is_some_and(|t| now.saturating_sub(*t) >= u64::from(minutes) * 60)
        })
    {
        let over = used.sims > p.max_sims.into() || used.memory_mb > p.memory_budget_mb.into();
        let share = e.needs.memory_mb / u64::from(e.needs.sims.max(1));
        used.sims -= 1;
        // What a job uses beyond its request leaves nothing of it to lend.
        if !d.uses.contains_key(&e.seq) {
            used.memory_mb -= u128::from(share.min(p.sim_memory_mb.into()));
        }
        d.lent = Some(e.seq);
        d.taken = over;
    }
    let rest = now < d.short_rest_until;
    let turn = turn(now, p, left, &state.entries);
    waiting.sort_by_key(|e| {
        if turn == Some(e.id.as_str()) {
            return (false, false, e.seq);
        }
        e.order(p, left, rest)
    });
    // One start at a time. The next needs the same checks again.
    let mut at_warning =
        p.warning_answers.is_some() && host.is_some_and(|h| state.at_warning(now, h).is_ok());
    let mut barrier = None;
    let mut normal_blocked = false;
    // Polls may miss the deadline. Rest starts at the deadline, not the next poll.
    let mut drain = state.drain;
    if let Some(since) = drain
        && now.saturating_sub(since) >= drain_seconds
    {
        d.drain_rest_until = since.saturating_add(drain_seconds * 2);
        drain = None;
    }
    for e in waiting {
        let mut n = e.grow.as_ref().map_or(e.needs, |g| g.needs);
        if turn == Some(e.id.as_str()) {
            n.background = false; // as with --hold
        }
        let verdict = d
            .verdicts
            .entry(e.id.clone())
            .or_insert(Verdict::Wait(Reason::Order));
        if now.saturating_sub(e.heartbeat_at) >= 60 {
            continue;
        }
        let total = match e.total(p) {
            Ok(total) => total,
            Err(message) => {
                *verdict = Verdict::TooBig(message);
                continue;
            }
        };
        if used.alone {
            *verdict = Verdict::Wait(Reason::Alone);
            continue;
        }
        let Some(h) = host else {
            if n.alone && !n.yields(p, left, rest) {
                d.drain = drain;
            }
            *verdict = Verdict::Wait(Reason::Host);
            continue;
        };
        if let Some(reason) = barrier {
            *verdict = Verdict::Wait(reason);
            continue;
        }
        if n.background && normal_blocked {
            continue;
        }
        // A job that grows has its place already.
        let new_job = e.grow.is_none() && n.sims == 0;
        let one = (n.sims == 1 && !n.alone) || (new_job && n.small(p));
        let calm = calm || (at_warning && one);
        let full = new_job && p.max_jobs.is_some_and(|max| used.jobs >= max);
        let blocked = used.blocked(n, p, h, calm, settling);
        let Some(reason) = blocked.or(full.then_some(Reason::Jobs)) else {
            used.reserve(n);
            used.jobs += u32::from(new_job);
            settling |= n.sims > 0 && p.settle_seconds > 0;
            at_warning = false;
            *verdict = Verdict::Start;
            continue;
        };
        *verdict = Verdict::Wait(reason);
        if n.yields(p, left, rest) || (n.alone && now < d.drain_rest_until) {
            continue;
        }
        if reason == Reason::Jobs {
            // Only another job without simulators is in the way, so later ones with
            // simulators may start.
            normal_blocked |= !n.background;
            continue;
        }
        if n.alone && base.sims == 0 && reason != Reason::Window {
            // A pause, such as a pressure spike, must not restart the deadline.
            d.drain = drain;
        }
        if reason == Reason::Order {
            // Only settling is left to wait for, so later jobs get what remains.
            used.reserve(n);
            normal_blocked |= !n.background;
            continue;
        }
        if let Some(reason) = base.blocked(total, p, h, calm, false) {
            // No job that ends can help it.
            *verdict = Verdict::Wait(reason);
            continue;
        }
        if n.alone {
            d.drain = drain.or(Some(now));
            barrier = Some(Reason::Alone);
        } else {
            normal_blocked |= !n.background;
            if d.next.is_none() {
                let since = e.next_since.unwrap_or(now);
                d.next = Some(Marker {
                    id: e.id.clone(),
                    since,
                });
                if now.saturating_sub(since) >= u64::from(p.overtake_minutes) * 60 {
                    barrier = Some(Reason::Order);
                }
            }
        }
    }
    d
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Full,
    Memory,
    Budget,
    Disk,
    Alone,
    Window,
    Order,
    Host,
    Jobs,
    Processor,
    Guard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Timeout,
    TooBig,
    Cancelled,
    Error,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Counters {
    pub grants: u64,
    pub wait_seconds: BTreeMap<Reason, u64>,
    pub refusals: BTreeMap<Refusal, u64>,
}

impl Entry {
    fn total(&self, p: &Policy) -> Result<Needs, String> {
        let mut n = self.needs;
        if let Some(g) = &self.grow {
            n.sims = n
                .sims
                .checked_add(g.needs.sims)
                .ok_or_else(|| format!("maxSims is {}", p.max_sims))?;
            n.memory_mb = n
                .memory_mb
                .checked_add(g.needs.memory_mb)
                .ok_or_else(|| format!("memoryBudgetMb is {}", p.memory_budget_mb))?;
            n.disk_gb = n
                .disk_gb
                .checked_add(g.needs.disk_gb)
                .ok_or_else(|| "disk request too large".to_string())?;
        }
        if let Some(message) = n.too_big(p) {
            return Err(message);
        }
        Ok(n)
    }

    /// Only after a Start verdict checked the combined request.
    pub fn apply_growth(&mut self, p: &Policy, now: u64, wall: WallTime) -> bool {
        let Some(g) = &self.grow else {
            return false;
        };
        let sims = g.needs.sims;
        self.needs = self.total(p).expect("admitted growth fits");
        let EntryState::Granted { grown, .. } = &mut self.state else {
            unreachable!()
        };
        grown.push((now, wall, sims));
        self.grow = None;
        true
    }

    pub fn on_remove(&self, now: u64, short_rest_until: &mut u64) {
        if let EntryState::Granted {
            short_rest_seconds: Some(seconds),
            ..
        } = self.state
        {
            *short_rest_until = now.saturating_add(seconds);
        }
    }

    pub fn order(&self, p: &Policy, left: Option<u64>, rest: bool) -> (bool, bool, u64) {
        let n = self.needs;
        (n.yields(p, left, rest), n.background, self.seq)
    }

    pub fn account_wait(&mut self, last: u64, now: u64, counters: &mut Counters) {
        if let Some(reason) = self.reason {
            let elapsed = now.saturating_sub(last.max(self.queued_at));
            let seconds = self.waited.entry(reason).or_default();
            *seconds = seconds.saturating_add(elapsed);
            let total = counters.wait_seconds.entry(reason).or_default();
            *total = total.saturating_add(elapsed);
        }
    }
}

impl Reason {
    /// What the state says. Waiting processes of older versions refuse words they don't know.
    fn stored(self) -> Self {
        match self {
            Self::Jobs => Self::Full,
            Self::Budget | Self::Processor | Self::Guard => Self::Memory,
            r => r,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Full => "simulator limit",
            Self::Memory => "memory pressure",
            Self::Budget => "the memory budget for jobs",
            Self::Disk => "low disk space",
            Self::Alone => "a job that runs alone",
            Self::Window => "outside the hours for --alone",
            Self::Order => "other jobs are first, or a simulator is still starting",
            Self::Host => "this Mac's memory, disk or processes can't be read",
            Self::Jobs => "limit of jobs without simulators",
            Self::Processor => "the processors are saturated",
            Self::Guard => "a guarded service answers slowly or not at all",
        }
    }
}

/// Tick before removing entries or granting the caller's own Start. Other
/// eligible waiters are still waiting for their turn to take the lock.
pub fn tick(now: u64, p: &Policy, host: Option<&Host>, state: &mut State) -> Decision {
    let d = decide(now, p, host, state);
    for e in &mut state.entries {
        let Some(v) = d.verdicts.get(&e.id) else {
            continue;
        };
        e.account_wait(state.tick_at, now, &mut state.counters);
        e.reason = Some(match v {
            Verdict::Wait(r) => r.stored(),
            _ => Reason::Order,
        });
        // Kept once set: a pressure spike must not restart the overtaking deadline.
        if let Some(m) = d.next.as_ref().filter(|m| m.id == e.id) {
            e.next_since = Some(m.since);
        }
    }
    state.tick_at = now.max(state.tick_at);
    state.last_abnormal_pressure = d.last_abnormal_pressure;
    state.drain = d.drain;
    state.drain_rest_until = d.drain_rest_until;
    state.short_rest_until = d.short_rest_until;
    d
}

pub fn valid_project(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `d` has the reasons that the state doesn't tell apart, and the empty places.
pub fn metrics(now: u64, limit: u32, goal: u32, state: &State, d: &Decision) -> String {
    use std::fmt::Write;
    let mut oldest = 0;
    let mut waiting = BTreeMap::new();
    let mut leases = BTreeMap::new();
    for e in &state.entries {
        if e.grow.is_some() || matches!(e.state, EntryState::Waiting { .. }) {
            oldest = oldest.max(now.saturating_sub(e.queued_at));
            let reason = match d.verdicts.get(&e.id) {
                Some(Verdict::Wait(r)) => *r,
                _ => e.reason.unwrap_or(Reason::Order),
            };
            *waiting.entry(reason).or_insert(0_u64) += 1;
        }
        if matches!(e.state, EntryState::Granted { .. }) {
            let mut name = e.project.as_str();
            if !valid_project(name) || (leases.len() >= 30 && !leases.contains_key(name)) {
                name = "other";
            }
            let (places, sims) = leases.entry(name).or_insert((0_u64, 0_u64));
            *places += 1;
            *sims += u64::from(e.needs.sims);
        }
    }
    let mut out = String::new();
    for (metric, kind, values) in [
        ("sim_jobs_waiting", "gauge", &waiting),
        (
            "sim_wait_seconds_total",
            "counter",
            &state.counters.wait_seconds,
        ),
    ] {
        writeln!(out, "# TYPE mac_{metric} {kind}").unwrap();
        for r in [
            Reason::Full,
            Reason::Memory,
            Reason::Budget,
            Reason::Disk,
            Reason::Alone,
            Reason::Window,
            Reason::Order,
            Reason::Host,
            Reason::Jobs,
            Reason::Processor,
            Reason::Guard,
        ] {
            if kind == "counter" && r != r.stored() {
                continue;
            }
            let label = serde_json::to_string(&r).unwrap();
            let count = values.get(&r).copied().unwrap_or_default();
            writeln!(out, "mac_{metric}{{reason={label}}} {count}").unwrap();
        }
    }
    writeln!(out, "# TYPE mac_sim_oldest_wait_seconds gauge").unwrap();
    writeln!(out, "mac_sim_oldest_wait_seconds {oldest}").unwrap();
    if leases.is_empty() {
        leases.insert("other", (0, 0)); // an empty queue still shows that it is on
    }
    writeln!(out, "# TYPE mac_sim_leases gauge").unwrap();
    for (project, (places, _)) in &leases {
        writeln!(out, "mac_sim_leases{{project=\"{project}\"}} {places}").unwrap();
    }
    writeln!(out, "# TYPE mac_sim_leased gauge").unwrap();
    for (project, (_, sims)) in &leases {
        writeln!(out, "mac_sim_leased{{project=\"{project}\"}} {sims}").unwrap();
    }
    writeln!(out, "# TYPE mac_sim_limit gauge").unwrap();
    writeln!(out, "mac_sim_limit {limit}").unwrap();
    writeln!(out, "# TYPE mac_sim_places_empty gauge").unwrap();
    writeln!(
        out,
        "mac_sim_places_empty {}",
        d.empty.values().sum::<u32>()
    )
    .unwrap();
    writeln!(out, "# TYPE mac_sim_goal gauge").unwrap();
    writeln!(out, "mac_sim_goal {goal}").unwrap();
    writeln!(out, "# TYPE mac_sim_grants_total counter").unwrap();
    writeln!(out, "mac_sim_grants_total {}", state.counters.grants).unwrap();
    writeln!(out, "# TYPE mac_sim_refusals_total counter").unwrap();
    for r in [
        Refusal::Timeout,
        Refusal::TooBig,
        Refusal::Cancelled,
        Refusal::Error,
    ] {
        let label = serde_json::to_string(&r).unwrap();
        let count = state.counters.refusals.get(&r).copied().unwrap_or_default();
        writeln!(out, "mac_sim_refusals_total{{reason={label}}} {count}").unwrap();
    }
    out
}
