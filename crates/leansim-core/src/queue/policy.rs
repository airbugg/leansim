use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct Policy {
    pub max_sims: u32,
    /// Published for the monitoring. Decides nothing.
    pub goal_sims: u32,
    pub fill_to: u32,
    pub memory_budget_mb: u64,
    pub sim_memory_mb: u32,
    pub sim_disk_gb: u32,
    pub min_free_disk_gb: u32,
    pub calm_seconds: u32,
    pub settle_seconds: u32,
    pub overtake_minutes: u32,
    pub drain_minutes: u32,
    pub alone_hours: Option<String>,
    pub alone_max_minutes: u32,
    pub alone_short_minutes: u32,
    pub acquire_max_minutes: u32,
    pub metrics_file: Option<String>,
    /// Jobs without simulators at a time.
    pub max_jobs: Option<u32>,
    pub max_busy_percent: Option<u32>,
    pub busy_seconds: u32,
    pub guard_url: Option<String>,
    pub guard_ms: u32,
    pub guard_calm_seconds: u32,
    pub guard_max_seconds: u32,
    /// An `--alone` job that yields may hold back others once it has waited this long.
    pub alone_wait_minutes: Option<u32>,
    /// A place in which nothing has run for this long may be lent.
    pub lend_minutes: Option<u32>,
    /// A job that uses far more memory than it asked for counts at what it uses.
    pub count_overuse: bool,
    /// A file with the answer times of a service, one a minute. With it, a simulator may
    /// start at the memory warning. See `Warning::allows`.
    pub warning_answers: Option<String>,
    /// With `warning_answers`, a job without simulators may start at the warning too, if it
    /// asks for at most this much memory, has a `--max-time` and isn't `--alone`.
    pub warning_job_mb: Option<u64>,
}

// Unknown fields are ignored: a newer version may have written them, and jobs keep
// waiting while leansim is updated.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    max_sims: Option<u32>,
    goal_sims: Option<u32>,
    fill_to: Option<u32>,
    memory_budget_mb: Option<u64>,
    sim_memory_mb: Option<u32>,
    sim_disk_gb: Option<u32>,
    min_free_disk_gb: Option<u32>,
    calm_seconds: Option<u32>,
    settle_seconds: Option<u32>,
    overtake_minutes: Option<u32>,
    drain_minutes: Option<u32>,
    alone_hours: Option<String>,
    alone_max_minutes: Option<u32>,
    alone_short_minutes: Option<u32>,
    acquire_max_minutes: Option<u32>,
    metrics_file: Option<String>,
}

/// In a file of their own, `limits.json`: versions before it refuse fields they don't know.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    max_jobs: Option<u32>,
    max_busy_percent: Option<u32>,
    busy_seconds: Option<u32>,
    guard_url: Option<String>,
    guard_ms: Option<u32>,
    guard_calm_seconds: Option<u32>,
    guard_max_seconds: Option<u32>,
    alone_wait_minutes: Option<u32>,
    lend_minutes: Option<u32>,
    count_overuse: Option<bool>,
    warning_answers: Option<String>,
    warning_job_mb: Option<u64>,
}

impl Policy {
    pub fn parse(json: Option<&str>, physical_mb: u64) -> Result<Self, String> {
        Self::with_limits(json, None, physical_mb)
    }

