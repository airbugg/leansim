use super::*;
use crate::{
    profiles, slim,
    tests::{Fixture, slimming::Device},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::unix::{fs::symlink, net::UnixStream, process::ExitStatusExt},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const NAME: &str = "Pixel";

fn fixture() -> Fixture {
    let f = Fixture::new();
    let dir = f.root.join("Pixel.avd");
    fs::create_dir(&dir).unwrap();
    let pointer = format!("path={}\ntarget=android-34", dir.display());
    fs::write(f.root.join("avd/Pixel.ini"), pointer).unwrap();
    let abi = profiles::native_abi(profiles::host_arch().unwrap()).unwrap();
    let config = format!(
        "abi.type={abi}\nimage.sysdir.1=images/\nhw.lcd.density=320\n\
         hw.lcd.width=1080\nhw.lcd.height=1920"
    );
    fs::write(dir.join("config.ini"), config).unwrap();
    f
}

fn snapshot(root: &Path) -> PathBuf {
    let dir = root.join("Pixel.avd/snapshots/default_boot");
    fs::create_dir_all(&dir).unwrap();
    let arch = profiles::host_arch().unwrap();
    let gpu = if cfg!(target_os = "macos") {
        "host"
    } else {
        "software"
    };
    let hw = format!(
        "hw.ramSize=2.5 GiB\nhw.cpu.ncore=2\nhw.gpu.mode={gpu}\nhw.cpu.arch={arch}\n\
         hw.lcd.width=720\nhw.lcd.height=1280\nhw.lcd.density=320\n\
         disk.systemPartition.initPath=images/system.img"
    );
    fs::write(dir.join("hardware.ini"), hw).unwrap();
    for name in ["snapshot.pb", "ram.bin"] {
        fs::write(dir.join(name), []).unwrap();
    }
    dir
}

#[test]
fn save_requires_both_new_files() {
    let f = fixture();
    let avd = &f.paths.discover().unwrap()[0];
    let dir = Directory::lock(avd).unwrap();
    let empty = template::saved(&dir).unwrap();
    assert!(template::require_save(&dir, empty).is_err());
    let boot = snapshot(&f.root);
    template::require_save(&dir, empty).unwrap();
    let old = template::saved(&dir).unwrap();
    assert!(template::require_save(&dir, old).is_err());
    for name in ["snapshot.pb", "ram.bin"] {
        let path = boot.join(name);
        fs::File::open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        assert_eq!(template::require_save(&dir, old).is_ok(), name == "ram.bin");
    }
    fs::remove_file(boot.join("ram.bin")).unwrap();
    assert!(template::require_save(&dir, empty).is_err());
}

#[test]
fn only_a_fresh_exact_regular_trace_proves_load() {
    let f = fixture();
    let avd = &f.paths.discover().unwrap()[0];
    let dir = Directory::lock(avd).unwrap();
    let file = avd.path.join("snapshot.trace");
    let start = SystemTime::now();
    assert!(!template::loaded(&dir, None, start));
    fs::write(&file, "load_succeeded").unwrap();
    assert!(template::loaded(&dir, None, start));
    fs::File::open(&file)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    let before = template::trace(&dir).unwrap();
    assert!(!template::loaded(&dir, before, start));
    let old = avd.path.join("old");
    fs::rename(&file, &old).unwrap();
    fs::write(&file, "load_succeeded\n").unwrap();
    assert!(template::loaded(&dir, before, start));
    let same = template::trace(&dir).unwrap();
    assert!(!template::loaded(&dir, same, UNIX_EPOCH));
    let newer = UNIX_EPOCH + Duration::from_secs(10);
    fs::File::open(&file).unwrap().set_modified(newer).unwrap();
    assert!(template::loaded(&dir, same, UNIX_EPOCH));
    for bad in ["load_failed", "load_succeeded\n\n", " load_succeeded", ""] {
        fs::write(&file, bad).unwrap();
        assert!(!template::loaded(&dir, None, start));
    }
    fs::write(&file, vec![b'a'; 4097]).unwrap();
    assert!(!template::loaded(&dir, None, start));
    fs::remove_file(&file).unwrap();
    symlink(old, file).unwrap();
    assert!(!template::loaded(&dir, None, start));
}

#[test]
fn template_classification_and_display_fallback() {
    let f = fixture();
    let mut avd = f.paths.discover().unwrap().remove(0);
    let dir = Directory::open(&avd).unwrap();
    let inspect = |avd: &Avd| {
        let p = profile(avd, "ci", false).unwrap();
        template::inspect(&dir, avd, &p, f.paths.sdk.as_deref())
    };
    assert_eq!(inspect(&avd).status, "missing");
    let boot = snapshot(&f.root);
    let ini = boot.join("hardware.ini");
    let good = fs::read_to_string(&ini).unwrap();
    assert_eq!(inspect(&avd).status, "compatible");
    for (key, value) in [
        ("hw.ramSize", "512"),
        ("hw.cpu.ncore", "4"),
        ("hw.gpu.mode", "off"),
        ("hw.cpu.arch", "x86"),
        ("hw.lcd.width", "800"),
        ("hw.lcd.height", "1200"),
        ("hw.lcd.density", "400"),
        ("disk.systemPartition.initPath", "other/system.img"),
    ] {
        let others = good.lines().filter(|s| !s.starts_with(key));
        let mut lines: Vec<_> = others.collect();
        fs::write(&ini, lines.join("\n")).unwrap();
        assert_eq!(inspect(&avd).status, "unknown", "{key}");
        let wrong = format!("{key}={value}");
        lines.push(&wrong);
        fs::write(&ini, lines.join("\n")).unwrap();
        let check = inspect(&avd);
        assert_eq!(check.status, "stale");
        assert_eq!(check.mismatches, [key]);
    }
    fs::write(&ini, good.replace("ncore=2", "ncore=bad")).unwrap();
    assert_eq!(inspect(&avd).status, "unknown");
    avd.config.insert("hw.lcd.density".into(), "420".into());
    let fallback = good
        .replace("320", "420")
        .replace("720", "1080")
        .replace("1280", "1920");
    fs::write(&ini, fallback).unwrap();
    assert_eq!(inspect(&avd).status, "compatible");
    for name in ["ram.bin", "snapshot.pb", "hardware.ini"] {
        fs::remove_file(boot.join(name)).unwrap();
        assert_eq!(inspect(&avd).status, "missing");
        snapshot(&f.root);
    }
}

#[test]
fn pool_profiles_are_limited_but_classic_ci_allows_api_37() {
    let f = fixture();
    let mut avd = f.paths.discover().unwrap().remove(0);
    for name in ["dev", "ci-atd", "ci-lowram"] {
        assert!(profile(&avd, name, false).is_err());
    }
    assert!(profile(&avd, "ci-lowram", true).is_ok());
    avd.api = Some(37);
    assert!(profile(&avd, "ci", false).is_ok());
    assert!(profile(&avd, "ci-lowram", true).is_err());
}

type Events = Arc<Mutex<Vec<&'static str>>>;

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    None,
    Unregistered,
    Boot,
    Sample,
    MissingMarker,
    Silent(Duration),
    InterruptOnDetach,
    InterruptOnExit,
    WriterAfterStop,
}

