//! Holds back new starts while the processors are saturated or a service on this Mac
//! answers badly. Never touches running jobs. Off unless the settings turn it on.
use super::{Policy, Reason};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Older than this, a reading says nothing about now.
pub const STALE: u64 = 30;

/// The last reading, shared by all waiting processes. Times are awake seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Guard {
    pub boot_session: String,
    /// The service it asked. Another one in the settings needs its own reading.
    pub url: Option<String>,
    pub at: u64,
    pub ticks: Ticks,
    pub busy_since: Option<u64>,
    /// Bad answers in a row.
    pub bad: u32,
    pub fine_since: Option<u64>,
    /// Since when the service is bad. Two bad answers set it, good ones for
    /// `guardCalmSeconds` clear it.
    pub down_since: Option<u64>,
}

/// Processor time since the start of the Mac. The kernel's counters wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ticks {
    pub busy: u32,
    pub idle: u32,
}

impl Guard {
    pub fn fresh(&self, now: u64, boot: &str, p: &Policy) -> bool {
        self.boot_session == boot
            && self.url == p.guard_url
            && self.at > 0
            && now.saturating_sub(self.at) < STALE
    }

    /// `known` is false when no usable reading came before this one.
    pub fn next(
        &self,
        now: u64,
        ticks: Ticks,
        good: Option<bool>,
        known: bool,
        p: &Policy,
    ) -> Self {
        let mut g = Self {
            at: now,
            ticks,
            ..self.clone()
        };
        let busy = u64::from(ticks.busy.wrapping_sub(self.ticks.busy));
        let total = busy + u64::from(ticks.idle.wrapping_sub(self.ticks.idle));
        g.busy_since = match p.max_busy_percent {
            Some(limit) if total > 0 && busy * 100 >= total * u64::from(limit) => {
                // Without a history, wait for one reading below the limit.
                let since = if known {
                    self.at
                } else {
                    now.saturating_sub(p.busy_seconds.into())
                };
                self.busy_since.or(Some(since))
            }
            _ => None,
        };
        match good {
            None => (g.bad, g.fine_since, g.down_since) = (0, None, None),
            Some(false) => {
                g.bad = self.bad.saturating_add(1);
                g.fine_since = None;
                if g.bad >= 2 {
                    g.down_since.get_or_insert(now);
                }
            }
            Some(true) => {
                g.bad = 0;
                let since = *g.fine_since.get_or_insert(now);
                if now.saturating_sub(since) >= p.guard_calm_seconds.into() {
                    g.down_since = None;
                }
            }
        }
        g
    }

    /// The service is bad for so long that waiting for it helps nobody.
    pub fn gave_up(&self, now: u64, p: &Policy) -> bool {
        self.down_since
            .is_some_and(|t| now.saturating_sub(t) >= p.guard_max_seconds.into())
    }

    pub fn hold(&self, now: u64, p: &Policy) -> Option<Reason> {
        if p.guard_url.is_some() && self.down_since.is_some() && !self.gave_up(now, p) {
            return Some(Reason::Guard);
        }
        self.busy_since
            .filter(|&t| {
                p.max_busy_percent.is_some() && now.saturating_sub(t) >= p.busy_seconds.into()
            })
            .map(|_| Reason::Processor)
    }
}

/// Host, address and path of `http://127.0.0.1:8080/health`. Only this Mac: leansim
/// makes no other connection.
pub fn local_url(url: &str) -> Option<(&str, SocketAddr, &str)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let address = match host.strip_prefix("localhost:") {
        Some(port) => format!("127.0.0.1:{port}").parse(),
        None => host.parse::<SocketAddr>(),
    }
    .ok()?;
    (address.ip().is_loopback() && address.port() > 0).then_some((
        host,
        address,
        if path.is_empty() { "/" } else { path },
    ))
}
