use super::{CliResult, Context, print_json};
use super::{human_bytes, truncate};
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use leansim_apple::{
    Device,
    measure::{self, Measurement, Process, Sampler, Snapshot, disk_bytes},
    simctl::{check_cancelled, stop_workers},
};
use ratatui::{
    Terminal, backend::CrosstermBackend, style::Stylize, text::Line, widgets::Paragraph,
};
use serde::{Serialize, Serializer};
use std::{
    cmp::Ordering,
    collections::HashMap,
    io::{self, IsTerminal},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(clap::Subcommand)]
pub enum MeasureCommand {
    /// Report a booted simulator's memory footprint
    Measure {
        #[arg(value_name = "UDID")]
        args: Vec<String>,
        #[arg(long,require_equals=true,num_args=0..=1,value_parser=super::boolean)]
        json: bool,
    },
    /// Monitor booted simulators or inspect a simulator's processes
    Top {
        #[arg(value_name = "UDID")]
        args: Vec<String>,
        #[arg(long,require_equals=true,num_args=0..=1,value_parser=super::boolean)]
        json: bool,
    },
}

pub fn run(command: MeasureCommand, ctx: &Context) -> CliResult {
    match command {
        MeasureCommand::Measure { args, json } => {
            let id = super::one(&args)?;
            let m = measure::measure(&ctx.sets, &ctx.simctl, id)?;
            check_cancelled()?;
            if json {
                return print_json(&m);
            }
            println!(
                "{id}: {} processes, {} memory footprint (phys_footprint)",
                m.processes,
                human_bytes(m.bytes)
            );
            eprint!("{}", warning(&m));
        }
        MeasureCommand::Top { args, json } => {
            if args.len() > 1 {
                return Err("top takes at most one simulator UDID".into());
            }
            let id = args.first().map(String::as_str).unwrap_or_default();
            if !json && io::stdout().is_terminal() {
                ctx.simctl.ensure_available()?;
                return live(ctx, id);
            }
            if id.is_empty() {
                let (fleet, _) = refresh(ctx, &mut Sampler::default(), json, "");
                check_cancelled()?;
                let fleet = fleet?;
                if json {
                    return print_json(&fleet);
                }
                print!("{}", static_fleet(&fleet));
            } else {
                let processes = measure::measure_processes(&ctx.sets, &ctx.simctl, id)?;
                let name = device_name(ctx, id);
                check_cancelled()?;
                if json {
                    return print_json(&TopProcesses {
                        udid: id,
                        name: &name,
                        total_bytes: measure::total(&processes).bytes,
                        processes: &processes,
                    });
                }
                println!("{} — daemons by RAM", title(&name, id));
                println!("{:>8} {:>6}  COMMAND", "RAM", "CPU");
                for p in &processes {
                    check_cancelled()?;
                    println!("{}", process_line(p));
                }
            }
        }
    }
    Ok(())
}

fn device_name(ctx: &Context, id: &str) -> String {
    ctx.sets
        .find(&ctx.simctl, id)
        .map(|d| d.name)
        .unwrap_or_default()
}

fn warning(m: &Measurement) -> String {
    if m.dyld_cache_missing {
        super::dyld_warning(&m.runtime_id)
    } else if m.shared_cache_unshared {
        "warning: this simulator's processes do not share the dyld cache (__DATA_CONST); memory is ~4x higher than normal. If you just built the dyld cache, reboot the simulator. Otherwise this is a host macOS issue, not slimming: https://github.com/MobAI-App/simslim/issues/73\n".into()
    } else {
        String::new()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TopProcesses<'a> {
    udid: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    name: &'a str,
    processes: &'a [Process],
    total_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    #[serde(flatten)]
    device: Device,
    #[serde(skip_serializing_if = "Option::is_none")]
    managed_disabled: Option<usize>,
    managed_total: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    status_error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<Measurement>,
    #[serde(skip_serializing_if = "String::is_empty")]
    memory_error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_bytes: Option<u64>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Fleet {
    #[serde(serialize_with = "nullable_rows")]
    sims: Vec<Row>,
    total_bytes: u64,
}

fn nullable_rows<S: Serializer>(rows: &[Row], s: S) -> Result<S::Ok, S::Error> {
    (!rows.is_empty()).then_some(rows).serialize(s)
}

// A read-only directory walk may outlast SIGINT (a stuck mount). Only the
// launchctl workers must be joined before exiting, so they can reap their
// children; the walk runs detached and is abandoned on Ctrl-C.
fn read_disk(device: &Device) -> Option<u64> {
    check_cancelled().ok()?;
    let device = device.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(disk_bytes(&device));
    });
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(bytes) => return bytes,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => check_cancelled().ok()?,
        }
    }
}