struct Fake {
    f: Fixture,
    now: Cell<Instant>,
    children: RefCell<Vec<Child>>,
    args: HashMap<i32, Vec<String>>,
    launches: Vec<u16>,
    device: Arc<Mutex<Device>>,
    events: Events,
    servers: RefCell<Vec<thread::JoinHandle<()>>>,
    pressure: Cell<u32>,
    after: u32,
    measure_error: bool,
    failure: Failure,
    silent: Cell<bool>,
    boot: bool,
    dexopt: &'static str,
    interrupt: bool,
    releasing: Cell<bool>,
    offline: Cell<bool>,
    busy: Cell<usize>,
    release_at: Option<Instant>,
    ignore_term: bool,
    exit_error: Option<i32>,
    bad_engine: bool,
    bad_load_on: Option<usize>,
    uptime: &'static str,
    reuse_id: bool,
}

impl Fake {
    fn new(prepared: bool) -> Self {
        let f = fixture();
        let mut device = Device::new();
        if prepared {
            snapshot(&f.root);
            device.prepared();
        }
        Self {
            f,
            now: Cell::new(Instant::now()),
            children: RefCell::new(Vec::new()),
            args: HashMap::new(),
            launches: Vec::new(),
            device: Arc::new(Mutex::new(device)),
            events: Arc::default(),
            servers: RefCell::new(Vec::new()),
            pressure: Cell::new(1),
            after: 1,
            measure_error: false,
            failure: Failure::None,
            silent: Cell::new(false),
            boot: true,
            dexopt: "Job finished. See logs for details\n",
            interrupt: false,
            releasing: Cell::new(false),
            offline: Cell::new(false),
            busy: Cell::new(0),
            release_at: None,
            ignore_term: false,
            exit_error: None,
            bad_engine: false,
            bad_load_on: None,
            reuse_id: false,
            uptime: "0.01 0.00\n",
        }
    }

    fn prepare(&mut self) -> io::Result<Prepared> {
        let options = SlimOptions::default();
        orchestration::prepare(self, NAME, "ci", false, options, Duration::from_secs(300))
    }

    fn up(&mut self, n: usize) -> io::Result<Up> {
        orchestration::up(
            self,
            NAME,
            "ci",
            false,
            Count::Fixed(n),
            Pressure::Normal,
            Memory::Estimate,
        )
    }

    fn avd(&self) -> Avd {
        self.paths().discover().unwrap().remove(0)
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.f.children.append(self.children.get_mut());
        for server in self.servers.get_mut().drain(..) {
            server.join().unwrap();
        }
    }
}

impl Clock for Fake {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) -> io::Result<()> {
        if self.interrupt {
            // SAFETY: only the isolated interrupt test sets this flag and
            // installs the normal CLI handlers in its own subprocess.
            unsafe { libc::raise(libc::SIGINT) };
            return leansim_host::cancel::check_cancelled();
        }
        self.now.set(self.now() + duration);
        Ok(())
    }
}

