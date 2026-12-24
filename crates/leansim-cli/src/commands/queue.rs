use clap::Parser;
use leansim_apple::queue::{self, Action, Outcome, Queue, cancel, host};
use leansim_core::queue::{self as core, Entry, EntryState, Needs, Verdict};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    os::{
        fd::AsRawFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, Stdio},
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ID: &str = "LEANSIM_QUEUE_ID";

/// Nobody may be reading our messages. eprintln! would abort then, and the job with it.
macro_rules! say {
    ($($words:tt)*) => {{
        let _ = writeln!(io::stderr(), $($words)*);
    }};
}

#[derive(Parser)]
#[command(bin_name = "leansim queue")]
enum Cli {
    /// Wait for capacity, then run a command
    Run {
        #[command(flatten)]
        job: Job,
        #[arg(long, hide = true)]
        worker_id: Option<String>,
    },
    /// Queue a detached command and print its ID and log path
    Submit {
        #[command(flatten)]
        job: Job,
        /// Print the ID and log path as JSON
        #[arg(long)]
        json: bool,
    },
    /// Wait for a renewable grant
    Acquire {
        #[command(flatten)]
        request: Request,
        /// Grant lifetime after acquisition or renewal, e.g. 5m
        #[arg(long, value_parser = duration)]
        ttl: Duration,
    },
    /// Wait at the original position for additional simulators
    Grow {
        id: String,
        /// Number to add
        #[arg(long, value_name = "M", value_parser = clap::value_parser!(u32).range(1..))]
        sims: u32,
        /// Give up waiting after this long, e.g. 10m
        #[arg(long, value_parser = duration)]
        wait: Option<Duration>,
    },
    /// Extend an acquired grant by its original lifetime
    Renew {
        id: String,
        /// Keep only this many simulators. Never adds any
        #[arg(long)]
        sims: Option<u32>,
    },
    /// Give back an acquired grant
    Release { id: String },
    /// Move a waiting job to the front of its own kind (normal, --background or --alone). Stops nothing
    First { id: String },
    /// Remove a waiter or stop a running job
    Cancel { id: String },
    /// Show waiting jobs, grants, host readings and recent exits
    Status {
        /// Print status as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct Job {
    #[command(flatten)]
    request: Request,
    /// Run without other grants or outside simulators. Outside aloneHours, --max-time must fit aloneShortMinutes.
    /// Holds nobody back and starts only once nothing else can, unless --hold is given or it has
    /// waited for aloneWaitMinutes
    #[arg(long, requires = "max_time")]
    alone: bool,
    /// Let an --alone job keep its place in line by holding back new jobs
    #[arg(long, requires = "alone", conflicts_with = "background")]
    hold: bool,
    /// Stop the command after this long, e.g. 1h
    #[arg(long, value_parser = duration)]
    max_time: Option<Duration>,
    /// Program and arguments to run
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

impl Job {
    /// Holding everyone back must be asked for: one forgotten flag would stop the whole Mac.
    fn request(self) -> (Request, bool, Option<Duration>, Vec<OsString>) {
        let mut request = self.request;
        request.background |= self.alone && !self.hold;
        (request, self.alone, self.max_time, self.command)
    }
}

#[derive(clap::Args)]
struct Request {
    /// Label of 1 to 32 lowercase letters, digits or hyphens
    #[arg(long)]
    project: String,
    /// Simulator count, or 0 for work without simulators
    #[arg(long, default_value_t = 1)]
    sims: u32,
    /// Total memory in MB, required for zero simulators
    #[arg(long, value_name = "MB")]
    memory: Option<u64>,
    /// Total disk space in GB, otherwise estimated per simulator
    #[arg(long, value_name = "GB")]
    disk: Option<u64>,
    /// Let normal jobs go first and stay within fillTo
    #[arg(long)]
    background: bool,
    /// Give up waiting after this long, e.g. 10m
    #[arg(long, value_parser = duration)]
    wait: Option<Duration>,
}

fn duration(s: &str) -> std::result::Result<Duration, String> {
    let n = crate::parse_duration(s)?;
    if n <= 0 {
        return Err("expected a positive duration".into());
    }
    Ok(Duration::from_nanos(n as u64))
}

pub fn run(args: &[OsString]) -> Result<u8> {
    if args.get(1).is_some_and(|s| s == "__held") {
        return held(&args[2..]);
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) if !e.use_stderr() => {
            e.print()?;
            return Ok(0);
        }
        Err(e) => {
            return Err(e
                .to_string()
                .trim_start_matches("error: ")
                .trim_end()
                .into());
        }
    };
    cancel::supervise()?;
    let q = Queue::new()?;
    let submit_json = match &cli {
        Cli::Submit { json, .. } => Some(*json),
        _ => None,
    };
    let mut supplied = None;
    let mut grow_from = None;
    let (request, alone, max, ttl, words) = match cli {
        Cli::Run { job, worker_id } => {
            if worker_id.as_deref().is_some_and(|id| !queue::valid_id(id)) {
                return Err("invalid worker ID".into());
            }
            supplied = worker_id;
            let (request, alone, max, words) = job.request();
            (request, alone, max, None, words)
        }
        Cli::Submit { job, .. } => {
            let (request, alone, max, words) = job.request();
            (request, alone, max, None, words)
        }
        Cli::Acquire { request, ttl } => (request, false, None, Some(ttl), vec![]),
        Cli::Grow { id, sims, wait } => {
            let grant = q
                .snapshot()?
                .entries
                .into_iter()
                .find(|e| e.id == id)
                .ok_or("no live queue entry")?;
            let EntryState::Granted { ttl: Some(ttl), .. } = grant.state else {
                return Err("expected a renewable grant".into());
            };
            supplied = Some(id);
            grow_from = Some(grant.needs);
            let request = Request {
                project: grant.project,
                sims,
                memory: None,
                disk: None,
                background: grant.needs.background,
                wait,
            };
            (request, false, None, Some(ttl), vec![])
        }
        other => {
            local_zone();
            match other {
                Cli::Status { json } => status(&q, json)?,
                Cli::First { id } => q.action(&id, Action::First)?,
                Cli::Cancel { id } => q.action(&id, Action::Cancel)?,
                Cli::Renew { id, sims } => q.action(&id, Action::Renew(sims))?,
                Cli::Release { id } => q.action(&id, Action::Release)?,
                _ => unreachable!(),
            }
            return Ok(0);
        }
    };
    let p = q.policy()?;
    if !core::valid_project(&request.project) {
        return Err("--project must match [a-z0-9-]{1,32}".into());
    }
    let count = u64::from(request.sims);
    let needs = Needs {
        sims: request.sims,
        memory_mb: request.memory.unwrap_or(count * u64::from(p.sim_memory_mb)),
        disk_gb: request.disk.unwrap_or(count * u64::from(p.sim_disk_gb)),
        background: request.background,
        alone,
        max_time_seconds: max.map(|v| v.as_secs() + u64::from(v.subsec_nanos() != 0)),
    };
    if needs.memory_mb == 0 {
        return Err("positive --memory required with --sims 0".into());
    }
    if let Ok(id) = std::env::var(ID)
        && let Some(e) = q
            .snapshot()?
            .entries
            .into_iter()
            .find(|e| e.id == id && matches!(e.state, EntryState::Granted { .. }))
    {
        core::check_nested(
            if ttl.is_some() {
                core::Command::Acquire
            } else if submit_json.is_some() {
                core::Command::Submit
            } else {
                core::Command::Run
            },
            needs,
            e.needs,
        )?;
        if max.is_some() {
            return Err("a nested run cannot have its own --max-time".into());
        }
        return exec(&words);
    }
    let owner = queue::owner(std::process::id())?;
    let id = supplied
        .unwrap_or_else(|| format!("{:x}-{:x}-{:x}", owner.start.0, owner.start.1, owner.pid));
    let entry = |held| Entry {
        id: id.clone(),
        project: request.project,
        needs,
        seq: 0,
        queued_at: 0,
        heartbeat_at: 0,
        next_since: None,
        grow: None,
        state: EntryState::Waiting {
            owner: Some(owner),
            child: held,
        },
        waited: Default::default(),
        reason: None,
    };
    if let Some(json) = submit_json {
        if let Some(msg) = needs.too_big(&p) {
            q.refuse_submit(entry(None))?;
            say!("leansim: {msg}");
            return Ok(65);
        }
        return submit(&q, &id, &args[2..], json);
    }
    let mut child = if ttl.is_none() {
        Some(spawn(&words, &id)?)
    } else {
        None
    };
    local_zone();
    let mut enrolled = false;
    let mut waiting = None;
    let result = (|| -> Result<u8> {
        let held = child
            .as_ref()
            .map(|(c, _)| queue::owner(c.id()))
            .transpose()?;
        let mut entry = Some(entry(held));
        let deadline = request.wait.map(|d| host::awake() + d);
        loop {
            if let Some((c, _)) = &child
                && queue::has_exited(c)?
            {
                return Err("held job ended".into());
            }
            match q.poll(&id, entry.take(), ttl, deadline, grow_from)? {
                Outcome::Exit(code) => {
                    if code == 75 {
                        say!("leansim: gave up waiting: {}", waiting.unwrap_or("no time"));
                    }
                    return Ok(code);
                }
                Outcome::TooBig(msg) => {
                    say!("leansim: {msg}");
                    return Ok(65);
                }
                Outcome::Wait(reason) => {
                    if waiting.replace(reason.words()).is_none() {
                        say!("leansim: waiting: {}", reason.words());
                    }
                    enrolled = true;
                    let delay = if q.testing {
                        Duration::from_millis(30)
                    } else {
                        Duration::from_secs(5)
                    };
                    cancel::pause(
                        deadline.map_or(delay, |t| delay.min(t.saturating_sub(host::awake()))),
                    )?;
                }
                Outcome::Start => {
                    enrolled = true;
                    break;
                }
            }
        }
        cancel::check_cancelled()?;
        let Some((c, pipe)) = &mut child else {
            writeln!(io::stdout(), "{id}")?;
            return Ok(0);
        };
        let start = host::awake();
        pipe.write_all(&[1])?;
        let mut family = host::Family::new(c.id() as i32).ok();
        let code = monitor(&q, &id, c, start, max, &mut family);
        if let Err(e) = cancel::cleanup(|| {
            let processes = family.map_or(Ok(vec![]), host::Family::left);
            let error = processes.as_ref().err().map(ToString::to_string);
            q.note_left(&id, processes.unwrap_or_default())?;
            error.map_or(Ok(()), |e| Err(io::Error::other(e)))
        }) {
            say!("leansim: what the job leaves running: {e}")
        }
        child = None;
        if let Err(e) = cancel::cleanup(|| q.action(&id, Action::Finish(code))) {
            say!("leansim: release: {e}")
        }
        Ok(code)
    })();
    if let Some((mut c, writer)) = child {
        let _ = c.kill();
        drop(writer);
        let _ = c.wait();
    }
    if result.is_err() {
        let interrupted = cancel::check_interrupted().is_err();
        if enrolled {
            let action = if grow_from.is_some() {
                Action::StopGrow { interrupted }
            } else if interrupted {
                Action::Interrupt
            } else {
                Action::Abort
            };
            let _ = cancel::cleanup(|| q.action(&id, action));
        }
        if interrupted {
            return Ok(130);
        }
    }
    result
}

fn submit(q: &Queue, id: &str, args: &[OsString], json: bool) -> Result<u8> {
    let (log, path) = q.log(id)?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["queue", "run", "--worker-id", id])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    let mut options = true;
    for arg in args {
        options &= arg != "--";
        if !options || arg != "--json" {
            cmd.arg(arg);
        }
    }
    // Inventory inherited descriptors before fork. Command's exec-error pipe must stay open until exec.
    let mut fds = vec![];
    for entry in std::fs::read_dir("/dev/fd")? {
        if let Ok(fd @ 3..) = entry?.file_name().to_string_lossy().parse::<i32>() {
            fds.push(fd);
        }
    }
    // SAFETY: only async-signal-safe calls on the child's own descriptors and session.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for &fd in &fds {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                    let e = io::Error::last_os_error();
                    if e.raw_os_error() != Some(libc::EBADF) {
                        return Err(e);
                    }
                }
            }
            Ok(())
        });
    }
    cancel::check_interrupted()?;
    let mut worker = cmd.spawn()?;
    let result = (|| -> Result<u8> {
        loop {
            cancel::check_interrupted()?;
            let ended = worker.try_wait()?;
            let state = q.snapshot()?;
            if state.entries.iter().any(|e| e.id == id) || state.finished.iter().any(|f| f.id == id)
            {
                if json {
                    super::print_json(&serde_json::json!({"id":id,"log":path}))?;
                } else {
                    writeln!(io::stdout(), "{id} {}", path.display())?;
                }
                return Ok(0);
            }
            if let Some(status) = ended {
                say!("the job ended before it was queued, see {}", path.display());
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
                    .max(1) as u8);
            }
            cancel::pause(Duration::from_millis(20))?;
        }
    })();
    if result.is_ok() {
        return result;
    }
    if matches!(worker.try_wait(), Ok(None)) {
        // SAFETY: this child is still unreaped. Let run stop its own job group.
        unsafe {
            libc::kill(worker.id() as i32, libc::SIGTERM);
        }
        let _ = worker.wait();
    }
    if cancel::check_interrupted().is_err() {
        return Ok(130);
    }
    result
}