fn refresh(
    ctx: &Context,
    sampler: &mut Sampler,
    disk: bool,
    drill: &str,
) -> (leansim_apple::Result<Fleet>, Snapshot) {
    let listing = ctx.sets.list(&ctx.simctl);
    if let Err(e) = check_cancelled() {
        return (Err(e.into()), Snapshot::new());
    }
    let mut ids: Vec<_> = listing
        .iter()
        .flatten()
        .filter(|d| d.is_booted())
        .map(|d| d.udid.as_str())
        .collect();
    if !drill.is_empty() && !ids.contains(&drill) {
        ids.push(drill);
    }
    let snapshot = sampler.sample(&ctx.sets, &ctx.simctl, &ids);
    let fleet =
        listing.and_then(|devices| refresh_fleet(devices, &snapshot, disk, |d| ctx.counts(d)));
    (fleet, snapshot)
}

fn refresh_fleet(
    devices: Vec<Device>,
    snapshot: &Snapshot,
    disk: bool,
    counts: impl Fn(&Device) -> leansim_apple::Result<(usize, usize)> + Sync,
) -> leansim_apple::Result<Fleet> {
    check_cancelled()?;
    let mut sims: Vec<_> = devices
        .into_iter()
        .filter(Device::is_booted)
        .map(|d| {
            let data = snapshot.get(&d.udid);
            Row::new(d, data)
        })
        .collect();

    // Claim rows in place so ties keep listing order regardless of worker speed.
    let workers = sims.len().min(8);
    let pending = Mutex::new(sims.iter_mut());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while check_cancelled().is_ok() {
                    let Some(row) = pending.lock().unwrap().next() else {
                        break;
                    };
                    row.set_status(counts(&row.device));
                    if disk {
                        row.disk_bytes = read_disk(&row.device);
                    }
                }
            });
        }
    });
    check_cancelled()?;
    let total_bytes = sims
        .iter()
        .filter_map(|s| s.memory.as_ref())
        .map(|m| m.bytes)
        .sum();
    sims.sort_by_key(|s| std::cmp::Reverse(s.memory.as_ref().map(|m| m.bytes)));
    Ok(Fleet { sims, total_bytes })
}

impl Row {
    fn new(device: Device, data: Option<&leansim_apple::Result<Vec<Process>>>) -> Self {
        let (memory, memory_error) = match data {
            Some(Ok(rows)) => (Some(measure::total(rows)), String::new()),
            Some(Err(e)) => (None, e.to_string()),
            None => (None, String::new()),
        };
        Self {
            device,
            managed_disabled: None,
            managed_total: 0,
            status_error: String::new(),
            memory,
            memory_error,
            disk_bytes: None,
        }
    }

    fn set_status(&mut self, status: leansim_apple::Result<(usize, usize)>) {
        match status {
            Ok((n, total)) => {
                self.managed_disabled = Some(n);
                self.managed_total = total;
            }
            Err(e) => self.status_error = e.to_string(),
        }
    }
    fn state(&self) -> &'static str {
        match self.managed_disabled {
            None => "?",
            _ if !self.status_error.is_empty() => "?",
            Some(n) if n == self.managed_total => "slim",
            Some(0) => "stock",
            Some(_) => "part",
        }
    }

    fn os(&self) -> String {
        let d = &self.device;
        if d.os_version.is_empty() {
            return "?".into();
        }
        truncate(&format!("{} {}", d.platform.as_str(), d.os_version), 14)
    }

    fn line(&self, width: usize) -> String {
        let d = &self.device;
        let name = truncate(&format!("{} · {}", d.name, short(&d.udid)), width);
        let (count, cpu, ram) = match &self.memory {
            Some(m) => (
                m.processes.to_string(),
                format!("{:.0}%", m.cpu),
                fmt_bytes(m.bytes),
            ),
            None => (
                "—".into(),
                "—".into(),
                if self.memory_error.is_empty() {
                    "—"
                } else {
                    "err"
                }
                .into(),
            ),
        };
        format!(
            "{name:<width$} {:<14} {:<6} {count:>5} {cpu:>6} {ram:>8}",
            self.os(),
            self.state()
        )
    }
}