fn request(stream: &mut UnixStream) -> String {
    let mut size = [0; 4];
    stream.read_exact(&mut size).unwrap();
    let hex = std::str::from_utf8(&size).unwrap();
    let len = usize::from_str_radix(hex, 16).unwrap();
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

impl Runtime for Fake {
    type Stream = UnixStream;
    type Listener = ();

    fn io_deadline(&self, budget: Duration) -> Instant {
        if self.failure == Failure::Unregistered && budget == WAIT {
            return Instant::now();
        }
        if self.failure == Failure::Silent(budget) {
            self.silent.set(true);
            return Instant::now() + Duration::from_millis(150);
        }
        Instant::now() + budget
    }

    fn paths(&self) -> &Paths {
        &self.f.paths
    }

    fn addr(&self) -> io::Result<SocketAddr> {
        Ok(SocketAddr::from(([127, 0, 0, 1], 55555)))
    }

    fn bind(&self, port: u16) -> Option<()> {
        if port == 8554 && self.releasing.get() {
            if self.busy.get() > 0 {
                self.busy.set(self.busy.get() - 1);
                self.events.lock().unwrap().push("busy");
                return None;
            }
            if let Some(at) = self.release_at {
                self.now.set(at);
            }
        }
        Some(())
    }

    fn connect(&self, _: SocketAddr, _: Duration) -> io::Result<UnixStream> {
        if !self.boot {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        let (client, mut server) = UnixStream::pair()?;
        server.set_read_timeout(Some(Duration::from_secs(3)))?;
        let events = self.events.clone();
        if self.silent.replace(false) {
            let handle = thread::spawn(move || {
                let mut bytes = Vec::new();
                server.read_to_end(&mut bytes).unwrap();
                assert!(!bytes.is_empty());
                events.lock().unwrap().push("unanswered");
            });
            self.servers.borrow_mut().push(handle);
            return Ok(client);
        }
        let device = self.device.clone();
        let newest = self.launches.len();
        let id = if self.reuse_id { 1 } else { newest };
        let port = self.launches.last().copied().unwrap_or_default();
        let table = if newest == 0 {
            String::new()
        } else if self.offline.replace(false) {
            events.lock().unwrap().push("offline");
            format!("emulator-{port} offline transport_id:{id}\n")
        } else if self.releasing.get() {
            events.lock().unwrap().push("gone");
            String::new()
        } else {
            format!("emulator-{port} device transport_id:{id}\n")
        };
        let dexopt = self.dexopt;
        let uptime = self.uptime;
        let handle = thread::spawn(move || {
            let query = request(&mut server);
            let reply: &str = match query.as_str() {
                "host:version" => "0029",
                "host:devices-l" => &table,
                _ => {
                    assert_eq!(query, format!("host:transport-id:{id}"));
                    server.write_all(b"OKAY").unwrap();
                    let service = request(&mut server);
                    let body = service.strip_prefix("shell:").unwrap();
                    let (event, out) = match body {
                        "getprop sys.boot_completed" => ("boot", "1\n".into()),
                        "cmd package bg-dexopt-job" => ("dexopt", dexopt.into()),
                        "cat /proc/uptime" => ("uptime", uptime.into()),
                        _ => {
                            let event = match body.split(';').next().unwrap() {
                                "settings delete global leansim_prepared" => "clear",
                                "settings get global leansim_prepared" => "read",
                                s if s.starts_with("settings put global leansim_prepared ") => {
                                    "mark"
                                }
                                _ => "slim",
                            };
                            (event, device.lock().unwrap().reply(body).unwrap())
                        }
                    };
                    events.lock().unwrap().push(event);
                    write!(server, "OKAY{out}").unwrap();
                    return;
                }
            };
            write!(server, "OKAY{:04x}{reply}", reply.len()).unwrap();
        });
        self.servers.borrow_mut().push(handle);
        Ok(client)
    }

    fn spawn(&mut self, avd: &Avd, port: u16, args: &[String]) -> io::Result<Child> {
        let config = fs::read(avd.path.join("config.ini"))?;
        let dir = self.f.launch_with(NAME, port, self.ignore_term);
        fs::write(dir.join("config.ini"), config)?;
        // Keep the child in Fixture until setup succeeds so Drop reaps it on error.
        let pid = self.f.children.last().unwrap().id() as i32;
        self.args.insert(pid, args.to_vec());
        self.launches.push(port);
        self.releasing.set(false);
        if self.failure == Failure::Unregistered {
            let reg = self.paths().registration.join(format!("pid_{pid}.ini"));
            fs::remove_file(reg)?;
        }
        if self.failure == Failure::Boot {
            self.boot = false;
        }
        if self.bad_engine {
            let reg = self.paths().registration.join(format!("pid_{pid}.ini"));
            let mut body = fs::read_to_string(&reg)?;
            body.push_str("\nemulator.engine=next-gen");
            fs::write(reg, body)?;
        }
        let cold = args.last().unwrap() == "-no-snapshot-load";
        let read_only = args.iter().any(|s| s == "-read-only");
        let event = if cold {
            assert!(!read_only);
            "cold"
        } else {
            assert_eq!(args.last().unwrap(), "-no-snapshot-save");
            if self.failure == Failure::MissingMarker {
                self.device.lock().unwrap().marker = "null".into();
            }
            if self.bad_load_on != Some(self.launches.len()) {
                let new = dir.join("fresh");
                fs::write(&new, "load_succeeded")?;
                fs::rename(new, dir.join("snapshot.trace"))?;
            }
            if read_only { "member" } else { "verify" }
        };
        self.events.lock().unwrap().push(event);
        self.pressure.set(self.after);
        Ok(self.f.children.pop().unwrap())
    }

    fn detach(&mut self, child: Child) {
        self.children.get_mut().push(child);
        if self.failure == Failure::InterruptOnDetach {
            // SAFETY: only set in the isolated signal-handler subprocess.
            unsafe { libc::raise(libc::SIGINT) };
        }
    }

    fn reaped(&self, child: &mut Child) -> io::Result<bool> {
        let Some(status) = child.try_wait()? else {
            return Ok(false);
        };
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        self.events.lock().unwrap().push("exit");
        let args = &self.args[&(child.id() as i32)];
        if args.last().unwrap() == "-no-snapshot-load" {
            snapshot(&self.f.root);
        }
        Ok(true)
    }

    fn exited(&self, inst: &Instance) -> io::Result<bool> {
        if self.exit_error == Some(inst.pid) {
            return Err(io::Error::other("exit check failed"));
        }
        let mut children = self.children.borrow_mut();
        let index = children
            .iter()
            .position(|c| c.id() as i32 == inst.pid)
            .unwrap();
        if children[index].try_wait()?.is_none() {
            return Ok(false);
        }
        let status = children.remove(index).wait()?;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        self.offline.set(true);
        self.releasing.set(true);
        self.busy.set(2);
        self.events.lock().unwrap().push("exit");
        if self.failure == Failure::InterruptOnExit {
            // SAFETY: only set in the isolated signal-handler subprocess.
            unsafe { libc::raise(libc::SIGINT) };
        }
        Ok(true)
    }

    fn matches(&self, inst: &Instance, args: &[String]) -> bool {
        if self.failure == Failure::WriterAfterStop && self.releasing.get() {
            return false;
        }
        self.args.get(&inst.pid).is_some_and(|v| v == args)
    }

    fn sample(&self, _: &Instance) -> io::Result<(u64, f64)> {
        self.events.lock().unwrap().push("sample");
        if self.failure == Failure::Sample {
            return Err(io::Error::other("sample failed"));
        }
        Ok((1, 0.0))
    }

    fn measure(&self, _: &Instance) -> io::Result<(f64, u64, f64)> {
        if self.measure_error {
            return Err(io::Error::other("measurement failed"));
        }
        Ok((90.0, 4 << 30, 1.5))
    }

    fn pressure(&self) -> io::Result<u32> {
        Ok(self.pressure.get())
    }

    fn available(&self) -> io::Result<u64> {
        Ok(32 << 30)
    }

    fn volumes(&self, _: &Path) -> io::Result<(Volume, Volume)> {
        let v = Volume {
            device: 1,
            available: 64 << 30,
        };
        Ok((v, v))
    }
}

#[test]
fn prepare_orders_cold_slim_settle_save_verify_and_exit() {
    let mut host = Fake::new(false);
    let prepared = host.prepare().unwrap();
    assert_eq!(prepared.check.status, "compatible");
    assert_eq!(prepared.verification.disabled.len(), 2);
    assert_eq!(prepared.settle.outcome, "quiet");
    assert_eq!(host.device.lock().unwrap().marker, "v1:2");
    assert!(host.avd().running.is_empty());
    let mut events = host.events();
    events.dedup();
    assert_eq!(
        events.join(" "),
        "cold boot clear read slim dexopt sample mark read exit verify boot slim read uptime exit"
    );
}

#[test]
fn quiet_deadline_still_marks_and_verifies_the_template() {
    let mut host = Fake::new(false);
    let options = SlimOptions::default();
    let budget = Duration::from_secs(5);
    let result = orchestration::prepare(&mut host, NAME, "ci", false, options, budget);
    let prepared = result.unwrap();
    assert_eq!(prepared.settle.outcome, "deadline");
    assert_eq!(host.device.lock().unwrap().marker, "v1:2");
    let events = host.events();
    let mark = events.iter().position(|&s| s == "mark").unwrap();
    assert_eq!(&events[mark - 5..mark], &["sample"; 5]);
    assert_eq!(host.up(1).unwrap().started.len(), 1);
}

#[test]
fn verification_boot_requires_the_saved_marker() {
    let mut host = Fake::new(false);
    host.failure = Failure::MissingMarker;
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("prepared marker verification"));
    assert!(error.contains("not prepared"));
    assert!(host.avd().running.is_empty());
    assert_eq!(host.events().last(), Some(&"exit"));
}

#[test]
fn prepare_without_an_adb_server_launches_nothing() {
    let mut host = Fake::new(true);
    host.boot = false;
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("during preflight"), "{error}");
    assert!(error.contains("adb server is required"), "{error}");
    assert!(!error.contains("may have been replaced"), "{error}");
    assert!(host.launches.is_empty());
    assert_eq!(host.device.lock().unwrap().marker, "v1:2");
}

