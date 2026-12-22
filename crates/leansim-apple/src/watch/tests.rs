use super::*;
use crate::{
    DeviceSets, Error,
    fs_writes::create_profile,
    fs_writes::fixtures::{Temp, link, seed},
    launchd::{Runner, Session, Timeouts},
};
use leansim_core::{Platform, Profile, build_profile, catalog};
use std::sync::atomic::AtomicUsize;

const A: &str = "00000000-0000-0000-0000-00000000000A";
const B: &str = "00000000-0000-0000-0000-00000000000B";
const WAIT: Duration = Duration::from_secs(3);
fn device(root: &Temp, id: &str, state: &str) -> Device {
    seed(&root.0.join(id).join("data/marker"), "");
    if state == "Shutdown" {
        seed(&root.0.join(id).join("device.plist"), &plist(id, 1));
    }
    Device {
        udid: id.into(),
        name: String::new(),
        state: state.into(),
        platform: Platform::Ios,
        os_version: "26.5".into(),
        set: root.0.display().to_string(),
        data_path: root.0.join(id).join("data"),
        runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-26-5".into(),
    }
}

fn plist(id: &str, state: u8) -> String {
    format!(
        r#"<plist version="1.0"><dict><key>UDID</key><string>{id}</string><key>isDeleted</key><false/><key>runtime</key><string>com.apple.CoreSimulator.SimRuntime.iOS-26-5</string><key>state</key><integer>{state}</integer></dict></plist>"#
    )
}

#[test]
fn delayed_device_plist_and_wrong_identity() {
    let root = Temp::new();
    let path = root.0.join(A);
    let file = path.join("device.plist");
    for id in [B, "booted", "all"] {
        seed(&file, &plist(id, 1));
        assert!(dirs::read_device(&path, root.0.to_str().unwrap()).is_none());
    }
    seed(&file, "<plist>");
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(30));
            seed(&file, &plist(A, 0));
            thread::sleep(Duration::from_millis(50));
            seed(&file, &plist(A, 1));
        });
        assert_eq!(
            dirs::wait_for_device(&path, root.0.to_str().unwrap(), || false),
            Some(device(&root, A, "Shutdown"))
        );
    });
    crate::fs_writes::fixtures::mode(&file, 0o664);
    assert!(!dirs::changed_since_shutdown(
        &path,
        root.0.to_str().unwrap()
    ));
    seed(&file, &plist(A, 3));
    assert!(matches!(
        dirs::read_device(&path, root.0.to_str().unwrap()),
        Some(crate::device::WatchHint::Fallback)
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn directory_baseline_recreation_and_reattachment() {
    let root = Temp::new();
    let set = root.0.join("devices");
    let missing = root.0.join("missing");
    seed(&set.join("OLD/data"), "");
    let stop = AtomicBool::new(false);
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| {
            dirs::watch(
                vec![
                    (set.clone(), "default".into()),
                    (missing.clone(), "testing".into()),
                ],
                Duration::from_millis(10),
                || stop.load(Ordering::Relaxed) || start.elapsed() > WAIT * 3,
                |p, s| tx.send((p, s)).unwrap(),
            )
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        let expect = |p: PathBuf, s: &str| {
            seed(&p.join("data"), "");
            assert_eq!(rx.recv_timeout(WAIT).unwrap(), (p, s.to_owned()));
        };
        expect(set.join("NEW"), "default");
        root.move_aside(&set.join("NEW"));
        thread::sleep(Duration::from_millis(50));
        expect(set.join("NEW"), "default");
        expect(missing.join("CLONE"), "testing");
        stop.store(true, Ordering::Release);
    });
}

#[cfg(target_os = "macos")]
#[test]
fn renamed_set_reattaches() {
    let root = Temp::new();
    let set = root.0.join("devices");
    seed(&set.join("OLD/data"), "");
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let start = Instant::now();
            let seen = AtomicBool::new(false);
            dirs::watch(
                vec![(set.clone(), "default".into())],
                Duration::from_millis(10),
                || seen.load(Ordering::Relaxed) || start.elapsed() > WAIT,
                |p, _| {
                    tx.send(p).unwrap();
                    seen.store(true, Ordering::Relaxed);
                },
            );
        });
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        root.move_aside(&set);
        seed(&set.join("OLD/data"), "");
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), set.join("OLD"));
    });
}