fn fmt_bytes(b: u64) -> String {
    if b < 1024 {
        return format!("{b}B");
    }
    let exp = b.ilog2() / 10;
    format!(
        "{:.1}{}",
        b as f64 / (1u64 << (10 * exp)) as f64,
        b" KMGTPE"[exp as usize] as char
    )
}

fn short(id: &str) -> &str {
    &id[..id.floor_char_boundary(8)]
}
fn title<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name.is_empty() { short(id) } else { name }
}
fn process_line(p: &Process) -> String {
    format!("{:>8} {:>5.1}%  {}", fmt_bytes(p.bytes), p.cpu, p.command)
}
fn summary(f: &Fleet) -> String {
    format!(
        "{} booted · total {}",
        f.sims.len(),
        fmt_bytes(f.total_bytes)
    )
}
fn static_fleet(f: &Fleet) -> String {
    let mut s = format!(
        "{:<30} {:<14} {:<6} {:>5} {:>6} {:>8}\n",
        "SIMULATOR", "OS", "STATE", "PROC", "CPU", "RAM"
    );
    for row in &f.sims {
        s.push_str(&row.line(30));
        s.push('\n');
    }
    s + &summary(f) + "\n"
}

fn os_cmp(a: &str, b: &str) -> Ordering {
    a.split('.')
        .zip(b.split('.'))
        .map(|(x, y)| match (x.parse::<i64>(), y.parse::<i64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => x.cmp(y),
        })
        .find(|o| !o.is_eq())
        .unwrap_or_else(|| a.split('.').count().cmp(&b.split('.').count()))
}

struct Model {
    fleet: Fleet,
    snapshot: Snapshot,
    disk: HashMap<String, u64>,
    loaded: bool,
    error: Option<String>,
    cursor: usize,
    anchor: Option<String>,
    drill: String,
    name: String,
    scroll: usize,
    sort: char,
    descending: bool,
}

impl Model {
    fn new(id: &str) -> Self {
        Self {
            fleet: Fleet::default(),
            snapshot: Snapshot::new(),
            disk: HashMap::new(),
            loaded: false,
            error: None,
            cursor: 0,
            anchor: None,
            drill: id.into(),
            name: String::new(),
            scroll: 0,
            sort: 'm',
            descending: true,
        }
    }

