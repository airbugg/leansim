use super::{
    Count, Directory, Down, Memory, Prepared, Pressure, Reset, Runtime, STOP, StopFailure, Up,
    Verified, WAIT, admission, profile, proof, settle, template,
};
use crate::{
    Avd, Instance, Journal, SlimAction, SlimOptions, adb, launch, running,
    slim::{self, PreparedMarker},
};
use leansim_host::cancel;
use std::{
    cell::Cell,
    io,
    net::SocketAddr,
    process::Child,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy)]
enum Mode<'a> {
    Cold,
    Verify,
    Member,
    Reset(&'a Instance, u16, u64),
}

struct Run<'a, R> {
    host: &'a mut R,
    dir: &'a Directory,
    avd: &'a Avd,
    addr: SocketAddr,
    step: &'a Cell<&'static str>,
}

struct Live {
    inst: Instance,
    ready_seconds: f64,
    loaded: bool,
}

impl<R: Runtime> Run<'_, R> {
    fn ports(&self, requested: Option<u16>, writable: bool) -> io::Result<u16> {
        let avds = self.host.paths().discover()?;
        let current = launch::named(&avds, &self.avd.name)?;
        self.dir.verify(current)?;
        if current.path != self.avd.path || current.config != self.avd.config {
            return Err(io::Error::other("AVD changed before launch"));
        }
        proof::require_read_only(self.host, &avds, current)?;
        let in_use = avds
            .iter()
            .any(|a| a.path == current.path && !a.running.is_empty());
        if writable && in_use {
            return Err(io::Error::other("prepare requires a stopped AVD"));
        }
        // The launcher deletes snapshot.trace at start. A running instance
        // without one is still loading, and its trace would pass our proof.
        if in_use && template::trace(self.dir)?.is_none() {
            return Err(io::Error::other(
                "another instance of this AVD is still loading its snapshot \
                 (no snapshot.trace yet), wait for it to finish and retry",
            ));
        }
        launch::choose_port(&avds, requested, |p| self.host.bind(p))
    }

    fn launch<T>(
        &mut self,
        name: &str,
        mode: Mode,
        work: impl FnOnce(&Self, &Live) -> io::Result<T>,
    ) -> io::Result<T> {
        let preparing = matches!(mode, Mode::Cold | Mode::Verify);
        let requested = match mode {
            Mode::Reset(_, port, _) => Some(port),
            _ => None,
        };
        let port = self.ports(requested, preparing)?;
        let p = profile(self.avd, name, true)?;
        let profile_name = p.name;
        let (mut args, _) = launch::arguments(self.avd, p, port, !preparing)?;
        match mode {
            Mode::Cold => args.push("-no-snapshot-load".into()),
            Mode::Verify => args.push("-no-snapshot-save".into()),
            _ => {}
        }
        let serial = format!("emulator-{port}");
        let before = template::trace(self.dir)?;
        let start = self.host.now();
        let end = self.host.io_deadline(WAIT);
        let wall = SystemTime::now();
        let mut child = self.host.spawn(self.avd, port, &args)?;
        if preparing {
            cancel::preparing(port, child.id());
        }
        let mut registered = None;
        let result = (|| {
            let paths = self.host.paths();
            let inst = paths.wait_for_instance(self.avd, &serial, &mut child, end)?;
            registered = Some(inst.clone());
            if !proof::classic(paths, &inst) {
                return Err(io::Error::other("expected a classic qemu engine"));
            }
            let expected = Some((profile_name, port));
            if !preparing && proof::member(self.host, self.avd, &inst) != expected {
                return Err(io::Error::other("read-only launch arguments not verified"));
            }
            let current = || paths.current(self.avd, &inst);
            let connect = |a, d| self.host.connect(a, d);
            let ready = adb::boot_id(self.addr, &serial, end, connect, current)?;
            let Some(id) = ready else {
                let reason = "guest readiness requires a running adb server";
                return Err(io::Error::other(reason));
            };
            let ready_seconds = (self.host.now() - start).as_secs_f64();
            if let Mode::Reset(old, _, transport) = mode
                && (old.pid == inst.pid && old.start == inst.start || transport == id)
            {
                return Err(io::Error::other("expected new qemu and fresh transport"));
            }
            self.dir.verify(self.avd)?;
            let loaded = !matches!(mode, Mode::Cold) && template::loaded(self.dir, before, wall);
            let live = Live {
                inst,
                ready_seconds,
                loaded,
            };
            let value = work(self, &live)?;
            cancel::check_cancelled()?;
            Ok(value)
        })();

        // Once detached, the caller must record the verified member before
        // checking for another interrupt. Failed replacements stay ours.
        if !preparing && result.is_ok() {
            self.host.detach(child);
            return result;
        }
        if result.is_ok() {
            self.step.set(if matches!(mode, Mode::Cold) {
                "save and exit"
            } else {
                "verification exit"
            });
        }
        let stopped = cancel::cleanup(|| self.cleanup(&serial, registered, &mut child, end));
        if preparing {
            cancel::preparing(0, 0);
        }
        if let Err(e) = stopped {
            let pid = child.id();
            let cause = match result {
                Ok(_) => String::new(),
                Err(e) => format!("{e}. "),
            };
            return Err(io::Error::other(format!(
                "{cause}failed to stop {serial} pid {pid}: {e}"
            )));
        }
        cancel::check_cancelled()?;
        result.map_err(|e| io::Error::new(e.kind(), format!("{serial}: {e}")))
    }

    fn cleanup(
        &self,
        serial: &str,
        registered: Option<Instance>,
        child: &mut Child,
        launch_end: Instant,
    ) -> io::Result<()> {
        let start = Instant::now();
        let end = start + STOP;
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        let paths = self.host.paths();
        // Allow a registration racing an interrupt to finish, but reserve
        // time for SIGTERM and reaping, even if registration never happens.
        let registration_end = launch_end.min(start + Duration::from_secs(2));
        let registered = registered.filter(|inst| paths.current(self.avd, inst));
        let inst = registered.or_else(|| {
            paths
                .wait_for_instance(self.avd, serial, child, registration_end)
                .ok()
        });
        if let Some(inst) = inst {
            let left = end.saturating_duration_since(Instant::now());
            paths.stop_instance(self.avd, &inst, left, |_| self.host.reaped(child))?;
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        // SAFETY: this is our own positive child PID. We hold the only
        // Child and have not reaped it, so its PID cannot be reused.
        if unsafe { libc::kill(child.id() as i32, libc::SIGTERM) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        while !self.host.reaped(child)? {
            launch::pause(end, "emulator exit")?;
        }
        Ok(())
    }

    fn verify(&self, live: &Live, expected: Option<&Journal>) -> io::Result<Verified> {
        self.step.set("snapshot load");
        if !live.loaded {
            return Err(io::Error::other("no fresh load_succeeded snapshot.trace"));
        }
        self.step.set("journal verification");
        let paths = self.host.paths();
        let inst = &live.inst;
        let connect = |a, d| self.host.connect(a, d);
        let action = SlimAction::Status;
        let end = self.host.io_deadline(slim::LIMIT);
        let status = paths.slim_instance(self.avd, inst, &action, self.addr, end, connect)?;
        let disabled = proof::disabled(&status, expected)?;
        self.step.set("prepared marker verification");
        let marker = PreparedMarker::Verify(disabled.len());
        paths.prepared_marker(self.avd, inst, marker, self.addr, connect)?;
        self.step.set("guest uptime");
        let current = || paths.current(self.avd, inst);
        let end = self.host.io_deadline(adb::LIMIT);
        let uptime = adb::uptime(self.addr, &inst.serial, end, connect, current);
        let guest_uptime_seconds = uptime.map_err(io::Error::other)?;
        if !current() {
            return Err(io::Error::other("qemu changed during verification"));
        }
        Ok(Verified {
            serial: inst.serial.clone(),
            pid: inst.pid,
            ready_seconds: live.ready_seconds,
            guest_ready: true,
            guest_uptime_seconds,
            load_proof: "load_succeeded",
            disabled,
        })
    }

    fn slim(
        &self,
        live: &Live,
        options: SlimOptions,
        budget: Duration,
    ) -> io::Result<(Journal, settle::Settle)> {
        let paths = self.host.paths();
        let inst = &live.inst;
        let connect = |a, d| self.host.connect(a, d);
        // A writable cold boot still sees settings from an earlier prepare.
        // Invalidate even a matching count before on can change any packages.
        self.step.set("clearing prepared marker");
        let clear = PreparedMarker::Clear;
        paths.prepared_marker(self.avd, inst, clear, self.addr, connect)?;
        self.step.set("slimming");
        let action = SlimAction::On(options);
        let end = self.host.io_deadline(slim::LIMIT);
        let report = paths.slim_instance(self.avd, inst, &action, self.addr, end, connect)?;
        if !report.failed.is_empty() || !report.still_enabled.is_empty() {
            return Err(io::Error::other("failed to disable selected packages"));
        }
        let journal = report
            .journal
            .filter(proof::is_applied)
            .ok_or_else(|| io::Error::other("missing applied slimming journal"))?;
        let current = || paths.current(self.avd, inst);
        self.step.set("dexopt");
        let settled = settle::settle(
            self.host,
            budget,
            |end| adb::dexopt(self.addr, &inst.serial, end, connect, current),
            || {
                self.step.set("CPU quiet");
                let sample = self.host.sample(inst)?;
                if !current() {
                    return Err(io::Error::other("qemu changed while settling"));
                }
                Ok(sample)
            },
        )?;
        cancel::check_cancelled()?;
        self.step.set("saving prepared marker");
        let marker = PreparedMarker::Write(journal.originals.len());
        paths.prepared_marker(self.avd, inst, marker, self.addr, connect)?;
        Ok((journal, settled))
    }
}

pub(super) fn prepare(
    host: &mut impl Runtime,
    name: &str,
    requested: &str,
    experimental: bool,
    options: SlimOptions,
    budget: Duration,
) -> io::Result<Prepared> {
    let step = Cell::new("preflight");
    let result = (|| {
        options.validate()?;
        if budget.is_zero() {
            return Err(io::Error::other("settle time must be more than 0"));
        }
        launch::deadline(host.now(), budget)?;
        let dir = Directory::lock(launch::named(&host.paths().discover()?, name)?)?;
        let avds = host.paths().discover()?;
        let avd = launch::named(&avds, name)?;
        dir.verify(avd)?;
        let p = profile(avd, requested, experimental)?;
        let before = template::saved(&dir)?;
        let addr = host.addr()?;
        // The cold boot replaces the saved Quick Boot state, even if it fails.
        let end = Instant::now() + adb::LIMIT;
        let server = adb::responsive(addr, end, |a, d| host.connect(a, d));
        cancel::check_cancelled()?;
        server.map_err(|e| io::Error::other(format!("a running adb server is required: {e}")))?;
        let mut run = Run {
            addr,
            host,
            dir: &dir,
            avd,
            step: &step,
        };
        step.set("cold boot");
        let (journal, settle) = run.launch(requested, Mode::Cold, |run, live| {
            run.slim(live, options, budget)
        })?;
        step.set("save evidence");
        template::require_save(&dir, before)?;
        step.set("verification boot");
        let verification = run.launch(requested, Mode::Verify, |run, live| {
            run.verify(live, Some(&journal))
        })?;
        step.set("template check");
        let sdk = host.paths().sdk.as_deref();
        let check = template::inspect(&dir, avd, &p, sdk);
        cancel::check_cancelled()?;
        Ok(Prepared {
            settle,
            verification,
            check,
        })
    })();
    result.map_err(|e: io::Error| {
        let phase = step.get();
        let interrupted = cancel::check_interrupted().is_err();
        let failure = if interrupted || e.kind() == io::ErrorKind::Interrupted {
            "interrupted"
        } else {
            "failed"
        };
        let reason = format!("prepare {failure} during {phase}: {e}");
        // Stopping the writable cold boot saves over default_boot, even on failure.
        let message = if phase == "preflight" {
            format!("{reason}. Template unverified, run template prepare again.")
        } else {
            format!(
                "{reason}. Template unverified, and the previous template snapshot may have \
                 been replaced. Run template prepare again before pool up."
            )
        };
        io::Error::new(e.kind(), message)
    })
}

pub(super) fn up(
    host: &mut impl Runtime,
    name: &str,
    requested: &str,
    experimental: bool,
    count: Count,
    pressure: Pressure,
    memory: Memory,
) -> io::Result<Up> {
    let dir = Directory::lock(launch::named(&host.paths().discover()?, name)?)?;
    let mut report = Up {
        memory,
        ..Up::default()
    };
    let step = Cell::new("preflight");
    let mut attempted = false;
    let result = (|| {
        loop {
            step.set("preflight");
            let avds = host.paths().discover()?;
            let avd = launch::named(&avds, name)?;
            dir.verify(avd)?;
            let p = profile(avd, requested, experimental)?;
            let sdk = host.paths().sdk.as_deref();
            let check = template::inspect(&dir, avd, &p, sdk);
            if check.status != "compatible" {
                return Err(io::Error::other(format!(
                    "{} template, run template prepare",
                    check.status
                )));
            }
            let members = proof::members(host, avd)?;
            if count.reached(members.len(), report.started.len()) {
                if report.started.is_empty() {
                    report.refused = Some("member limit reached");
                }
                break;
            }
            if let Err(reason) =
                admission::admit(host, &avd.path, pressure, memory, requested, &members)
            {
                report.refused = Some(reason);
                break;
            }
            attempted = true;
            step.set("read-only launch");
            let mut run = Run {
                addr: host.addr()?,
                host,
                dir: &dir,
                avd,
                step: &step,
            };
            let member = run.launch(p.name, Mode::Member, |r, live| r.verify(live, None))?;
            report.started.push(member);
            step.set("admission");
            cancel::check_cancelled()?;
            if let Err(reason) = admission::pressure(host.pressure(), pressure) {
                report.refused = Some(reason);
                break;
            }
            if matches!(count, Count::Fixed(n) if report.started.len() >= n) {
                break;
            }
        }
        cancel::check_cancelled()
    })();
    if let Err(e) = result {
        // Only initial preflight errors have no member attempt to report.
        if !attempted {
            return Err(e);
        }
        let phase = step.get();
        report.failed = Some(format!("pool up failed during {phase}: {e}"));
    }
    Ok(report)
}

pub(super) fn reset(host: &mut impl Runtime, serial: &str) -> io::Result<Reset> {
    let start = host.now();
    let step = Cell::new("identity");
    let result = (|| {
        let avds = host.paths().discover()?;
        let (avd, old) = running(&avds, serial)?;
        if old.serial != serial {
            return Err(io::Error::other("reset requires an emulator serial"));
        }
        let dir = Directory::lock(avd)?;
        let locked = host.paths().discover()?;
        let avd = launch::named(&locked, &avd.name)?;
        dir.verify(avd)?;
        if !avd.running.contains(old) {
            return Err(io::Error::other("emulator changed before reset"));
        }
        // Refuse before disrupting a healthy member, then check again at launch.
        proof::require_read_only(host, &locked, avd)?;
        let (name, port) = proof::member(host, avd, old)
            .ok_or_else(|| io::Error::other("unverified read-only pool member"))?;
        step.set("old transport");
        let addr = host.addr()?;
        let connect = |a, d| host.connect(a, d);
        let end = host.io_deadline(adb::LIMIT);
        let online = adb::online(addr, serial, end, connect);
        let id = online.map_err(io::Error::other)?;
        step.set("stop");
        if proof::member(host, avd, old) != Some((name, port)) {
            return Err(io::Error::other("member changed before reset"));
        }
        host.paths()
            .stop_instance(avd, old, STOP, |i| host.exited(i))?;
        step.set("transport and port release");
        let end = host.now() + STOP;
        loop {
            let departed = adb::departed(addr, serial, id, end, connect);
            let gone = departed.map_err(io::Error::other)?;
            let free = launch::choose_port(&[], Some(port), |p| host.bind(p)).is_ok();
            if gone && free {
                break;
            }
            let left = end.saturating_duration_since(host.now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "release deadline"));
            }
            host.sleep(left.min(Duration::from_millis(100)))?;
        }
        step.set("replacement boot");
        let mut run = Run {
            host,
            dir: &dir,
            avd,
            addr,
            step: &step,
        };
        let mode = Mode::Reset(old, port, id);
        run.launch(name, mode, |run, live| run.verify(live, None))
    })();
    let reset_seconds = (host.now() - start).as_secs_f64();
    match result {
        Ok(member) => Ok(Reset {
            member,
            reset_seconds,
        }),
        Err(e) => {
            let phase = step.get();
            let message = format!("reset failed during {phase} after {reset_seconds:.2}s: {e}");
            Err(io::Error::new(e.kind(), message))
        }
    }
}

pub(super) fn down(host: &impl Runtime, name: &str, timeout: Duration) -> io::Result<Down> {
    let paths = host.paths();
    let dir = Directory::lock(launch::named(&paths.discover()?, name)?)?;
    let avds = paths.discover()?;
    let avd = launch::named(&avds, name)?;
    dir.verify(avd)?;
    let mut result = Down::default();
    for inst in &avd.running {
        if cancel::check_cancelled().is_err() {
            result.interrupted = true;
            break;
        }
        if proof::member(host, avd, inst).is_none() {
            result.skipped.push(inst.clone());
            continue;
        }
        match paths.stop_instance(avd, inst, timeout, |i| host.exited(i)) {
            Ok(stopped) => result.stopped.push(stopped),
            Err(e) => result.failed.push(StopFailure {
                serial: inst.serial.clone(),
                pid: inst.pid,
                reason: e.to_string(),
            }),
        }
    }
    Ok(result)
}
