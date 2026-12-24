use super::{Backend, Pass, WatchEvent, Watcher, dirs};
use crate::{
    Device, DeviceSets, Result, Simctl,
    disk::dir::Dir,
    launchd::{Session, Timeouts, managed},
};
use leansim_core::Profile;
use std::{sync::Arc, time::Duration};

pub(super) fn preslim(session: &Session, profile: &Profile) -> Result<usize> {
    let d = session.device();
    if d.state != "Shutdown" || !session.persistent() || !super::plain(d) {
        return Ok(0);
    }
    let desired = profile.desired_for(d.platform);
    if desired.is_empty() {
        return Ok(0);
    }
    let added = session.seed_store(&managed(&desired)?)?;
    let off = session.slimmable_only(session.stored_disabled()?);
    session.remember(&off, &|_| {});
    Ok(added)
}

struct Apple<'a> {
    simctl: &'a Simctl,
    sets: &'a DeviceSets,
    profile: &'a Profile,
    timeouts: Timeouts,
}
impl Apple<'_> {
    fn session<'a>(&self, simctl: &'a Simctl, d: &Device, pin: Arc<Dir>) -> Result<Session<'a>> {
        let mut s = Session::listed(simctl, self.sets, d.clone(), self.timeouts)?;
        s.pinned = Some(pin);
        s.watching = true;
        Ok(s)
    }
}

impl Backend for Apple<'_> {
    fn list(&self) -> Result<Vec<Device>> {
        self.sets.list(&self.simctl.bounded(self.timeouts.boot))
    }
    fn current(&self, d: &Device, pass: &Pass) -> Result<Device> {
        let tool = self
            .simctl
            .bounded(self.timeouts.spawn)
            .with_cancel(pass.cancel.clone());
        let current = self
            .sets
            .find_pinned(&d.udid, &d.set, |token| tool.list_devices(token))?;
        self.sets.check_path(&current)?;
        Ok(current)
    }
    fn preslim(&self, d: &Device, pass: &Pass) -> Result<usize> {
        let tool = self
            .simctl
            .bounded(self.timeouts.boot)
            .with_cancel(pass.cancel.clone());
        preslim(&self.session(&tool, d, pass.pin.clone())?, self.profile)
    }
    fn slim(&self, d: &Device, pass: &Pass, report: &dyn Fn(&str)) -> Result<()> {
        let tool = self
            .simctl
            .bounded(self.timeouts.boot)
            .with_cancel(pass.cancel.clone());
        self.session(&tool, d, pass.pin.clone())?
            .no_reboot(self.profile, report)
            .map(drop)
    }
}

pub fn watch(
    simctl: &Simctl,
    sets: &DeviceSets,
    profile: &Profile,
    timeouts: Timeouts,
    interval: Duration,
    output: &(dyn Fn(&str, Option<WatchEvent>) + Sync),
) -> Result<()> {
    sets.validate()?;
    let backend = Apple {
        simctl,
        sets,
        profile,
        timeouts,
    };
    Watcher {
        backend: &backend,
        stop: &|| crate::simctl::check_cancelled().is_err() || sets.validate().is_err(),
        report: &|msg| output(msg, None),
        events: &|event| output("", Some(event)),
        state: Default::default(),
    }
    .run(
        dirs::set_dirs(sets),
        if interval.is_zero() {
            super::DEFAULT_INTERVAL
        } else {
            interval
        },
    );
    sets.validate()
}

#[test]
fn only_set_notifications_scan_seed_and_live_pass() {
    use crate::fs_writes::fixtures::{Excluded, Temp};
    use serde_json::json;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    const ID: &str = "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA";
    let root = Temp::new();
    root.write(&format!("{ID}/data/marker"), "");
    let (_outside, sets) = Excluded::pool(&root.0);
    let token = root.0.display().to_string();
    assert_eq!(dirs::set_dirs(&sets), [(root.0.clone(), token.clone())]);
    let boot = Arc::new(AtomicBool::new(false));
    let booted = boot.clone();
    let disabled = AtomicBool::new(false);
    let tool = Simctl::fake(&root.0, move |set, args| {
        assert_eq!(set, token);
        let live = booted.load(Ordering::Acquire);
        match args {
            ["list","devices","-j"]=>return Ok(json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{
                "udid":ID, "dataPath":format!("{set}/{ID}/data"),"isAvailable":true,"state":if live {"Booted"} else {"Shutdown"}
            }]}}).to_string().into_bytes()),
            ["list","runtimes","-j"]=>return Ok(b"{}".to_vec()),
            ["bootstatus",ID] if live=>(),
            ["spawn",ID,"launchctl","print-disabled","system"] if live=>{
                if disabled.load(Ordering::Acquire) {return Ok(br#""com.apple.searchd" => disabled"#.to_vec())}
            }
            ["spawn",ID,"launchctl","list"] if live=>(),
            ["spawn",ID,"launchctl","disable","system/com.apple.searchd"] if live=>disabled.store(true,Ordering::Release),
            ["spawn",ID,"launchctl","bootout","system/com.apple.searchd"] if live=>(),
            _=>panic!("unexpected simctl {args:?}"),
        }
        Ok(vec![])
    });
    let profile = Profile {
        keep: leansim_core::catalog()
            .slimmable()
            .iter()
            .filter(|l| *l != "com.apple.searchd")
            .cloned()
            .collect(),
        ..Default::default()
    };
    let backend = Apple {
        simctl: &tool,
        sets: &sets,
        profile: &profile,
        timeouts: Timeouts {
            boot: super::DEFAULT_INTERVAL,
            spawn: super::DEFAULT_INTERVAL,
        },
    };
    let results = Mutex::new(Vec::new());
    let watcher = Watcher {
        backend: &backend,
        stop: &|| false,
        report: &|_| {},
        state: Default::default(),
        events: &|ev| {
            assert_eq!(ev.udid, ID);
            assert_eq!(ev.set, root.0.to_str().unwrap());
            results.lock().unwrap().push(ev.event.to_owned());
        },
    };
    std::thread::scope(|scope| watcher.scan(scope));
    assert!(
        root.0
            .join(format!(
                "com.apple.CoreSimulator.SimDevice.{ID}/disabled.plist"
            ))
            .exists()
    );
    boot.store(true, Ordering::Release);
    std::thread::scope(|scope| watcher.scan(scope));
    assert!(results.lock().unwrap().iter().any(|e| e == "slimmed"));
}