#[test]
fn prepare_refuses_an_impossible_settle_time_before_launch() {
    for budget in [Duration::ZERO, Duration::MAX] {
        let mut host = Fake::new(true);
        let options = SlimOptions::default();
        let result = orchestration::prepare(&mut host, NAME, "ci", false, options, budget);
        let error = result.err().unwrap().to_string();
        assert!(error.contains("during preflight"), "{error}");
        assert!(host.launches.is_empty());
        assert_eq!(host.device.lock().unwrap().marker, "v1:2");
    }
}

fn assert_unprepared(host: &mut Fake) {
    assert_eq!(host.device.lock().unwrap().marker, "null");
    assert!(!host.events().contains(&"mark"));
    assert!(host.avd().running.is_empty());
    // The fake writable child saved on SIGTERM. Its applied journal alone
    // must not qualify the resulting snapshot for the pool.
    let report = host.up(1).unwrap();
    assert!(report.started.is_empty());
    assert!(report.failed.unwrap().contains("not prepared"));
    assert!(host.avd().running.is_empty());
}

#[test]
fn failed_prepare_stops_child_and_marks_template_unverified() {
    let mut host = Fake::new(false);
    host.dexopt = "Job cancelled by user\n";
    let e = host.prepare().unwrap_err().to_string();
    assert!(e.contains("dexopt cancelled"));
    assert!(e.contains("unverified"));
    assert!(e.contains("previous template snapshot may have been replaced"));
    assert!(host.avd().running.is_empty());
    assert_eq!(host.events().last(), Some(&"exit"));
    assert_eq!(host.launches.len(), 1);
    assert_unprepared(&mut host);
}