    pub fn with_limits(
        json: Option<&str>,
        limits: Option<&str>,
        physical_mb: u64,
    ) -> Result<Self, String> {
        let s: Settings = serde_json::from_str(json.unwrap_or("{}")).map_err(|e| e.to_string())?;
        let l: Limits = serde_json::from_str(limits.unwrap_or("{}"))
            .map_err(|e| format!("limits.json: {e}"))?;
        let max_sims = s.max_sims.unwrap_or(4);
        let p = Self {
            max_sims,
            goal_sims: s.goal_sims.unwrap_or(max_sims),
            fill_to: s.fill_to.unwrap_or(max_sims.saturating_sub(1).max(1)),
            memory_budget_mb: s.memory_budget_mb.unwrap_or(physical_mb / 3),
            sim_memory_mb: s.sim_memory_mb.unwrap_or(950),
            sim_disk_gb: s.sim_disk_gb.unwrap_or(2),
            min_free_disk_gb: s.min_free_disk_gb.unwrap_or(20),
            calm_seconds: s.calm_seconds.unwrap_or(15),
            settle_seconds: s.settle_seconds.unwrap_or(10),
            overtake_minutes: s.overtake_minutes.unwrap_or(10),
            drain_minutes: s.drain_minutes.unwrap_or(30),
            alone_hours: s.alone_hours,
            alone_max_minutes: s.alone_max_minutes.unwrap_or(120),
            alone_short_minutes: s.alone_short_minutes.unwrap_or(0),
            acquire_max_minutes: s.acquire_max_minutes.unwrap_or(30),
            metrics_file: s.metrics_file,
            max_jobs: l.max_jobs,
            max_busy_percent: l.max_busy_percent,
            busy_seconds: l.busy_seconds.unwrap_or(30),
            guard_url: l.guard_url,
            guard_ms: l.guard_ms.unwrap_or(1000),
            guard_calm_seconds: l.guard_calm_seconds.unwrap_or(60),
            guard_max_seconds: l.guard_max_seconds.unwrap_or(300),
            alone_wait_minutes: l.alone_wait_minutes,
            lend_minutes: l.lend_minutes,
            count_overuse: l.count_overuse.unwrap_or_default(),
            warning_answers: l.warning_answers,
            warning_job_mb: l.warning_job_mb,
        };
        for (name, n) in [
            ("maxSims", max_sims),
            ("goalSims", p.goal_sims),
            ("fillTo", p.fill_to),
            ("simMemoryMb", p.sim_memory_mb),
            ("simDiskGb", p.sim_disk_gb),
            ("minFreeDiskGb", p.min_free_disk_gb),
            ("overtakeMinutes", p.overtake_minutes),
            ("drainMinutes", p.drain_minutes),
            ("aloneMaxMinutes", p.alone_max_minutes),
            ("acquireMaxMinutes", p.acquire_max_minutes),
            ("maxJobs", p.max_jobs.unwrap_or(1)),
            ("maxBusyPercent", p.max_busy_percent.unwrap_or(1)),
            ("guardMs", p.guard_ms),
        ] {
            if n == 0 {
                return Err(format!("{name} must be positive"));
            }
        }
        if p.memory_budget_mb == 0 {
            return Err("memoryBudgetMb must be positive".into());
        }
        if p.warning_job_mb == Some(0) {
            return Err("warningJobMb must be positive".into());
        }
        if p.max_busy_percent > Some(100) {
            return Err("maxBusyPercent exceeds 100".into());
        }
        if p.alone_wait_minutes.is_some_and(|m| m <= p.drain_minutes) {
            return Err("aloneWaitMinutes must exceed drainMinutes".into());
        }
        if p.warning_answers
            .as_deref()
            .is_some_and(|f| !f.starts_with('/'))
        {
            return Err("warningAnswers must be an absolute path".into());
        }
        if p.guard_ms > 5000 {
            return Err("guardMs exceeds 5000".into());
        }
        if p.guard_url
            .as_deref()
            .is_some_and(|u| super::local_url(u).is_none())
        {
            return Err("guardUrl must be http://127.0.0.1:PORT/PATH on this Mac".into());
        }
        if p.fill_to > max_sims {
            return Err("fillTo exceeds maxSims".into());
        }
        if p.alone_short_minutes > p.alone_max_minutes {
            return Err("aloneShortMinutes exceeds aloneMaxMinutes".into());
        }
        if p.alone_hours.is_some() && p.window_seconds().is_none() {
            return Err("aloneHours must be HH:MM-HH:MM with different ends".into());
        }
        Ok(p)
    }

    pub fn window_seconds(&self) -> Option<u64> {
        fn minutes(t: &str) -> Option<u64> {
            let (h, m) = t.split_once(':')?;
            if h.len() != 2
                || m.len() != 2
                || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let h = h.parse::<u64>().ok()?;
            let m = m.parse::<u64>().ok()?;
            (h < 24 && m < 60).then_some(h * 60 + m)
        }
        let (start, end) = self.alone_hours.as_ref()?.split_once('-')?;
        let length = (minutes(end)? + 1440 - minutes(start)?) % 1440;
        (length > 0).then_some(length * 60)
    }
}