#[test]
fn preslim_only_adds_missing_managed_disables() {
    let root = Temp::new();
    let d = device(&root, A, "Shutdown");
    let profile = build_profile(None, "store,icloud", "").unwrap();
    let excepted = &catalog().category("store").unwrap().labels[0];
    let file = root.0.join(format!(
        "com.apple.CoreSimulator.SimDevice.{A}/disabled.plist"
    ));
    seed(
        &file,
        &format!(
            r#"<plist version="1.0"><dict><key>{excepted}</key><true/><key>com.example.runtime-own</key><false/></dict></plist>"#
        ),
    );
    let desired = profile.desired_for(Platform::Ios);
    assert_eq!(preslim(&root.0, &d, &profile).unwrap(), desired.len());
    let entries = plist::Value::from_file(&file)
        .unwrap()
        .into_dictionary()
        .unwrap();
    assert_eq!(entries.len(), desired.len() + 2);
    for label in desired.iter().chain([excepted]) {
        assert_eq!(entries[label].as_boolean(), Some(true));
    }
    assert_eq!(entries["com.example.runtime-own"].as_boolean(), Some(false));
    assert_eq!(preslim(&root.0, &d, &profile).unwrap(), 0);
}

#[test]
fn skips_old_runtime_booted_legacy_and_aliases() {
    let root = Temp::new();
    let mut old = device(&root, A, "Shutdown");
    old.os_version = "18.3".into();
    let legacy = device(&root, B, "Shutdown");
    seed(&legacy.data_path.join("Library/simslim/auto.json"), "{}");
    for d in [
        old,
        device(&root, A, "Booted"),
        legacy,
        device(&root, "all", "Shutdown"),
        device(&root, "booted", "Shutdown"),
    ] {
        assert_eq!(preslim(&root.0, &d, &Profile::default()).unwrap(), 0);
        assert!(
            !root
                .0
                .join(format!("com.apple.CoreSimulator.SimDevice.{}", d.udid))
                .exists()
        );
    }
}

#[test]
fn wizard_write_roundtrip_and_refuses_existing_names() {
    let root = Temp::new();
    let path = root.0.join("my-profile.json");
    let p = leansim_core::SlimProfile {
        except: vec!["siri".into()],
        ..Default::default()
    };
    create_profile(&path, &p).unwrap();
    assert!(create_profile(&path, &Default::default()).is_err());
    let alias = root.0.join("alias");
    link(&alias, &path);
    assert!(create_profile(&alias, &Default::default()).is_err());
    assert!(
        build_profile(Some(&path), "", "")
            .unwrap()
            .except_categories
            .contains("siri")
    );
}

type Slim<'a> = dyn Fn(&Device, &AtomicBool, &dyn Fn(&str)) -> Result<()> + Sync + 'a;
struct Fake<'a> {
    devices: Mutex<Vec<Device>>,
    slim: &'a Slim<'a>,
    seed: &'a (dyn Fn(&Device, &AtomicBool) -> Result<usize> + Sync),
}
impl Backend for Fake<'_> {
    fn list(&self) -> Result<Vec<Device>> {
        Ok(self.devices.lock().unwrap().clone())
    }
    fn current(&self, d: &Device, _: &Pass) -> Result<Device> {
        self.list()?
            .into_iter()
            .find(|now| now.udid == d.udid && now.set == d.set)
            .ok_or_else(|| Error::NoSuchDevice(d.udid.clone()))
    }
    fn preslim(&self, d: &Device, pass: &Pass) -> Result<usize> {
        (self.seed)(d, &pass.cancel)
    }
    fn slim(&self, d: &Device, pass: &Pass, report: &dyn Fn(&str)) -> Result<()> {
        (self.slim)(d, &pass.cancel, report)
    }
}
fn scan(w: &Watcher<'_>, f: &Fake<'_>, devices: Vec<Device>) {
    *f.devices.lock().unwrap() = devices;
    thread::scope(|scope| w.scan(scope));
}