fn local_zone() {
    // SAFETY: this CLI is single threaded. The held child already inherited TZ.
    unsafe {
        std::env::remove_var("TZ");
        libc::tzset();
    }
}

fn spawn(words: &[OsString], id: &str) -> io::Result<(Child, io::PipeWriter)> {
    let (reader, writer) = io::pipe()?;
    let fd = reader.as_raw_fd();
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["queue", "__held"])
        .arg(fd.to_string())
        .args(words)
        .process_group(0)
        .env(ID, id);
    if io::stdin().is_terminal() {
        cmd.stdin(Stdio::null());
    }
    // SAFETY: only async-signal-safe fcntl in the child. The writer stays CLOEXEC.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((cmd.spawn()?, writer))
}

fn held(args: &[OsString]) -> Result<u8> {
    let (number, words) = args.split_first().ok_or("missing pipe")?;
    let fd: i32 = number.to_str().ok_or("invalid pipe")?.parse()?;
    let mut byte = 0u8;
    // SAFETY: the kernel validates fd. Read into one writable byte.
    unsafe {
        if fd < 3 || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err("invalid pipe".into());
        }
        if libc::read(fd, (&mut byte as *mut u8).cast(), 1) != 1 {
            return Ok(1);
        }
    }
    exec(words)
}

