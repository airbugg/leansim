//! When a simulator may start although macOS warns about memory (level 2). The queue's
//! decision and `Queue::start_at_warning` both ask `Warning::allows`.
use serde::{Deserialize, Serialize};

/// Percent of memory that must be available.
const AVAILABLE: u32 = 25;
/// Seconds without anything swapped out.
const QUIET: u64 = 30;
/// Each of the last three answers took at most this long.
const FAST_MS: u64 = 500;
/// Two answers in a row that took longer end these starts for `PAUSE` seconds.
const SLOW_MS: u64 = 1000;
const PAUSE: u64 = 600;
/// The service is asked once a minute. A longer gap means that an answer is missing.
const GAP: u64 = 90;
/// Readings are taken every 5 seconds while a job waits.
const STALE: u64 = 10;
/// A simulator that a job got a place for counts as starting for this long. Afterwards its
/// memory is measured.
pub const STARTING: u64 = 120;

/// How long the watched service took. None: no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Seconds since 1970.
    pub at: u64,
    pub ms: Option<u64>,
}

/// One look at the Mac.
#[derive(Clone, Debug)]
pub struct Look {
    /// Awake seconds.
    pub now: u64,
    /// Seconds since 1970.
    pub wall: u64,
    pub available: u32,
    pub swap_outs: u64,
    pub answers: Vec<Answer>,
}

/// The last look and what is known from earlier ones, shared by all processes. Times are
/// awake seconds, except in `answers`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Warning {
    pub boot_session: String,
    pub at: u64,
    pub wall: u64,
    pub available: u32,
    /// Pages since the start of the Mac.
    pub swap_outs: u64,
    pub quiet_since: u64,
    pub answers: Vec<Answer>,
    pub paused_until: u64,
    /// The events don't have the pause yet.
    pub untold: bool,
}

/// Why no simulator may start at this level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum No {
    Level,
    Reading,
    Available,
    SwapOuts,
    Service,
    Paused,
    Starting,
}

impl No {
    pub fn words(self) -> &'static str {
        match self {
            Self::Level => "memory pressure is not at the warning level",
            Self::Reading => "no recent reading of the memory",
            Self::Available => "less than 25% of memory is available",
            Self::SwapOuts => "memory was swapped out in the last 30 seconds",
            Self::Service => "the watched service was slow, or its answers are missing",
            Self::Paused => "paused for 10 minutes after swapping or slow answers",
            Self::Starting => "another start is under way",
        }
    }
}

/// Lines of `SECONDS,MILLISECONDS`, oldest first. Without milliseconds, no answer came.
/// None if anything else is in there.
pub fn answers(text: &str) -> Option<Vec<Answer>> {
    let line = |l: &str| {
        let (at, ms) = l.split_once(',')?;
        let ms = match ms {
            "" => None,
            ms => Some(ms.parse().ok()?),
        };
        Some(Answer {
            at: at.parse().ok()?,
            ms,
        })
    };
    let all: Vec<_> = text.lines().map(line).collect::<Option<_>>()?;
    Some(all[all.len().saturating_sub(12)..].to_vec())
}

impl Warning {
    /// `self` must be of this boot, or empty.
    pub fn next(&self, look: Look) -> Self {
        let Look { now, wall, .. } = look;
        // Without an earlier look since the Mac started, nothing is known.
        let known = self.wall > 0;
        let same = known && self.swap_outs == look.swap_outs;
        let mut paused_until = self.paused_until;
        if known && !same {
            // If nobody looked for a while, it may have been just now.
            paused_until = now + PAUSE;
        }
        let slow = |a: &Answer| a.ms.is_none_or(|ms| ms > SLOW_MS);
        for pair in look.answers.windows(2) {
            // A time in the future says nothing. `answers_well` refuses it.
            if slow(&pair[0]) && slow(&pair[1]) && pair[1].at <= wall {
                let ago = wall - pair[1].at;
                paused_until = paused_until.max((now + PAUSE).saturating_sub(ago));
            }
        }
        Self {
            boot_session: self.boot_session.clone(),
            at: now,
            wall,
            available: look.available,
            swap_outs: look.swap_outs,
            quiet_since: if same { self.quiet_since } else { now },
            answers: look.answers,
            paused_until,
            untold: self.untold || (now < paused_until && !self.paused(now)),
        }
    }

    /// Whether the Mac slept or its clock was changed since the last look. What the look
    /// says about the time is worthless then.
    pub fn outdated(&self, now: u64, wall: u64) -> bool {
        wall.abs_diff(self.wall + now.saturating_sub(self.at)) > 1
    }

    pub fn paused(&self, now: u64) -> bool {
        now < self.paused_until
    }

    /// Whether one simulator may start now. `starting`: another start is under way.
    pub fn allows(&self, now: u64, pressure: u32, starting: bool) -> Result<(), No> {
        if pressure != 2 {
            return Err(No::Level);
        }
        if self.at == 0 || now.saturating_sub(self.at) > STALE {
            return Err(No::Reading);
        }
        if self.paused(now) {
            return Err(No::Paused);
        }
        if self.available < AVAILABLE {
            return Err(No::Available);
        }
        if now.saturating_sub(self.quiet_since) < QUIET {
            return Err(No::SwapOuts);
        }
        if !self.answers_well(now) {
            return Err(No::Service);
        }
        if starting {
            return Err(No::Starting);
        }
        Ok(())
    }

    fn answers_well(&self, now: u64) -> bool {
        let Some(last) = self.answers.last_chunk::<3>() else {
            return false;
        };
        let wall = self.wall + now.saturating_sub(self.at);
        let next = [last[1].at, last[2].at, wall];
        last.iter().zip(next).all(|(a, next)| {
            a.ms.is_some_and(|ms| ms <= FAST_MS)
                && next.checked_sub(a.at).is_some_and(|gap| gap <= GAP)
        })
    }
}