#[test]
fn partial_on_cannot_prepare_an_applied_journal() {
    let mut host = Fake::new(false);
    host.device.lock().unwrap().reject_first_change();
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("failed to disable selected packages"));
    assert!(!host.events().contains(&"dexopt"));
    assert_unprepared(&mut host);
}

#[test]
fn failed_settle_invalidates_an_earlier_matching_marker() {
    let mut host = Fake::new(true);
    host.failure = Failure::Sample;
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("sample failed"));
    assert_unprepared(&mut host);
}

#[test]
fn interrupt_during_prepare_reaps_child_and_reports_step() {
    const CHILD: &str = "LEANSIM_TEST_PREPARE_INTERRUPT";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pool::tests::interrupt_during_prepare_reaps_child_and_reports_step",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    leansim_host::cancel::install_signal_handlers().unwrap();
    let mut host = Fake::new(false);
    host.interrupt = true;
    let e = host.prepare().unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    assert!(e.to_string().contains("interrupted during CPU quiet"));
    assert_eq!(host.events().last(), Some(&"exit"));
    leansim_host::cancel::cleanup(|| assert_unprepared(&mut host));
}

#[test]
fn interrupt_after_detach_reports_the_started_member() {
    const CHILD: &str = "LEANSIM_TEST_DETACH_INTERRUPT";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pool::tests::interrupt_after_detach_reports_the_started_member",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    leansim_host::cancel::install_signal_handlers().unwrap();
    let mut host = Fake::new(true);
    host.failure = Failure::InterruptOnDetach;
    let report = host.up(2).unwrap();
    assert_eq!(host.launches, [5554]);
    assert_eq!(report.started.len(), 1);
    assert_eq!(report.started[0].serial, "emulator-5554");
    let pid = host.children.borrow()[0].id() as i32;
    assert_eq!(report.started[0].pid, pid);
    assert!(report.failed.unwrap().contains("context canceled"));
}

#[test]
fn interrupt_during_down_keeps_the_partial_report() {
    const CHILD: &str = "LEANSIM_TEST_DOWN_INTERRUPT";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pool::tests::interrupt_during_down_keeps_the_partial_report",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    leansim_host::cancel::install_signal_handlers().unwrap();
    let mut host = Fake::new(true);
    host.up(2).unwrap();
    let running = host.avd().running;
    host.failure = Failure::InterruptOnExit;
    let down = orchestration::down(&host, NAME, STOP).unwrap();
    assert!(down.interrupted);
    assert_eq!(down.stopped.len(), 1);
    assert_eq!(down.stopped[0].pid, running[0].pid);
    // The interrupt stays latched; read the remaining members as cleanup does.
    leansim_host::cancel::cleanup(|| assert_eq!(host.avd().running, running[1..]));
}

#[test]
fn running_instance_without_a_trace_blocks_pool_launches() {
    let mut host = Fake::new(true);
    host.up(2).unwrap();
    // A detached read-only start registered, but its load has not finished.
    fs::remove_file(host.avd().path.join("snapshot.trace")).unwrap();
    let failure = host.up(1).unwrap().failed.unwrap();
    assert!(failure.contains("still loading"), "{failure}");
    let old = host.avd().running[1].clone();
    let reset = orchestration::reset(&mut host, &old.serial).unwrap_err();
    assert!(reset.to_string().contains("still loading"));
    assert_eq!(host.launches, [5554, 5556]);
    assert_eq!(host.avd().running.len(), 1);
}

#[test]
fn up_rejects_missing_or_mismatched_prepared_count() {
    for marker in ["null", "v1:1", "v1:02", "v2:2", "v1:2\n"] {
        let mut host = Fake::new(true);
        host.device.lock().unwrap().marker = marker.into();
        let report = host.up(2).unwrap();
        assert!(report.started.is_empty());
        assert!(report.failed.unwrap().contains("not prepared"));
        assert_eq!(host.launches, [5554]);
        assert_eq!(host.events().last(), Some(&"exit"));
        assert!(host.avd().running.is_empty());
    }
}