#[test]
fn one_live_pass_per_boot_retry_and_progress() {
    let root = Temp::new();
    let boot = device(&root, A, "Booted");
    let down = device(&root, B, "Shutdown");
    let attempts = AtomicUsize::new(0);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|_, _| Ok(0),
        slim: &|d, _, report| {
            assert_eq!(d.udid, A);
            if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(Error::Other("launchctl disable failed".into()));
            }
            report("Leaving 3 services disabled beyond this profile.");
            Ok(())
        },
    };
    let events = Mutex::new(vec![]);
    let lines = Mutex::new(vec![]);
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|msg| lines.lock().unwrap().push(msg.to_owned()),
        events: &|e| events.lock().unwrap().push(e.event),
        state: Mutex::default(),
    };
    for _ in 0..3 {
        scan(&w, &f, vec![boot.clone(), down.clone()]);
    }
    scan(&w, &f, vec![device(&root, A, "Shutdown")]);
    scan(&w, &f, vec![boot]);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "slimming", "failed", "slimming", "slimmed", "slimming", "slimmed"
        ]
    );
    assert!(lines.lock().unwrap().contains(&format!(
        "watch: {A}: Leaving 3 services disabled beyond this profile."
    )));
}

#[test]
fn seed_retries_only_on_error_or_next_shutdown_or_recreation() {
    let root = Temp::new();
    let seeds = AtomicUsize::new(0);
    let f = Fake {
        devices: Mutex::default(),
        slim: &|_, _, _| Ok(()),
        seed: &|d, _| {
            assert_eq!(d.state, "Shutdown");
            if seeds.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(Error::Other("read-only store".into()));
            }
            Ok(3)
        },
    };
    let events = Mutex::new(vec![]);
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|e| events.lock().unwrap().push(e.event),
        state: Mutex::default(),
    };
    for state in [
        "Shutting Down",
        "Shutdown",
        "Shutdown",
        "Shutdown",
        "Booted",
        "Shutdown",
        "Shutdown",
    ] {
        scan(&w, &f, vec![device(&root, A, state)]);
    }
    scan(&w, &f, vec![]);
    scan(&w, &f, vec![device(&root, A, "Shutdown")]);
    assert_eq!(seeds.load(Ordering::Relaxed), 4);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "slimmed_before_boot",
            "slimming",
            "slimmed",
            "slimmed_before_boot",
            "slimmed_before_boot"
        ]
    );
}

#[test]
fn seed_that_lost_the_boot_race_is_not_announced() {
    let root = Temp::new();
    let f = Fake {
        devices: Mutex::default(),
        slim: &|_, _, _| unreachable!(),
        seed: &|_, _| {
            seed(&root.0.join(A).join("device.plist"), &plist(A, 3));
            Ok(1)
        },
    };
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|line| assert!(line.contains("booted before")),
        events: &|_| panic!(),
        state: Mutex::default(),
    };
    scan(&w, &f, vec![device(&root, A, "Shutdown")]);
}