fn exec(words: &[OsString]) -> Result<u8> {
    let (program, args) = words.split_first().ok_or("missing command")?;
    let e = Command::new(program).args(args).exec();
    say!("leansim: cannot start command: {e}");
    Ok(if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

fn signal(c: &Child, sig: i32) {
    // SAFETY: only the group created for this unreaped child.
    unsafe {
        libc::kill(-(c.id() as i32), sig);
    }
}

fn monitor(
    q: &Queue,
    id: &str,
    c: &mut Child,
    start: Duration,
    max: Option<Duration>,
    family: &mut Option<host::Family>,
) -> u8 {
    let mut check = start;
    let mut stop = None;
    let mut code = None;
    loop {
        let now = host::awake();
        let pending = cancel::take_signals();
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if pending & (1 << sig) != 0 {
                signal(c, sig);
                stop.get_or_insert(now);
            }
        }
        match queue::has_exited(c) {
            Ok(true) if stop.is_none() || !host::has_members(c.id() as i32) => break,
            Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                signal(c, libc::SIGKILL);
                break;
            }
            _ => (),
        }
        if let Some(at) = stop {
            if now - at >= Duration::from_secs(10) {
                signal(c, libc::SIGKILL);
                break;
            }
        } else {
            if max.is_some_and(|limit| now - start >= limit) {
                code = Some(124)
            } else if now >= check {
                check = now
                    + if q.testing {
                        Duration::from_millis(30)
                    } else {
                        Duration::from_secs(2)
                    };
                if let Some(f) = family {
                    let _ = f.watch();
                }
                if let Ok(s) = q.snapshot()
                    && s.entries.iter().any(|e| {
                        e.id == id
                            && matches!(
                                e.state,
                                EntryState::Granted {
                                    cancelled: true,
                                    ..
                                }
                            )
                    })
                {
                    code = Some(130)
                }
            }
            if code.is_some() {
                signal(c, libc::SIGTERM);
                stop = Some(now)
            }
        }
        std::thread::sleep(Duration::from_millis(if q.testing { 5 } else { 50 }));
    }
    let status = c.wait();
    code.unwrap_or_else(|| {
        status.map_or(1, |s| {
            s.code()
                .unwrap_or_else(|| 128 + s.signal().unwrap_or_default()) as u8
        })
    })
}