#[test]
fn sequential_members_verify_before_next_launch_regardless_of_uptime() {
    let mut host = Fake::new(true);
    let report = host.up(2).unwrap();
    assert!(report.failed.is_none());
    assert_eq!(report.started.len(), 2);
    assert_eq!(report.started[0].guest_uptime_seconds, Some(0.01));
    let mut events = host.events();
    events.dedup();
    assert_eq!(
        events.join(" "),
        "member boot slim read uptime member boot slim read uptime"
    );
    let members = proof::members(&host, &host.avd()).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].cpu_percent, 1.5);
    assert_eq!(host.launches, [5554, 5556]);
}

#[test]
fn up_keeps_verified_member_when_second_load_fails() {
    let mut host = Fake::new(true);
    host.bad_load_on = Some(2);
    let report = host.up(3).unwrap();
    assert!(report.refused.is_none());
    let failure = report.failed.unwrap();
    assert!(failure.contains("snapshot load"));
    assert!(failure.contains("emulator-5556"));
    assert!(failure.contains("no fresh load_succeeded"));
    assert_eq!(host.launches, [5554, 5556]);
    assert_eq!(host.events().last(), Some(&"exit"));
    let running = host.avd().running;
    assert_eq!(running.len(), 1);
    assert_eq!(report.started.len(), 1);
    assert_eq!(report.started[0].serial, "emulator-5554");
    assert_eq!(report.started[0].pid, running[0].pid);
}

#[test]
fn up_keeps_verified_member_when_next_preflight_fails() {
    let mut host = Fake::new(true);
    host.measure_error = true;
    let report = host.up(2).unwrap();
    assert!(report.refused.is_none());
    let failure = report.failed.unwrap();
    assert!(failure.contains("preflight"));
    assert!(failure.contains("measurement failed"));
    assert_eq!(host.launches, [5554]);
    assert_eq!(report.started.len(), 1);
    assert_eq!(report.started[0].pid, host.avd().running[0].pid);
}

#[test]
fn malformed_uptime_is_only_a_missing_diagnostic() {
    let mut host = Fake::new(true);
    host.uptime = "unavailable\n";
    let report = host.up(1).unwrap();
    assert!(report.failed.is_none());
    assert_eq!(report.started[0].guest_uptime_seconds, None);
}

#[test]
fn high_uptime_cannot_rescue_cold_boot_or_missing_journal() {
    for bad_load in [true, false] {
        let mut host = Fake::new(true);
        host.uptime = "50000 10\n";
        host.bad_load_on = bad_load.then_some(1);
        if !bad_load {
            *host.device.lock().unwrap() = Device::new();
        }
        let report = host.up(2).unwrap();
        assert!(report.started.is_empty());
        assert!(report.refused.is_none());
        let phase = if bad_load { "snapshot" } else { "journal" };
        assert!(report.failed.unwrap().contains(phase));
        assert!(host.avd().running.is_empty());
        assert_eq!(host.launches.len(), 1);
    }
}

#[test]
fn critical_pressure_before_or_after_launch_stops_additions() {
    let mut host = Fake::new(true);
    host.pressure.set(4);
    let refused = host.up(2).unwrap();
    assert!(refused.started.is_empty());
    assert!(refused.failed.is_none());
    assert!(refused.refused.unwrap().contains("critical"));
    host.pressure.set(1);
    host.after = 4;
    let partial = host.up(2).unwrap();
    assert_eq!(partial.started.len(), 1);
    assert!(partial.failed.is_none());
    assert!(partial.refused.unwrap().contains("critical"));
}

#[test]
fn exact_argv_only_for_verified_read_only_members() {
    let mut host = Fake::new(true);
    host.up(1).unwrap();
    let avd = host.avd();
    let inst = &avd.running[0];
    let exact = host.args[&inst.pid].clone();
    let member = |host: &Fake| proof::member(host, &avd, inst);
    assert_eq!(member(&host), Some(("ci", 5554)));
    for index in [1, 3, 5] {
        let mut args = exact.clone();
        args[index] = "other".into();
        host.args.insert(inst.pid, args);
        assert!(member(&host).is_none());
    }
    for keep in [exact.len() - 1, exact.len() - 2] {
        host.args.insert(inst.pid, exact[..keep].to_vec());
        assert!(member(&host).is_none());
    }
    let mut extra = exact;
    extra.push("-no-snapshot-load".into());
    host.args.insert(inst.pid, extra);
    assert!(member(&host).is_none());
    host.args.clear();
    assert!(member(&host).is_none());
}

#[test]
fn reset_waits_for_transport_and_three_ports_then_reuses_argv() {
    let mut host = Fake::new(true);
    let old = host.up(1).unwrap().started.remove(0);
    host.events.lock().unwrap().clear();
    let reset = orchestration::reset(&mut host, &old.serial).unwrap();
    assert_eq!(reset.member.serial, old.serial);
    assert_ne!(reset.member.pid, old.pid);
    assert_eq!(host.args[&old.pid], host.args[&reset.member.pid]);
    assert_eq!(host.launches, [5554, 5554]);
    let events = host.events();
    let sequence = events[..7].join(" ");
    assert_eq!(sequence, "exit offline busy gone busy gone member");
}