    fn update(&mut self, fleet: leansim_apple::Result<Fleet>, snapshot: Snapshot) {
        self.snapshot = snapshot;
        match fleet {
            Ok(f) => {
                self.loaded = true;
                self.error = None;
                self.fleet = f;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        let order = |o: Ordering| if self.descending { o.reverse() } else { o };
        self.fleet.sims.sort_by(|a, b| {
            let (x, y) = (&a.device, &b.device);
            let (am, bm) = (a.memory.as_ref(), b.memory.as_ref());
            order(match self.sort {
                'c' => am
                    .map(|m| m.cpu)
                    .unwrap_or(-1.)
                    .total_cmp(&bm.map(|m| m.cpu).unwrap_or(-1.)),
                'p' => am.map(|m| m.processes).cmp(&bm.map(|m| m.processes)),
                'd' => self
                    .disk
                    .get(&x.udid)
                    .unwrap_or(&0)
                    .cmp(self.disk.get(&y.udid).unwrap_or(&0)),
                'n' => x.name.cmp(&y.name),
                's' => a.managed_disabled.cmp(&b.managed_disabled),
                'o' => x
                    .platform
                    .as_str()
                    .cmp(y.platform.as_str())
                    .then_with(|| os_cmp(&x.os_version, &y.os_version)),
                _ => am.map(|m| m.bytes).cmp(&bm.map(|m| m.bytes)),
            })
        });
        let sims = &self.fleet.sims;
        if let Some(i) = sims
            .iter()
            .position(|s| Some(&s.device.udid) == self.anchor.as_ref())
        {
            self.cursor = i;
        } else {
            self.anchor = None;
            self.cursor = self.cursor.min(sims.len().saturating_sub(1));
        }
        if let Some(Ok(rows)) = self.snapshot.get_mut(&self.drill) {
            rows.sort_by(|a, b| {
                order(match self.sort {
                    'c' => a.cpu.total_cmp(&b.cpu),
                    'n' => a.command.cmp(&b.command),
                    _ => a.bytes.cmp(&b.bytes),
                })
            });
            self.scroll = self.scroll.min(rows.len().saturating_sub(1));
        }
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        use KeyCode::*;
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return key.code == Char('c');
        }
        let fleet = self.drill.is_empty();
        match key.code {
            Char('q') => return true,
            Up | Down | Char('k' | 'j') => {
                let delta = if matches!(key.code, Up | Char('k')) {
                    -1
                } else {
                    1
                };
                if fleet {
                    let i = self.cursor.saturating_add_signed(delta);
                    if i != self.cursor
                        && let Some(row) = self.fleet.sims.get(i)
                    {
                        self.cursor = i;
                        self.anchor = Some(row.device.udid.clone());
                    }
                } else if let Some(Ok(rows)) = self.snapshot.get(&self.drill) {
                    self.scroll = self
                        .scroll
                        .saturating_add_signed(delta)
                        .min(rows.len().saturating_sub(1));
                }
            }
            Enter | Right | Char('l') if fleet => {
                if let Some(row) = self.fleet.sims.get(self.cursor) {
                    self.drill = row.device.udid.clone();
                    self.name = row.device.name.clone();
                    self.scroll = 0;
                    self.sort_rows();
                }
            }
            Esc | Left | Char('h') if !fleet => self.drill.clear(),
            Char(c) if "mcn".contains(c) || fleet && "ospd".contains(c) => {
                self.descending = c != self.sort || !self.descending;
                self.sort = c;
                self.sort_rows();
            }
            _ => {}
        }
        false
    }

    fn header(&self, name: &str, col: char) -> String {
        let arrow = if col != self.sort {
            ""
        } else if self.descending {
            "▼"
        } else {
            "▲"
        };
        format!("{name}{arrow}")
    }

    fn view(&self, width: usize, height: usize) -> Vec<Line<'static>> {
        if !self.drill.is_empty() {
            return self.drill_view(height);
        }
        let w = if width == 0 {
            30
        } else {
            width.saturating_sub(53).clamp(16, 60)
        };
        let header = format!(
            "{:<w$} {:<14} {:<6} {:>5} {:>6} {:>8} {:>8}",
            self.header("SIMULATOR", 'n'),
            self.header("OS", 'o'),
            self.header("STATE", 's'),
            self.header("PROC", 'p'),
            self.header("CPU", 'c'),
            self.header("RAM", 'm'),
            self.header("DISK", 'd')
        );
        let mut lines = vec![Line::from(header).bold()];
        if !self.loaded {
            lines.push(
                Line::from(
                    self.error
                        .clone()
                        .unwrap_or_else(|| "Loading booted simulators…".into()),
                )
                .dim(),
            );
            return lines;
        }
        if self.fleet.sims.is_empty() {
            lines.push(
                Line::from("No booted simulators. Boot one with `leansim boot <udid>`.").dim(),
            );
        }
        let rows = height
            .saturating_sub(3 + usize::from(self.error.is_some()))
            .max(1);
        let start = (self.cursor + 1).saturating_sub(rows);
        for (i, row) in self.fleet.sims.iter().enumerate().skip(start).take(rows) {
            let disk = self
                .disk
                .get(&row.device.udid)
                .map(|&b| fmt_bytes(b))
                .unwrap_or_else(|| "…".into());
            let line = Line::from(format!("{} {disk:>8}", row.line(w)));
            lines.push(if i == self.cursor {
                line.reversed()
            } else {
                line
            });
        }
        lines.push(Line::from("─".repeat(w + 53)).dim());
        lines.push(
            Line::from(format!(
                "{} · ↑↓ select · ↵ open · sort n·o·s·p·c·m·d · q quit",
                summary(&self.fleet)
            ))
            .dim(),
        );
        if let Some(e) = &self.error {
            lines.push(Line::from(format!("refresh error: {e}")).dim());
        }
        lines
    }