#[test]
fn superseded_success_or_failure_cannot_clear_new_boot() {
    let root = Temp::new();
    for deleted in [false, true] {
        let calls = AtomicUsize::new(0);
        let (release, held) = mpsc::channel();
        let held = Mutex::new(held);
        let (send, recv) = mpsc::channel();
        let boot = device(&root, A, "Booted");
        let f = Fake {
            devices: Mutex::new(vec![boot.clone()]),
            seed: &|_, _| Ok(0),
            slim: &|_, cancel, _| {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    send.send("running").unwrap();
                    held.lock().unwrap().recv_timeout(WAIT).unwrap();
                    assert!(cancel.load(Ordering::Acquire));
                    if deleted {
                        return Err(Error::Other("late failure".into()));
                    }
                }
                Ok(())
            },
        };
        let w = Watcher {
            backend: &f,
            stop: &|| false,
            report: &|_| {},
            events: &|e| send.send(e.event).unwrap(),
            state: Mutex::default(),
        };
        let expect = |s| assert_eq!(recv.recv_timeout(WAIT).unwrap(), s);
        thread::scope(|scope| {
            w.scan(scope);
            expect("slimming");
            expect("running");
            scan(
                &w,
                &f,
                if deleted {
                    vec![]
                } else {
                    vec![device(&root, A, "Shutdown")]
                },
            );
            scan(&w, &f, vec![boot.clone()]);
            expect("slimming");
            expect("slimmed");
            release.send(()).unwrap();
            expect("stopped");
        });
        scan(&w, &f, vec![boot]);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }
}

#[test]
fn cancellation_waits_for_in_flight_pass() {
    let root = Temp::new();
    let stop = AtomicBool::new(false);
    let (release, held) = mpsc::channel();
    let held = Mutex::new(held);
    let (send, recv) = mpsc::channel();
    let f = Fake {
        devices: Mutex::new(vec![device(&root, A, "Booted")]),
        seed: &|_, _| unreachable!(),
        slim: &|_, cancel, _| {
            send.send("started").unwrap();
            held.lock().unwrap().recv_timeout(WAIT).unwrap();
            assert!(cancel.load(Ordering::Acquire));
            Err(Error::Other("signal: killed".into()))
        },
    };
    let w = Watcher {
        backend: &f,
        stop: &|| stop.load(Ordering::Acquire),
        report: &|_| {},
        events: &|e| assert_ne!(e.event, "failed"),
        state: Mutex::default(),
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            w.run(vec![], Duration::from_secs(60));
            send.send("returned").unwrap();
        });
        assert_eq!(recv.recv_timeout(WAIT).unwrap(), "started");
        stop.store(true, Ordering::Release);
        assert!(recv.recv_timeout(Duration::from_millis(150)).is_err());
        release.send(()).unwrap();
        assert_eq!(recv.recv_timeout(WAIT).unwrap(), "returned");
    });
}

#[test]
fn live_pass_pins_set_and_stops_spawning_when_cancelled() {
    struct FakeSimctl {
        cancel: AtomicBool,
        set: String,
        calls: Mutex<Vec<String>>,
    }
    impl Runner for FakeSimctl {
        fn cancel_flag(&self) -> Option<&AtomicBool> {
            Some(&self.cancel)
        }
        fn confirm(&self, _: &DeviceSets, d: &Device, _: Duration) -> Result<Device> {
            Ok(d.clone())
        }
        fn launchd_alive(&self, _: &str) -> Result<Option<bool>> {
            unreachable!()
        }
        fn run(&self, set: &str, args: &[&str], _: Duration) -> Result<Vec<u8>> {
            assert_eq!(set, self.set);
            assert_eq!(args[1], A);
            self.calls.lock().unwrap().push(args.join(" "));
            match args {
                ["bootstatus", _] => {}
                ["spawn", _, "launchctl", "print-disabled", "system"]
                | ["spawn", _, "launchctl", "list"] => {}
                [
                    "spawn",
                    _,
                    "launchctl",
                    "disable",
                    "system/com.apple.searchd",
                ] => self.cancel.store(true, Ordering::Release),
                _ => panic!("unexpected command {args:?}"),
            }
            Ok(vec![])
        }
    }
    let root = Temp::new();
    let fake = FakeSimctl {
        cancel: AtomicBool::new(false),
        set: root.0.display().to_string(),
        calls: Mutex::default(),
    };
    let profile = Profile {
        keep: catalog()
            .slimmable()
            .iter()
            .filter(|l| *l != "com.apple.searchd")
            .cloned()
            .collect(),
        ..Default::default()
    };
    for id in ["booted", "all", A] {
        let mut d = device(&root, id, "Booted");
        d.runtime_id.clear();
        let mut pass = session(&root.0, &d, &fake);
        assert!(pass.no_reboot(&profile, &|_| {}).is_err());
    }
    assert_eq!(fake.calls.lock().unwrap().len(), 4);
}