fn status(q: &Queue, json: bool) -> Result<()> {
    let queue::Status {
        state: s,
        decision: d,
        host: h,
        outside,
        measured,
        metrics_error,
        guard_gave_up,
        at_warning,
        left,
    } = q.status()?;
    let now = host::awake();
    let mut out = vec![];
    let mut waiting = vec![];
    let mut grants = vec![];
    for e in s.entries.into_iter().flat_map(|e| {
        let extra = e.grow.as_ref().map(|g| Entry {
            needs: g.needs,
            state: EntryState::Waiting {
                owner: Some(g.owner.clone()),
                child: None,
            },
            ..e.clone()
        });
        std::iter::once(e).chain(extra)
    }) {
        let n = e.needs;
        let waited = now.as_secs().saturating_sub(e.queued_at);
        let mut description = format!(
            "{} {}  {} sims, {} MB, {} GB{}{}",
            e.id,
            e.project,
            n.sims,
            n.memory_mb,
            n.disk_gb,
            if n.background { " background" } else { "" },
            if n.alone { " alone" } else { "" }
        );
        match e.state {
            EntryState::Waiting { .. } => {
                let reason = match &d.verdicts[&e.id] {
                    Verdict::Start => "ready",
                    Verdict::TooBig(m) => m.as_str(),
                    Verdict::Wait(r) => r.words(),
                };
                let verdict = match &d.verdicts[&e.id] {
                    Verdict::Start => serde_json::json!("start"),
                    Verdict::TooBig(_) => serde_json::json!("too_big"),
                    Verdict::Wait(r) => serde_json::json!(r),
                };
                let mut row = serde_json::json!({"id":e.id,"project":e.project,"needs":n,"waitedSeconds":waited,"verdict":verdict,"reason":reason});
                if e.grow.is_some() {
                    row["grow"] = serde_json::json!(true);
                    description.push_str(" (growth)");
                }
                waiting.push(row);
                if !json {
                    writeln!(out, "Waiting {description}  {waited}s  {reason}")?;
                }
            }
            EntryState::Granted {
                at,
                expires_at,
                cancelled,
                child,
                ..
            } => {
                let elapsed = now.as_secs().saturating_sub(at);
                let left = expires_at
                    .map(|end| end.saturating_sub(now).as_secs())
                    .or_else(|| n.max_time_seconds.map(|t| t.saturating_sub(elapsed)));
                let empty = d.empty.get(&e.seq).copied().unwrap_or_default();
                grants.push(serde_json::json!({"id":e.id,"project":e.project,"needs":n,"elapsedSeconds":elapsed,"leftSeconds":left,"cancelled":cancelled,"emptySims":empty,"lent":d.lent==Some(e.seq),"usesMb":d.uses.get(&e.seq),"pid":child.map(|c|c.pid)}));
                if !json {
                    writeln!(
                        out,
                        "Granted {description}  {elapsed}s elapsed{}{}{}",
                        left.map_or(String::new(), |t| format!("  {t}s left")),
                        if cancelled { " cancelling" } else { "" },
                        match empty {
                            0 => String::new(),
                            n if n == e.needs.sims => "  no simulator running".into(),
                            n => format!("  {n} places empty"),
                        } + if d.lent == Some(e.seq) {
                            ", one lent"
                        } else {
                            ""
                        } + &d.uses.get(&e.seq).map_or(String::new(), |mb| {
                            format!("  asked for {} MB, uses {mb} MB", n.memory_mb)
                        })
                    )?;
                }
            }
        }
    }
    let (h, error) = match h {
        Ok(h) => (Some(h), None),
        Err(e) => (None, Some(e.to_string())),
    };
    let pressure = h.as_ref().map(|h| h.pressure);
    let disk = h.as_ref().map(|h| h.free_disk_mb);
    if json {
        out = super::json_bytes(
            &serde_json::json!({"waiting":waiting,"grants":grants,"finished":s.finished,"left":left,"outside":outside,"booted":h.map(|h|h.booted),"measuredMb":measured,"pressure":pressure,"freeDiskMb":disk,"hostError":error,"metricsError":metrics_error,"guardGaveUp":guard_gave_up,"atWarning":at_warning.map(|r|r.map_or_else(|no|serde_json::json!(no),|()|serde_json::json!("ok")))}),
        )?;
    } else {
        if let Some(h) = h {
            writeln!(
                out,
                "{} booted, {} outside, {} MB measured, pressure {}, {} MB free disk",
                h.booted.len(),
                outside.unwrap(),
                measured.map_or("unknown".into(), |m| m.to_string()),
                h.pressure,
                h.free_disk_mb
            )?;
        } else {
            writeln!(out, "Nothing can start: {}", error.unwrap_or_default())?;
        }
        if pressure == Some(2)
            && let Some(allowed) = at_warning
        {
            let why = allowed.map_or_else(|no| no.words(), |()| "yes, one at a time");
            writeln!(out, "Simulators may start at this memory warning: {why}")?;
        }
        if guard_gave_up {
            writeln!(
                out,
                "The guarded service has been down too long; jobs start all the same"
            )?;
        }
        if let Some(e) = metrics_error {
            writeln!(out, "Metrics: {e}")?;
        }
        for l in &left {
            let sims = match l.simulators.len() {
                0 => None,
                1 => Some("a simulator".into()),
                n => Some(format!("{n} simulators")),
            };
            let shown = l.processes.iter().take(3);
            let more = l.processes.len().saturating_sub(3);
            let parts: Vec<_> = sims
                .into_iter()
                .chain(shown.map(|p| format!("{} ({}, {} MB)", p.name, p.pid, p.memory_mb)))
                .chain((more > 0).then(|| format!("{more} more")))
                .collect();
            writeln!(
                out,
                "Left running by {} {}: {}, {} MB",
                l.id,
                l.project,
                parts.join(", "),
                l.memory_mb
            )?;
        }
        for f in s.finished {
            writeln!(out, "Finished {} {}  exit {}", f.id, f.project, f.exit_code)?;
        }
    }
    match io::stdout().write_all(&out) {
        // Whoever read it, such as `head`, has seen enough.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => Ok(written?),
    }
}