    fn drill_view(&self, height: usize) -> Vec<Line<'static>> {
        let label = match self.sort {
            'c' => "CPU",
            'n' => "command",
            _ => "RAM",
        };
        let mut lines = vec![
            Line::from(format!(
                "{} — daemons by {label}",
                title(&self.name, &self.drill)
            ))
            .bold(),
            Line::default(),
        ];
        let procs = match self.snapshot.get(&self.drill) {
            Some(Ok(rows)) if !rows.is_empty() => rows,
            result => {
                let msg = match result {
                    Some(Err(e)) => e.to_string(),
                    _ => "measuring…".into(),
                };
                lines.extend([
                    Line::from(msg).dim(),
                    Line::default(),
                    Line::from("esc back · q quit").dim(),
                ]);
                return lines;
            }
        };
        lines.push(
            Line::from(format!(
                "{:>8} {:>6}  {}",
                self.header("RAM", 'm'),
                self.header("CPU", 'c'),
                self.header("COMMAND", 'n')
            ))
            .bold(),
        );
        let rows = if height == 0 {
            20
        } else {
            height.saturating_sub(5).max(1)
        };
        let start = self.scroll.min(procs.len().saturating_sub(rows));
        let end = (start + rows).min(procs.len());
        lines.extend(
            procs[start..end]
                .iter()
                .map(|p| Line::from(process_line(p))),
        );
        lines.push(
            Line::from(format!(
                "{}–{end} of {} · ↑↓ scroll · sort m·c·n · esc back · q quit",
                start + 1,
                procs.len()
            ))
            .dim(),
        );
        lines
    }
}

extern "C" fn stop(_: libc::c_int) {
    stop_workers();
}

struct Screen {
    refresh: Option<thread::JoinHandle<()>>,
}

fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
        if let Some(worker) = self.refresh.take() {
            stop_workers();
            let _ = worker.join();
        }
    }
}

fn live(ctx: &Context, id: &str) -> CliResult {
    let mut model = Model::new(id);
    if !id.is_empty() {
        model.name = device_name(ctx, id);
    }
    // Drop handles early returns, but panic=abort never unwinds.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    for sig in [libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: stop has the signal handler ABI and only sets a lock-free flag.
        if unsafe { libc::signal(sig, stop as *const () as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error().into());
        }
    }
    check_cancelled()?;
    let mut screen = Screen { refresh: None };
    terminal::enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut next = Instant::now();
    let mut sampler = Some(Sampler::default());
    let mut disk_at = None;
    let mut disk_busy = false;
    let (tx, rx) = mpsc::channel();
    let (disk_tx, disk_rx) = mpsc::channel::<Vec<(String, u64)>>();
    let mut dirty = true;
    while check_cancelled().is_ok() {
        if Instant::now() >= next
            && let Some(mut taken) = sampler.take()
        {
            next = Instant::now() + Duration::from_secs(2);
            let mut ctx = ctx.clone();
            ctx.simctl = ctx.simctl.bounded(ctx.boot_timeout);
            let drill = model.drill.clone();
            let tx = tx.clone();
            screen.refresh = Some(thread::spawn(move || {
                let (fleet, rows) = refresh(&ctx, &mut taken, false, &drill);
                let _ = tx.send((taken, fleet, rows));
            }));
        }
        if let Ok(disk) = disk_rx.try_recv() {
            model.disk.extend(disk);
            disk_busy = false;
            disk_at = Some(Instant::now());
            if model.sort == 'd' {
                model.sort_rows();
            }
            dirty = true;
        }
        if let Ok((taken, fleet, rows)) = rx.try_recv() {
            sampler = Some(taken);
            model.update(fleet, rows);
            dirty = true;
            if !disk_busy {
                let expired = disk_at.is_some_and(|t| t.elapsed() > Duration::from_secs(30));
                let missing: Vec<_> = model
                    .fleet
                    .sims
                    .iter()
                    .map(|s| &s.device)
                    .filter(|d| expired || !model.disk.contains_key(&d.udid))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    disk_busy = true;
                    let tx = disk_tx.clone();
                    thread::spawn(move || {
                        let results = missing
                            .into_iter()
                            .filter_map(|d| disk_bytes(&d).map(|b| (d.udid, b)))
                            .collect();
                        let _ = tx.send(results);
                    });
                }
            }
        }
        if dirty {
            term.draw(|frame| {
                let area = frame.area();
                frame.render_widget(
                    Paragraph::new(model.view(area.width as usize, area.height as usize)),
                    area,
                );
            })?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if model.key(key) => break,
                Event::Key(_) | Event::Resize(..) => dirty = true,
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