fn session<'a>(root: &'a std::path::Path, d: &Device, runner: &'a dyn Runner) -> Session<'a> {
    let mut session = Session::resolved(
        d.clone(),
        &DeviceSets::only(vec![d.set.clone()]).unwrap(),
        runner,
        Timeouts {
            boot: WAIT,
            spawn: WAIT,
        },
        root,
        Instant::now(),
    );
    session.watching = true;
    session.pinned = crate::disk::open_data(d).ok().map(Into::into);
    session
}
struct Shutdown;
impl Runner for Shutdown {
    fn confirm(&self, _: &DeviceSets, d: &Device, _: Duration) -> Result<Device> {
        Ok(d.clone())
    }
    fn launchd_alive(&self, _: &str) -> Result<Option<bool>> {
        unreachable!()
    }
    fn run(&self, _: &str, _: &[&str], _: Duration) -> Result<Vec<u8>> {
        panic!("offline pass spawned a live command")
    }
}
fn preslim(root: &std::path::Path, d: &Device, p: &Profile) -> Result<usize> {
    backend::preslim(&session(root, d, &Shutdown), p)
}

#[test]
fn legacy_devices_are_skipped_even_with_damaged_files() {
    for path in [
        "simslim/auto.json",
        "job-fixtures/dev.simslim.auto.job.plist",
    ] {
        let root = Temp::new();
        let d = device(&root, A, "Booted");
        seed(&d.data_path.join("Library").join(path), "corrupt");
        let f = Fake {
            devices: Mutex::default(),
            slim: &|_, _, _| panic!(),
            seed: &|_, _| panic!(),
        };
        let w = Watcher {
            backend: &f,
            stop: &|| false,
            report: &|_| panic!(),
            events: &|_| panic!(),
            state: Mutex::default(),
        };
        scan(&w, &f, vec![d]);
        scan(&w, &f, vec![device(&root, A, "Shutdown")]);
    }
}
#[test]
fn oversized_store_and_recreated_device_are_not_written() {
    let root = Temp::new();
    let d = device(&root, A, "Shutdown");
    let file = root.0.join(format!(
        "com.apple.CoreSimulator.SimDevice.{A}/disabled.plist"
    ));
    let bytes = vec![b' '; (1 << 20) + 1];
    seed(&file, std::str::from_utf8(&bytes).unwrap());
    let session = session(&root.0, &d, &Shutdown);
    assert!(backend::preslim(&session, &Profile::default()).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    root.move_aside(&d.data_path);
    seed(&d.data_path.join("other"), "");
    seed(&file, "<plist version=\"1.0\"><dict/></plist>");
    assert!(backend::preslim(&session, &Profile::default()).is_err());
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "<plist version=\"1.0\"><dict/></plist>"
    );
}

#[test]
fn a_boot_cancels_pending_seed_and_suppresses_its_late_result() {
    let root = Temp::new();
    let down = device(&root, A, "Shutdown");
    let boot = device(&root, A, "Booted");
    let (started, rx) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|_, cancel| {
            started.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(WAIT).unwrap();
            assert!(cancel.load(Ordering::Acquire));
            Ok(1)
        },
        slim: &|_, cancel, _| {
            assert!(!cancel.load(Ordering::Acquire));
            Ok(())
        },
    };
    let events = Mutex::new(vec![]);
    let watcher = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|e| events.lock().unwrap().push(e.event),
        state: Mutex::default(),
    };
    thread::scope(|scope| {
        scope.spawn(|| watcher.seed(&down));
        rx.recv_timeout(WAIT).unwrap();
        scan(&watcher, &f, vec![boot]);
        release.send(()).unwrap();
    });
    assert_eq!(*events.lock().unwrap(), ["slimming", "slimmed"]);
}