#[test]
fn live_pass_checks_the_same_boot_before_reporting_failure() {
    use crate::{
        Error,
        fs_writes::fixtures::{Excluded, Temp},
    };
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };
    const ID: &str = "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA";
    const SIGNAL: &str = "Child process terminated with signal 15: Terminated";
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Shutdown,
        ShuttingDown,
        Deleted,
        Recreated,
        Reboot,
        SameBoot,
        Unknown,
        Matched,
    }
    use Case::*;

    for case in [
        Shutdown,
        ShuttingDown,
        Deleted,
        Recreated,
        Reboot,
        SameBoot,
        Unknown,
        Matched,
    ] {
        let root = Arc::new(Temp::new());
        root.write(&format!("{ID}/data/marker"), "");
        let (_outside, sets) = Excluded::pool(&root.0);
        let pool = root.clone();
        let listings = Arc::new(AtomicUsize::new(0));
        let calls = listings.clone();
        let live_reads = Arc::new(Mutex::new(Vec::new()));
        let reads = live_reads.clone();
        let tool = Simctl::fake(&root.0, move |set, args| {
            assert_eq!(set, pool.0.to_str().unwrap());
            if args[0] == "spawn" {
                reads.lock().unwrap().push(args[3].to_owned());
            }
            match args {
                ["list", "devices", "-j"] => {
                    // Initial scan, confirmations on either side of bootstatus, error recheck.
                    let n = calls.fetch_add(1, Ordering::Relaxed);
                    let state = match (case, n) {
                        (ShuttingDown, 2 | 3) => "Shutting Down",
                        (Shutdown, 3) => "Shutdown",
                        (Deleted, 3) => return Ok(br#"{"devices":{}}"#.to_vec()),
                        (Unknown, 3) => {
                            return Err(Error::Other("CoreSimulator unavailable".into()));
                        }
                        _ => "Booted",
                    };
                    Ok(serde_json::json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{
                        "udid":ID, "dataPath":format!("{set}/{ID}/data"), "isAvailable":true, "state":state
                    }]}}).to_string().into_bytes())
                }
                ["bootstatus", ID] => Ok(vec![]),
                ["spawn", ID, "launchctl", "print-disabled", "system"] => {
                    if case == Matched {
                        return Ok(br#""com.apple.searchd" => disabled"#.to_vec());
                    }
                    assert_ne!(case, ShuttingDown);
                    if case == Recreated {
                        pool.move_aside(&pool.0.join(ID).join("data"));
                        pool.write(&format!("{ID}/data/marker"), "new");
                    }
                    Err(Error::Simctl {
                        args: args.join(" "),
                        status: "exit status 143".into(),
                        output: SIGNAL.into(),
                    })
                }
                ["spawn", ID, "launchctl", "list"] if case == Matched => Ok(vec![]),
                _ => panic!("{case:?}: unexpected simctl {args:?}"),
            }
        });
        let profile = Profile {
            keep: leansim_core::catalog()
                .slimmable()
                .iter()
                .filter(|l| *l != "com.apple.searchd")
                .cloned()
                .collect(),
            ..Default::default()
        };
        let backend = Apple {
            simctl: &tool,
            sets: &sets,
            profile: &profile,
            timeouts: Timeouts {
                boot: super::DEFAULT_INTERVAL,
                spawn: super::DEFAULT_INTERVAL,
            },
        };
        let d = backend.list().unwrap().pop().unwrap();
        let pass = Arc::new(Pass {
            started: Instant::now(),
            boot: std::sync::OnceLock::from((42, 100, 0)),
            pin: super::eligible(&d).unwrap().unwrap(),
            cancel: Arc::default(),
        });
        let events = Mutex::new(vec![]);
        let watcher = Watcher {
            backend: &backend,
            stop: &|| false,
            report: &|_| {},
            events: &|ev| {
                events
                    .lock()
                    .unwrap()
                    .push((ev.event, ev.error.map(str::to_owned)))
            },
            state: Default::default(),
        };
        watcher
            .state
            .lock()
            .unwrap()
            .passes
            .insert(ID.into(), pass.clone());
        watcher.run_pass(d, &pass, |_| {
            Some((42, if case == Reboot { 101 } else { 100 }, 0))
        });
        let expected = match case {
            SameBoot | Unknown => (
                "failed",
                Some(format!(
                    "launchctl print-disabled: exit status 143: {SIGNAL}"
                )),
            ),
            Matched => {
                assert_eq!(*live_reads.lock().unwrap(), ["print-disabled", "list"]);
                ("slimmed", None)
            }
            _ => ("stopped", None),
        };
        assert_eq!(
            *events.lock().unwrap(),
            [("slimming", None), expected],
            "{case:?}"
        );
        assert_eq!(
            listings.load(Ordering::Relaxed),
            if case == Matched { 3 } else { 4 }
        );
        assert_eq!(
            watcher.state.lock().unwrap().passes.contains_key(ID),
            case == Matched
        );
    }
}