#[test]
fn reset_accepts_release_exactly_at_deadline() {
    let mut host = Fake::new(true);
    let old = host.up(1).unwrap().started.remove(0);
    host.release_at = Some(host.now() + STOP);
    let reset = orchestration::reset(&mut host, &old.serial).unwrap();
    assert_eq!(reset.reset_seconds, STOP.as_secs_f64());
    assert_eq!(reset.member.serial, old.serial);
    assert_ne!(reset.member.pid, old.pid);
    assert_eq!(host.launches, [5554, 5554]);
}

#[test]
fn reset_reaps_failed_replacements() {
    for reason in [
        "emulator registration",
        "running adb server",
        "snapshot load",
        "journal verification",
        "prepared marker verification",
    ] {
        let mut host = Fake::new(true);
        let old = host.up(1).unwrap().started.remove(0);
        match reason {
            "emulator registration" => host.failure = Failure::Unregistered,
            "running adb server" => host.failure = Failure::Boot,
            "snapshot load" => host.bad_load_on = Some(2),
            "journal verification" => *host.device.lock().unwrap() = Device::new(),
            _ => host.device.lock().unwrap().marker = "v1:1".into(),
        }
        let error = orchestration::reset(&mut host, &old.serial).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(host.launches, [5554, 5554]);
        assert!(host.children.borrow().is_empty());
        assert!(host.avd().running.is_empty());
        let events = host.events();
        assert_eq!(events.iter().filter(|&&e| e == "exit").count(), 2);
    }
}

#[test]
fn down_and_reset_leave_writable_instances_alone() {
    let mut host = Fake::new(true);
    let report = host.up(2).unwrap();
    let writable = &report.started[0];
    let args = host.args.get_mut(&writable.pid).unwrap();
    args.truncate(args.len() - 2);
    assert!(orchestration::reset(&mut host, &writable.serial).is_err());
    let down = orchestration::down(&host, NAME, STOP).unwrap();
    assert!(down.failed.is_empty());
    assert_eq!(down.stopped.len(), 1);
    assert_eq!(down.skipped.len(), 1);
    assert_eq!(down.skipped[0].pid, writable.pid);
    assert_eq!(host.avd().running[0].pid, writable.pid);
}

#[test]
fn down_continues_after_a_stop_error() {
    let mut host = Fake::new(true);
    host.up(2).unwrap();
    let running = host.avd().running;
    host.exit_error = Some(running[0].pid);
    let down = orchestration::down(&host, NAME, STOP).unwrap();
    assert!(down.skipped.is_empty());
    assert_eq!(down.failed.len(), 1);
    assert_eq!(down.failed[0].serial, running[0].serial);
    assert_eq!(down.failed[0].pid, running[0].pid);
    assert_eq!(down.failed[0].reason, "exit check failed");
    assert_eq!(down.stopped.len(), 1);
    assert_eq!(down.stopped[0].pid, running[1].pid);
}

#[test]
fn down_reports_every_timeout() {
    let mut host = Fake::new(true);
    host.ignore_term = true;
    host.up(2).unwrap();
    let running = host.avd().running;
    let down = orchestration::down(&host, NAME, Duration::ZERO).unwrap();
    assert!(down.skipped.is_empty());
    assert!(down.stopped.is_empty());
    assert_eq!(down.failed.len(), 2);
    for (failure, inst) in down.failed.iter().zip(&running) {
        assert_eq!(failure.serial, inst.serial);
        assert_eq!(failure.pid, inst.pid);
        assert_eq!(failure.reason, "timed out waiting for emulator exit");
    }
    assert_eq!(host.avd().running, running);
}

#[test]
fn prepare_reaps_its_child_even_without_registration() {
    let mut host = Fake::new(false);
    host.failure = Failure::Unregistered;
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("timed out waiting for emulator registration"));
    assert!(!error.contains("failed to stop"));
    assert_eq!(host.events(), ["cold", "exit"]);
    assert!(host.children.borrow().is_empty());
}

#[test]
fn silent_adb_during_on_leaves_no_prepared_marker() {
    let mut host = Fake::new(true);
    host.failure = Failure::Silent(slim::LIMIT);
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("slimming"));
    assert!(error.contains("adb deadline exceeded"));
    host.failure = Failure::None;
    assert_unprepared(&mut host);
}

#[test]
fn silent_adb_during_verification_stops_the_member() {
    for (budget, phase) in [
        (slim::LIMIT, "journal verification"),
        (adb::LIMIT, "guest uptime"),
    ] {
        let mut host = Fake::new(true);
        host.failure = Failure::Silent(budget);
        let report = host.up(1).unwrap();
        assert!(report.started.is_empty());
        let failure = report.failed.unwrap();
        assert!(failure.contains(phase));
        assert!(failure.contains("adb deadline exceeded"));
        assert!(host.avd().running.is_empty());
        assert!(host.events().contains(&"exit"));
    }
}

#[test]
fn silent_adb_during_reset_leaves_the_old_member_running() {
    let mut host = Fake::new(true);
    let old = host.up(1).unwrap().started.remove(0);
    host.failure = Failure::Silent(adb::LIMIT);
    let error = orchestration::reset(&mut host, &old.serial).unwrap_err();
    assert!(error.to_string().contains("old transport"));
    assert!(error.to_string().contains("adb deadline exceeded"));
    assert_eq!(host.launches, [5554]);
    assert_eq!(host.avd().running[0].pid, old.pid);
}