#[test]
fn wizard_concurrent_creators_cannot_overwrite_each_other() {
    let root = Temp::new();
    let path = root.0.join("race.json");
    let start = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        let jobs = ["first", "second"].map(|name| {
            let path = &path;
            let start = &start;
            scope.spawn(move || {
                let profile = leansim_core::SlimProfile {
                    name: name.into(),
                    ..Default::default()
                };
                start.wait();
                (create_profile(path, &profile), profile.to_json())
            })
        });
        let mut winners = 0;
        for job in jobs {
            let (result, bytes) = job.join().unwrap();
            match result {
                Ok(()) => {
                    winners += 1;
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
                }
                Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists),
            }
        }
        assert_eq!(winners, 1);
    });
}

#[test]
fn stale_listing_and_transient_errors_do_not_stop_newer_work() {
    let root = Temp::new();
    let down = device(&root, A, "Shutdown");
    let (started, rx) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|_, cancel| {
            started.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(WAIT).unwrap();
            assert!(!cancel.load(Ordering::Acquire));
            Ok(1)
        },
        slim: &|_, _, _| panic!("stale boot"),
    };
    let events = Mutex::new(vec![]);
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|e| events.lock().unwrap().push(e.event),
        state: Mutex::default(),
    };
    let before = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| w.seed(&down));
        rx.recv_timeout(WAIT).unwrap();
        w.reconcile(scope, before, vec![], |_| None);
        w.reconcile(scope, before, vec![device(&root, A, "Booted")], |_| None);
        let mut unreadable = down.clone();
        unreadable.data_path = root.0.join("unreadable");
        w.reconcile(scope, Instant::now(), vec![unreadable], |_| None);
        release.send(()).unwrap();
    });
    assert_eq!(*events.lock().unwrap(), ["slimmed_before_boot"]);
}

#[test]
fn slow_seed_does_not_block_other_devices() {
    let root = Temp::new();
    let (tx, rx) = mpsc::channel();
    let rx = Mutex::new(rx);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|d, _| {
            if d.udid == A {
                rx.lock().unwrap().recv_timeout(WAIT).unwrap()
            } else {
                tx.send(()).unwrap()
            }
            Ok(0)
        },
        slim: &|_, _, _| panic!(),
    };
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|_| {},
        state: Mutex::default(),
    };
    scan(
        &w,
        &f,
        vec![device(&root, A, "Shutdown"), device(&root, B, "Shutdown")],
    );
}

#[test]
fn changed_process_start_between_ticks_is_a_new_boot() {
    let root = Temp::new();
    let d = device(&root, A, "Booted");
    let calls = AtomicUsize::new(0);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|_, _| panic!(),
        slim: &|_, _, _| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
    };
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|_| {},
        state: Mutex::default(),
    };
    for stamp in [Some(1), None, Some(1), Some(2)] {
        thread::scope(|scope| {
            w.reconcile(scope, Instant::now(), vec![d.clone()], |_| {
                stamp.map(|s| (12, s, 0))
            })
        });
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn reboot_after_an_unknown_first_identity_is_a_new_boot() {
    let root = Temp::new();
    let d = device(&root, A, "Booted");
    let calls = AtomicUsize::new(0);
    let f = Fake {
        devices: Mutex::default(),
        seed: &|_, _| panic!(),
        slim: &|_, _, _| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
    };
    let w = Watcher {
        backend: &f,
        stop: &|| false,
        report: &|_| {},
        events: &|_| {},
        state: Mutex::default(),
    };
    for stamp in [None, Some(1), Some(1), Some(2)] {
        thread::scope(|scope| {
            w.reconcile(scope, Instant::now(), vec![d.clone()], |_| {
                stamp.map(|s| (12, s, 0))
            })
        });
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}