#[test]
fn missing_adb_server_refuses_guest_readiness() {
    let mut host = Fake::new(true);
    host.boot = false;
    let failure = host.up(1).unwrap().failed.unwrap();
    assert!(failure.contains("read-only launch"));
    assert!(failure.contains("running adb server"));
    assert!(host.avd().running.is_empty());
}

#[test]
fn unknown_engine_is_refused_before_guest_access() {
    let mut host = Fake::new(true);
    host.bad_engine = true;
    let failure = host.up(1).unwrap().failed.unwrap();
    assert!(failure.contains("classic qemu"));
    assert_eq!(host.events(), ["member", "exit"]);
    let mut other = Fake::new(true);
    other.up(1).unwrap();
    let mut inst = other.avd().running.remove(0);
    inst.exe = other.f.qemu.with_file_name("unknown-engine");
    assert!(!proof::classic(other.paths(), &inst));
}

#[test]
fn reset_stops_replacement_with_reused_transport() {
    let mut host = Fake::new(true);
    host.reuse_id = true;
    let old = host.up(1).unwrap().started.remove(0);
    let error = orchestration::reset(&mut host, &old.serial).unwrap_err();
    assert!(error.to_string().contains("fresh transport"));
    assert!(host.avd().running.is_empty());
    assert_eq!(host.events().last(), Some(&"exit"));
}

#[test]
fn incompatible_template_or_active_writer_prevents_launch() {
    let mut host = Fake::new(false);
    assert!(host.up(1).unwrap_err().to_string().contains("missing"));
    let boot = snapshot(&host.f.root);
    fs::write(boot.join("hardware.ini"), "hw.cpu.ncore=2").unwrap();
    assert!(host.up(1).unwrap_err().to_string().contains("unknown"));
    fs::write(boot.join("hardware.ini"), "hw.cpu.ncore=4").unwrap();
    assert!(host.up(1).unwrap_err().to_string().contains("stale"));
    assert!(host.launches.is_empty());
    snapshot(&host.f.root);
    host.device.lock().unwrap().prepared();
    host.up(1).unwrap();
    let error = host.prepare().unwrap_err().to_string();
    assert!(error.contains("stopped"));
    assert_eq!(host.launches.len(), 1);
}

#[test]
fn writable_or_unknown_instance_blocks_prepare_up_and_reset() {
    let mut host = Fake::new(true);
    let report = host.up(2).unwrap();
    let writer = &report.started[0];
    let other = &report.started[1];
    let args = host.args.get_mut(&writer.pid).unwrap();
    args.truncate(args.len() - 2);
    let identity = format!("{} pid {}", writer.serial, writer.pid);
    for _ in 0..2 {
        let prepare = host.prepare().unwrap_err().to_string();
        let up = host.up(1).unwrap().failed.unwrap();
        let reset = orchestration::reset(&mut host, &other.serial).unwrap_err();
        for message in [prepare, up, reset.to_string()] {
            assert!(message.contains(&identity), "{message}");
        }
        assert_eq!(host.launches, [5554, 5556]);
        assert_eq!(host.avd().running.len(), 2);
        host.args.remove(&writer.pid);
    }
}

#[test]
fn reset_rechecks_for_writers_after_the_old_member_exits() {
    let mut host = Fake::new(true);
    let report = host.up(2).unwrap();
    let survivor = &report.started[0];
    let old = &report.started[1];
    host.failure = Failure::WriterAfterStop;
    let error = orchestration::reset(&mut host, &old.serial).unwrap_err();
    let identity = format!("{} pid {}", survivor.serial, survivor.pid);
    assert!(error.to_string().contains(&identity));
    assert_eq!(host.launches, [5554, 5556]);
    let running = host.avd().running;
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].pid, survivor.pid);
}

#[test]
fn applied_requires_live_disabled_user_and_the_expected_originals() {
    use crate::{Journal, Package, Phase, SlimReport};

    let name = "com.android.bips";
    let journal = |original| Journal {
        state: Phase::Applied,
        originals: [(name, original)].into(),
    };
    let mut report = SlimReport {
        journal: Some(journal(1)),
        installed: Some(Default::default()),
        ..SlimReport::default()
    };
    assert!(proof::disabled(&report, None).is_err());
    for (enabled, user_override) in [(true, 3), (false, 2), (false, 3)] {
        let package = Package {
            enabled,
            user_override,
        };
        report.installed = Some([(name, package)].into());
        let check = proof::disabled(&report, Some(&journal(1)));
        assert_eq!(check.is_ok(), !enabled && user_override == 3);
        assert!(proof::disabled(&report, Some(&journal(0))).is_err());
    }
}

#[test]
fn automatic_start_adds_only_the_remaining_capacity() {
    let mut host = Fake::new(true);
    host.up(2).unwrap();
    let count = Count::Auto;
    let mode = Pressure::Normal;
    let memory = Memory::Estimate;
    let report = orchestration::up(&mut host, NAME, "ci", false, count, mode, memory).unwrap();
    assert_eq!(report.started.len(), 2);
    assert_eq!(host.avd().running.len(), 4);
}
