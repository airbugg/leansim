use super::*;
use crate::fs_writes::fixtures::{Temp, seed};
use serde_json::json;
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex, MutexGuard},
};

const GOLDEN: &str = "11111111-1111-1111-1111-111111111111";
const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
const LEFTOVER: &str = "data/Library/Caches/app.plist.sb-1a2b3c4d-Xy12Zq";

#[derive(Clone)]
struct Sim {
    name: String,
    runtime: &'static str,
    booted: bool,
}
#[derive(Default)]
struct State {
    sims: BTreeMap<String, Sim>,
    calls: Vec<String>,
    next: usize,
    booting: usize,
    peak: usize,
    /// Boots take until this many have run at the same time.
    boots_meet: usize,
    /// Boots take until this many clones exist, or are `late` after 20 s.
    boots_need_clones: usize,
    late: bool,
    /// Boots take at least a second.
    slow_boots: bool,
    /// Deleting the clone with this number takes two.
    slow_delete: usize,
    /// Panic at this simctl verb, before or after it took effect.
    crash: Option<(&'static str, bool)>,
    /// Fail this verb once for the clone with this number.
    fail: Option<(&'static str, usize)>,
    interrupt: bool,
    /// The clone with this number runs until the one before it is deleted.
    /// Then the record is copied to `during`.
    slow_clone: usize,
    during: Option<Pool>,
    /// After this simctl verb on the clone with this number, the user renames
    /// the clone with the second number.
    renamed_after: Option<(&'static str, usize, usize)>,
    /// The next clone fails, and its simulator turns up only later.
    clone_fails: bool,
    /// Listing fails once the pool has a folder.
    list_fails: bool,
    boots_fail: bool,
}
struct Fake {
    root: Temp,
    state: Mutex<State>,
}

fn id(n: usize) -> String {
    format!("22222222-2222-2222-2222-{n:012}")
}
fn ready(n: usize) -> Member {
    Member::Ready {
        udid: id(n),
        replaces: None,
    }
}
fn refused(args: &[&str]) -> Error {
    Error::Simctl {
        args: args.join(" "),
        status: "exit status 1".into(),
        output: "Operation not permitted".into(),
    }
}

impl Fake {
    fn new() -> Arc<Self> {
        let fake = Self {
            root: Temp::new(),
            state: Mutex::default(),
        };
        fake.add(GOLDEN, "Golden");
        Arc::new(fake)
    }
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn add(&self, id: &str, name: &str) {
        seed(&self.root.0.join(id).join("data/Library/app"), "installed");
        let sim = Sim {
            name: name.into(),
            runtime: RUNTIME,
            booted: false,
        };
        self.state().sims.insert(id.into(), sim);
    }
    fn set(&self) -> String {
        self.root.0.display().to_string()
    }
    fn tool(self: &Arc<Self>) -> Simctl {
        let fake = self.clone();
        Simctl::fake(&self.root.0, move |set, args| fake.simctl(set, args))
    }
    fn record(&self) -> Option<Pool> {
        Pool::load(&self.root.0.join("pools"), &name()).unwrap()
    }
    fn members(&self) -> Vec<String> {
        let state = self.state();
        state
            .sims
            .keys()
            .filter(|k| *k != GOLDEN)
            .cloned()
            .collect()
    }
    fn changes_to(&self, id: &str) -> Vec<String> {
        let state = self.state();
        let calls = state.calls.iter().filter(|c| c.contains(id));
        calls.filter(|c| !c.starts_with("spawn")).cloned().collect()
    }
    /// Like `leansim off` on a booted simulator.
    fn make_stock(&self, id: &str) {
        let empty = plist::Value::Dictionary(plist::Dictionary::new());
        empty.to_file_xml(self.store(id)).unwrap();
    }
    fn erase(&self, id: &str) {
        fs::remove_file(self.store(id)).unwrap();
        self.state().sims.get_mut(id).unwrap().booted = false;
    }
    fn usable(self: &Arc<Self>) -> Result<Vec<String>> {
        pools(self, &self.tool()).usable(&self.record().unwrap(), &name())
    }
    fn states(self: &Arc<Self>) -> Vec<&'static str> {
        let status = pools(self, &self.tool()).status(&name()).unwrap();
        status.members.iter().map(|m| m.state).collect()
    }
    fn store(&self, id: &str) -> PathBuf {
        let dir = format!("com.apple.CoreSimulator.SimDevice.{id}/disabled.plist");
        self.root.0.join(dir)
    }

    fn simctl(&self, set: &str, args: &[&str]) -> Result<Vec<u8>> {
        assert_eq!(set, self.set());
        let mut s = self.state();
        s.calls.push(args.join(" "));
        let crash = s.crash;
        let crash = |after: bool| {
            if crash == Some((args[0], after)) {
                panic!("simulated crash at {args:?}");
            }
        };
        if args[0] != "clone"
            && let Some((verb, n)) = s.fail
            && args[0] == verb
            && args[1] == id(n)
        {
            s.booting = 0;
            s.fail = None;
            return Err(refused(args));
        }
        if args[0] == "boot" && s.boots_fail {
            return Err(refused(args));
        }
        if args[0] == "list" && s.list_fails && self.root.0.join("pools/Slim Pool").exists() {
            return Err(refused(args));
        }
        crash(false);
        let mut out = vec![];
        match args {
            ["list", "devices", "-j"] => {
                let mut devices = BTreeMap::<_, Vec<_>>::new();
                for (id, sim) in &s.sims {
                    devices.entry(sim.runtime).or_default().push(json!({
                        "udid": id, "name": sim.name, "isAvailable": true,
                        "dataPath": self.root.0.join(id).join("data"),
                        "state": if sim.booted { "Booted" } else { "Shutdown" },
                    }));
                }
                out = json!({ "devices": devices }).to_string().into_bytes();
            }
            ["list", "runtimes", "-j"] => {
                let root =
                    json!({"identifier": RUNTIME, "runtimeRoot": "/mnt/iOS.new/RuntimeRoot"});
                out = json!({ "runtimes": [root] }).to_string().into_bytes();
            }
            ["clone", GOLDEN, label] => {
                assert!(!s.sims[GOLDEN].booted);
                if std::mem::take(&mut s.clone_fails) {
                    return Err(refused(args));
                }
                s.next += 1;
                let (n, new) = (s.next, id(s.next));
                if n == s.slow_clone {
                    let last = id(n - 1);
                    let known = |p: &Pool| p.members.iter().any(|m| m.udid() == Some(&last));
                    while self.record().is_some_and(|p| known(&p)) {
                        drop(s);
                        std::thread::sleep(Duration::from_millis(5));
                        s = self.state();
                    }
                    s.during = self.record();
                    // Its thread ends too.
                    drop(s);
                    std::thread::sleep(Duration::from_millis(50));
                    s = self.state();
                }
                let sim = Sim {
                    name: (*label).into(),
                    ..s.sims[GOLDEN].clone()
                };
                s.sims.insert(new.clone(), sim);
                seed(
                    &self.root.0.join(&new).join("data/Library/app"),
                    "installed",
                );
                if s.fail == Some(("clone", n)) {
                    s.fail = None;
                    return Err(refused(args));
                }
                out = format!("{new}\n").into_bytes();
            }
            ["rename", id, name] => s.sims.get_mut(*id).unwrap().name = (*name).into(),
            ["boot", id] => {
                assert!(self.store(id).exists(), "{id} booted before it was slim");
                s.sims.get_mut(*id).unwrap().booted = true;
                s.booting += 1;
                s.peak = s.peak.max(s.booting);
            }
            ["bootstatus", id, "-b"] => {
                assert!(s.sims[*id].booted);
                let least = if s.slow_boots { 1000 } else { 30 };
                drop(s);
                std::thread::sleep(Duration::from_millis(least));
                s = self.state();
                let start = std::time::Instant::now();
                while (s.peak < s.boots_meet || s.next < s.boots_need_clones)
                    && start.elapsed() < Duration::from_secs(20)
                {
                    drop(s);
                    std::thread::sleep(Duration::from_millis(5));
                    s = self.state();
                }
                s.late |= s.next < s.boots_need_clones;
                s.booting = s.booting.saturating_sub(1);
                if s.interrupt {
                    // SAFETY: only the isolated test process receives this signal.
                    assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
                }
            }
            ["spawn", id, "launchctl", "print-disabled", "system"] => {
                let store = plist::Value::from_file(self.store(id)).unwrap();
                for (label, off) in store.as_dictionary().unwrap() {
                    if off.as_boolean() == Some(true) {
                        out.extend(format!("\"{label}\" => disabled\n").bytes());
                    }
                }
            }
            ["shutdown", id] => s.sims.get_mut(*id).unwrap().booted = false,
            ["delete", udid] if *udid == id(s.slow_delete) => {
                s.slow_delete = 0;
                drop(s);
                std::thread::sleep(Duration::from_secs(2));
                s = self.state();
                s.sims.remove(*udid).unwrap();
                fs::remove_dir_all(self.root.0.join(udid)).unwrap();
            }
            ["delete", id] => {
                s.sims.remove(*id).unwrap();
                fs::remove_dir_all(self.root.0.join(id)).unwrap();
            }
            _ => panic!("unexpected simctl {args:?}"),
        }
        crash(true);
        if let Some((verb, n, renamed)) = s.renamed_after
            && args[0] == verb
            && args[1] == id(n)
        {
            s.sims.get_mut(&id(renamed)).unwrap().name = "Mine now".into();
        }
        Ok(out)
    }
}

/// The golden may only be listed and cloned from, whatever happened.
impl Drop for Fake {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        for call in self.changes_to(GOLDEN) {
            assert!(call.starts_with("clone "), "changed the golden: {call}");
        }
        assert_eq!(self.state().sims[GOLDEN].name, "Golden");
    }
}

thread_local! {
    /// Admission reads until the pressure rises, and free disk.
    static HOST: Cell<(usize, u64)> = const { Cell::new((usize::MAX, u64::MAX)) };
    /// Reads after which raised pressure is normal again.
    static RAISED: Cell<usize> = const { Cell::new(usize::MAX) };
}

fn name() -> PoolName {
    PoolName::parse("Slim Pool").unwrap()
}
fn pools<'a>(fake: &Fake, tool: &'a Simctl) -> Pools<'a> {
    let boot = Duration::from_secs(20);
    Pools {
        simctl: tool,
        sets: DeviceSets::only(vec![fake.set()]).unwrap(),
        timeouts: Timeouts { boot, spawn: boot },
        root: fake.root.0.join("pools"),
        pressure: || {
            let (left, disk) = HOST.get();
            HOST.set((left.saturating_sub(1), disk));
            if left > 0 || RAISED.get() == 0 {
                return Ok(1);
            }
            RAISED.set(RAISED.get() - 1);
            Ok(2)
        },
        disk: |_| Ok(HOST.get().1),
        audit: |_, _| Ok(()),
    }
}
fn request(count: usize) -> Up<'static> {
    Up {
        golden: GOLDEN,
        name: name(),
        count,
        boot_jobs: 2,
        profile: Profile::default(),
    }
}
fn up(fake: &Arc<Fake>, count: usize) -> Result<Outcome> {
    pools(fake, &fake.tool()).up(request(count), &|_| {})
}
fn down(fake: &Arc<Fake>) -> Result<Outcome> {
    pools(fake, &fake.tool()).down(&name())
}
fn reset(fake: &Arc<Fake>, only: Option<&str>) -> Result<Outcome> {
    pools(fake, &fake.tool()).reset(&name(), only, &|_| {})
}
fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[test]
fn up_status_args_reset_and_down() {
    let f = Fake::new();
    f.state().boots_meet = 2;
    let tool = f.tool();
    let mut pools = pools(&f, &tool);
    let out = pools.up(request(3), &|_| {}).unwrap();
    assert!(out.ok(), "{out:?}");
    let first = sorted(out.ready);
    assert_eq!(first, [id(1), id(2), id(3)]);
    {
        let s = f.state();
        assert_eq!(s.peak, 2, "boots at most --boot-jobs at once");
        assert!(first.iter().all(|id| s.sims[id].name == "Slim Pool"));
        assert!(first.iter().all(|id| s.sims[id].booted));
    }
    let status = pools.status(&name()).unwrap();
    assert_eq!(status.count, 3);
    assert!(status.members.iter().all(|m| m.state == "ready"));
    let record = f.record().unwrap();
    assert_eq!(pools.usable(&record, &name()).unwrap(), first);
    // Test runners cannot see this device set.
    assert!(pools.members_for_tests(&name()).is_err());

    // Running up again checks the members and changes nothing.
    f.state().calls.clear();
    assert!(pools.up(request(3), &|_| {}).unwrap().ok());
    assert_eq!(f.record().unwrap(), record);
    for id in &first {
        let calls = f.changes_to(id);
        assert!(
            calls.iter().all(|c| c.starts_with("bootstatus")),
            "{calls:?}"
        );
    }
    // Then it converges both ways.
    assert_eq!(pools.up(request(1), &|_| {}).unwrap().deleted.len(), 2);
    assert_eq!(f.members(), [id(1)]);
    assert_eq!(pools.up(request(2), &|_| {}).unwrap().ready.len(), 2);

    let out = pools.reset(&name(), Some(&id(1)), &|_| {}).unwrap();
    assert_eq!((out.deleted, out.ready), (vec![id(1)], vec![id(5)]));
    let out = pools.reset(&name(), None, &|_| {}).unwrap();
    assert!(out.ok(), "{out:?}");
    assert_eq!(f.members(), [id(6), id(7)]);
    assert!(pools.reset(&name(), Some(&id(1)), &|_| {}).is_err());

    assert_eq!(pools.down(&name()).unwrap().deleted.len(), 2);
    assert!(f.members().is_empty() && f.record().is_none());
    assert!(!f.root.0.join("pools/Slim Pool").exists());
    assert!(pools.down(&name()).unwrap().ok(), "down is idempotent");
    assert!(pools.status(&name()).is_err());
}

#[test]
fn a_member_that_was_shut_down_boots_again() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    f.state().sims.get_mut(&id(1)).unwrap().booted = false;
    let status = pools(&f, &f.tool()).status(&name()).unwrap();
    assert_eq!(status.members[0].state, "down");
    assert_eq!(up(&f, 1).unwrap().ready, [id(1)]);
}

#[test]
fn one_failed_member_is_deleted_and_the_others_stay() {
    for verb in ["rename", "boot", "bootstatus"] {
        let f = Fake::new();
        f.state().fail = Some((verb, 2));
        let out = up(&f, 3).unwrap();
        assert!(!out.ok());
        assert_eq!(out.failed.len(), 1, "{out:?}");
        let expected = match verb {
            // Preparing the golden's clones stops at the first failure.
            "rename" => vec![id(1)],
            _ => vec![id(1), id(3)],
        };
        assert_eq!(sorted(out.ready), expected);
        assert_eq!(f.members(), expected);
        assert!(f.record().unwrap().members.iter().all(Member::is_ready));
        assert!(up(&f, 3).unwrap().ok());
    }
}

#[test]
fn a_member_that_cannot_be_slimmed_before_its_first_boot_never_boots() {
    let f = Fake::new();
    f.root
        .write(&format!("com.apple.CoreSimulator.SimDevice.{}", id(1)), "");
    let out = up(&f, 1).unwrap();
    assert_eq!(out.failed.len(), 1, "{out:?}");
    assert!(!f.changes_to(&id(1)).iter().any(|c| c.starts_with("boot")));
    assert!(f.members().is_empty());
}

#[test]
fn waits_while_watch_writes_the_same_store() {
    let f = Fake::new();
    let dir = f.store(&id(1)).parent().unwrap().to_owned();
    let watch = crate::fs_writes::StoreDir::open(&dir, true).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(watch);
    });
    let out = up(&f, 1).unwrap();
    release.join().unwrap();
    assert!(out.ok(), "{out:?}");
}

#[test]
fn a_member_that_fails_the_open_file_audit_is_deleted() {
    let f = Fake::new();
    let tool = f.tool();
    let mut pools = pools(&f, &tool);
    pools.audit = |_, _| Err(Error::Other("has a golden file open".into()));
    let out = pools.up(request(1), &|_| {}).unwrap();
    assert!(out.ready.is_empty() && out.failed.len() == 1, "{out:?}");
    assert!(out.failed[0].reason.contains("golden file"), "{out:?}");
    assert!(f.members().is_empty());
    assert!(f.record().unwrap().members.is_empty());
}

#[test]
fn reset_keeps_the_pool_when_replacements_do_not_boot() {
    let f = Fake::new();
    up(&f, 4).unwrap();
    f.state().boots_fail = true;
    let out = reset(&f, None).unwrap();
    assert!(!out.ok() && out.ready.is_empty(), "{out:?}");
    assert!(out.stopped.is_some(), "{out:?}");
    assert_eq!(f.members(), [id(1), id(2), id(3), id(4)]);
    assert!(f.members().iter().all(|m| f.state().sims[m].booted));
    // At most --boot-jobs were tried, and one more was made while they booted.
    assert!(f.state().next <= 4 + DEFAULT_BOOT_JOBS + 1);
    assert_eq!(f.record().unwrap().members, [1, 2, 3, 4].map(ready));
}

#[test]
fn an_existing_member_that_fails_to_boot_is_kept() {
    let f = Fake::new();
    up(&f, 2).unwrap();
    f.state().sims.get_mut(&id(1)).unwrap().booted = false;
    f.state().fail = Some(("boot", 1));
    let out = up(&f, 2).unwrap();
    assert_eq!(out.failed[0].udid, Some(id(1)));
    assert_eq!(f.members(), [id(1), id(2)]);
}

#[test]
fn recovers_from_a_crash_at_every_step() {
    for point in [
        ("clone", false),
        ("clone", true),
        ("rename", false),
        ("rename", true),
        ("boot", false),
        ("boot", true),
        ("bootstatus", true),
        ("spawn", false),
    ] {
        for next in ["down", "up"] {
            let f = Fake::new();
            f.add(&id(900), "My own iPhone");
            f.state().crash = Some(point);
            let crashed = std::panic::catch_unwind(|| up(&f, 2));
            assert!(crashed.is_err(), "{point:?}");
            f.state().crash = None;
            let recorded = f.record().unwrap().members;
            assert!(recorded.len() + 1 >= f.members().len(), "{point:?}: orphan");
            // However long the clone ran, its grace period starts below.
            if let Member::Cloning { lost_since, .. } = &recorded[0] {
                assert_eq!(*lost_since, None);
            }
            if next == "up" {
                let out = up(&f, 2).unwrap();
                assert!(out.ok(), "{point:?}: {out:?}");
                assert_eq!(f.members().len(), 3, "{point:?}");
            }
            let mut out = down(&f).unwrap();
            if point == ("clone", false) {
                // Nothing appeared yet, and it still could.
                assert_eq!(out.left_alone.len(), 1);
                assert!(!out.ok() && f.record().is_some());
                let path = f.root.0.join("pools/Slim Pool/pool.json");
                let mut record: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                assert!(record["members"][0]["lostSince"].is_u64(), "{record}");
                record["members"][0]["lostSince"] = 0.into();
                fs::write(&path, record.to_string()).unwrap();
                out = down(&f).unwrap();
            }
            assert!(out.ok(), "{point:?}: {out:?}");
            assert_eq!(f.members(), [id(900)], "{point:?}");
            assert!(f.changes_to(&id(900)).is_empty());
            assert!(f.record().is_none());
        }
    }
}

#[test]
fn down_and_reset_continue_after_a_crash() {
    for point in [("shutdown", true), ("delete", false), ("delete", true)] {
        let f = Fake::new();
        up(&f, 2).unwrap();
        f.state().crash = Some(point);
        assert!(std::panic::catch_unwind(|| down(&f)).is_err());
        f.state().crash = None;
        assert!(down(&f).unwrap().ok(), "{point:?}");
        assert!(f.members().is_empty() && f.record().is_none());

        up(&f, 2).unwrap();
        f.state().crash = Some(point);
        assert!(std::panic::catch_unwind(|| reset(&f, None)).is_err());
        f.state().crash = None;
        let out = reset(&f, None).unwrap();
        assert!(out.ok(), "{point:?}: {out:?}");
        assert_eq!(f.members().len(), 2);
        assert_eq!(f.record().unwrap().members.len(), 2);
    }
}

#[test]
fn a_late_clone_is_found_by_its_label() {
    let f = Fake::new();
    f.state().crash = Some(("clone", false));
    assert!(std::panic::catch_unwind(|| up(&f, 1)).is_err());
    f.state().crash = None;
    let Member::Cloning { label, .. } = f.record().unwrap().members[0].clone() else {
        panic!()
    };
    assert_eq!(down(&f).unwrap().left_alone.len(), 1);
    f.add(&id(77), &label);
    let out = down(&f).unwrap();
    assert!(out.ok(), "{out:?}");
    assert_eq!(out.deleted, [id(77)]);
}

#[test]
fn the_golden_is_never_taken_for_an_interrupted_clone() {
    let f = Fake::new();
    f.state().crash = Some(("clone", false));
    assert!(std::panic::catch_unwind(|| up(&f, 1)).is_err());
    f.state().crash = None;
    let Member::Cloning { label, .. } = f.record().unwrap().members[0].clone() else {
        panic!()
    };
    let rename = |id: &str, name: &str| {
        f.state().sims.get_mut(id).unwrap().name = name.into();
    };
    rename(GOLDEN, &label);
    let out = down(&f).unwrap();
    assert!(out.deleted.is_empty() && out.failed.is_empty(), "{out:?}");
    assert_eq!(out.left_alone.len(), 1);
    // The clone itself is still found next to it.
    f.add(&id(77), &label);
    assert_eq!(down(&f).unwrap().deleted, [id(77)]);
    rename(GOLDEN, "Golden");

    // Two with the label: neither is provably the clone.
    f.state().crash = Some(("clone", false));
    assert!(std::panic::catch_unwind(|| up(&f, 1)).is_err());
    f.state().crash = None;
    let Member::Cloning { label, .. } = f.record().unwrap().members[0].clone() else {
        panic!()
    };
    f.add(&id(78), &label);
    f.add(&id(79), &label);
    let out = down(&f).unwrap();
    assert!(out.deleted.is_empty() && !out.ok(), "{out:?}");
    assert!(out.left_alone[0].reason.contains("several"), "{out:?}");
    rename(&id(78), "Mine");
    assert_eq!(down(&f).unwrap().deleted, [id(79)]);
    assert_eq!(f.members(), [id(78)]);
}

#[test]
fn the_delete_step_itself_refuses_the_golden() {
    let f = Fake::new();
    let tool = f.tool();
    let pools = pools(&f, &tool);
    let golden = pools.golden(GOLDEN, &Profile::default()).unwrap();
    let op = pools.operation();
    assert!(clone::delete_clone(&op, &golden, GOLDEN, &|_| Ok(())).is_err());
}

#[test]
fn a_failed_clone_that_turns_up_later_is_deleted() {
    let f = Fake::new();
    f.state().clone_fails = true;
    let out = up(&f, 1).unwrap();
    assert_eq!((out.failed.len(), out.pending.len()), (1, 1), "{out:?}");
    let Member::Cloning { label, .. } = f.record().unwrap().members[0].clone() else {
        panic!()
    };
    // Until then `up` succeeds, but says that something may still appear.
    let out = up(&f, 1).unwrap();
    assert!(out.ok(), "{out:?}");
    assert!(out.pending[0].contains(&label), "{out:?}");
    f.add(&id(77), &label);
    let out = up(&f, 1).unwrap();
    assert_eq!((out.deleted, out.pending), (vec![id(77)], vec![]));
    assert_eq!(f.members(), [id(1)]);
}

#[test]
fn retrying_an_interrupted_reset_of_one_member_keeps_the_size() {
    // Before and after the old member is gone, with the replacement ready.
    for point in [("shutdown", false), ("delete", false), ("delete", true)] {
        let f = Fake::new();
        up(&f, 2).unwrap();
        f.state().crash = Some(point);
        assert!(std::panic::catch_unwind(|| reset(&f, Some(&id(1)))).is_err());
        f.state().crash = None;
        assert_eq!(f.record().unwrap().members.len(), 3);
        let out = reset(&f, Some(&id(1))).unwrap();
        assert!(out.ok(), "{point:?}: {out:?}");
        let members = f.members();
        assert_eq!(members.len(), 2, "{point:?}: {out:?}");
        assert!(members.contains(&id(2)) && !members.contains(&id(1)));
        assert_eq!(f.record().unwrap().members.len(), 2);
    }
    // A member that the user deleted is only replaced.
    let f = Fake::new();
    up(&f, 2).unwrap();
    f.simctl(&f.set(), &["delete", &id(1)]).unwrap();
    let out = reset(&f, Some(&id(1))).unwrap();
    assert!(out.ok() && out.deleted.is_empty(), "{out:?}");
    assert_eq!(f.members(), [id(2), id(3)]);
}

#[test]
fn an_interrupted_reset_never_costs_another_member() {
    // The replacement 3 of member 1 is unfinished, or ready with 1 still there.
    for (point, finished) in [(("bootstatus", false), false), (("shutdown", false), true)] {
        let interrupted = || {
            let f = Fake::new();
            up(&f, 2).unwrap();
            f.state().crash = Some(point);
            assert!(std::panic::catch_unwind(|| reset(&f, Some(&id(1)))).is_err());
            f.state().crash = None;
            let record = f.record().unwrap().members;
            assert_eq!(record.len(), 3, "{record:?}");
            assert_eq!(record[2].is_ready(), finished, "{record:?}");
            assert_eq!(*record[2].replaces(), Some(id(1)));
            f
        };
        for again in [1, 3] {
            let f = interrupted();
            let out = reset(&f, Some(&id(again))).unwrap();
            assert!(out.ok(), "{point:?}, {again}: {out:?}");
            assert_eq!(f.members(), [id(2), id(4)], "{point:?}, {again}");
            assert_eq!(f.record().unwrap().members, [ready(2), ready(4)]);
        }
        let f = interrupted();
        let out = up(&f, 2).unwrap();
        assert!(out.ok(), "{point:?}: {out:?}");
        let kept = if finished {
            [id(2), id(3)]
        } else {
            [id(1), id(2)]
        };
        assert_eq!(f.members(), kept, "{point:?}");
    }
    // A smaller `up` that stopped early: only `up` knows which member is too many.
    let f = Fake::new();
    up(&f, 2).unwrap();
    f.state().crash = Some(("shutdown", false));
    assert!(std::panic::catch_unwind(|| up(&f, 1)).is_err());
    f.state().crash = None;
    let e = reset(&f, Some(&id(2))).unwrap_err().to_string();
    assert!(e.contains("-n 1"), "{e}");
    assert_eq!(f.members(), [id(1), id(2)]);
    assert!(up(&f, 1).unwrap().ok());
    assert_eq!(f.members(), [id(1)]);

    // An unfinished extra clone goes, and nobody else has to.
    let f = Fake::new();
    up(&f, 1).unwrap();
    f.state().crash = Some(("bootstatus", false));
    assert!(std::panic::catch_unwind(|| up(&f, 2)).is_err());
    f.state().crash = None;
    let path = f.root.0.join("pools/Slim Pool/pool.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["count"] = 1.into();
    fs::write(&path, record.to_string()).unwrap();
    let e = reset(&f, Some(&id(2))).unwrap_err().to_string();
    assert!(e.contains("complete without it"), "{e}");
    assert_eq!(f.members(), [id(1)]);

    // The user deleted the replacement, so the old member is still needed.
    let f = Fake::new();
    up(&f, 2).unwrap();
    f.state().crash = Some(("shutdown", false));
    assert!(std::panic::catch_unwind(|| reset(&f, Some(&id(1)))).is_err());
    f.state().crash = None;
    f.simctl(&f.set(), &["delete", &id(3)]).unwrap();
    assert!(up(&f, 2).unwrap().ok());
    assert_eq!(f.members(), [id(1), id(2)]);
}

#[test]
fn a_pool_that_cannot_start_leaves_no_folder() {
    let f = Fake::new();
    f.state().list_fails = true;
    let e = up(&f, 1).unwrap_err().to_string();
    assert!(e.contains("Operation not permitted"), "{e}");
    assert!(!f.root.0.join("pools/Slim Pool").exists());
}

#[test]
fn a_failing_member_never_touches_a_clone_that_is_still_running() {
    let f = Fake::new();
    f.state().fail = Some(("boot", 1));
    f.state().slow_clone = 2;
    let out = up(&f, 2).unwrap();
    assert_eq!(out.failed.len(), 1, "{out:?}");
    let during = f.state().during.take().unwrap().members;
    assert!(
        matches!(
            during[..],
            [Member::Cloning {
                lost_since: None,
                ..
            }]
        ),
        "{during:?}"
    );
    assert_eq!((out.ready, f.members()), (vec![id(2)], vec![id(2)]));
    assert_eq!(f.record().unwrap().members, [ready(2)]);
}

#[test]
fn a_member_missing_from_the_record_is_never_ready() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let dir = Store::lock(&f.root.0.join("pools"), &name()).unwrap();
    let store = Store::new(dir, f.record().unwrap());
    let next = ready(9);
    let e = store.advance("leansim clone 9", &id(9), next).unwrap_err();
    assert!(e.to_string().contains(&id(9)), "{e}");
    assert_eq!(store.get(), f.record().unwrap());
}

#[test]
fn down_and_reset_leave_changed_simulators_alone() {
    let changes: [fn(&mut Sim); 2] = [
        |s| s.name = "Mine now".into(),
        |s| s.runtime = "com.apple.CoreSimulator.SimRuntime.iOS-26-5",
    ];
    for change in changes {
        let f = Fake::new();
        up(&f, 2).unwrap();
        let original = f.state().sims[&id(1)].clone();
        change(f.state().sims.get_mut(&id(1)).unwrap());
        f.state().calls.clear();
        match reset(&f, Some(&id(1))) {
            Ok(out) => assert_eq!(out.left_alone.len(), 1),
            // It still has the pool's name, so Detox could take it.
            Err(e) => assert!(e.to_string().contains("not a ready member"), "{e}"),
        }
        let out = down(&f).unwrap();
        assert!(!out.ok());
        assert_eq!(out.left_alone[0].udid, Some(id(1)));
        assert_eq!(out.deleted, [id(2)]);
        assert!(f.changes_to(&id(1)).is_empty());
        assert_eq!(f.record().unwrap().members.len(), 1);
        *f.state().sims.get_mut(&id(1)).unwrap() = original;
        assert!(down(&f).unwrap().ok());
        assert!(f.members().is_empty());
    }
}

#[test]
fn a_member_that_is_stock_again_never_reaches_a_test_run() {
    let f = Fake::new();
    up(&f, 2).unwrap();
    assert_eq!(f.usable().unwrap(), [id(1), id(2)]);
    for case in ["off", "erase"] {
        match case {
            "off" => f.make_stock(&id(1)),
            _ => f.erase(&id(1)),
        }
        assert_eq!(f.states(), ["not slim", "ready"], "{case}");
        let e = f.usable().unwrap_err().to_string();
        assert!(e.contains(&id(1)) && e.contains("not slim"), "{case}: {e}");
        assert!(up(&f, 2).unwrap().ok());
        assert_eq!(f.states(), ["ready"; 2], "{case}");
        assert_eq!(f.usable().unwrap(), [id(1), id(2)], "{case}");
    }
    // One more disabled service is not the pool's profile either.
    let mut store = plist::Value::from_file(f.store(&id(1))).unwrap();
    let slim = store.clone();
    let desired = Profile::default().desired_for(Platform::Ios);
    let mut kept = leansim_core::catalog().managed().difference(&desired);
    let extra = kept.next().unwrap().clone();
    let labels = store.as_dictionary_mut().unwrap();
    labels.insert(extra, plist::Value::Boolean(true));
    store.to_file_xml(f.store(&id(1))).unwrap();
    assert!(f.usable().is_err());
    slim.to_file_xml(f.store(&id(1))).unwrap();
    // A slim member that is shut down boots slim, so it still counts.
    f.state().sims.get_mut(&id(1)).unwrap().booted = false;
    assert_eq!(f.states(), ["down", "ready"]);
    assert_eq!(f.usable().unwrap(), [id(1), id(2)]);
}

#[test]
fn a_profile_that_disables_nothing_makes_no_pool() {
    let f = Fake::new();
    let mut stock = request(1);
    stock.profile.except_categories = leansim_core::catalog()
        .categories
        .iter()
        .map(|c| c.id.clone())
        .collect();
    let e = pools(&f, &f.tool()).up(stock, &|_| {}).unwrap_err();
    assert!(e.to_string().contains("disables nothing"), "{e}");
    assert!(f.members().is_empty() && f.record().is_none());
}

#[test]
fn a_member_renamed_meanwhile_is_left_alone() {
    // The verb after which the user renames the new member, and what must not follow.
    for (verb, never) in [("rename", "boot"), ("boot", "bootstatus")] {
        let f = Fake::new();
        f.state().renamed_after = Some((verb, 1, 1));
        let out = up(&f, 1).unwrap();
        assert!(out.ready.is_empty() && out.failed.len() == 1, "{out:?}");
        assert!(out.failed[0].reason.contains("Mine now"), "{out:?}");
        let calls = f.changes_to(&id(1));
        assert!(
            calls.last().unwrap().starts_with(verb) && !calls.iter().any(|c| c.starts_with(never)),
            "{calls:?}"
        );
        assert_eq!(f.members(), [id(1)]);
        assert_eq!(down(&f).unwrap().left_alone[0].udid, Some(id(1)));
    }

    // An existing member, renamed while another one boots.
    let f = Fake::new();
    up(&f, 2).unwrap();
    for sim in [1, 2] {
        f.state().sims.get_mut(&id(sim)).unwrap().booted = false;
    }
    f.state().calls.clear();
    f.state().renamed_after = Some(("bootstatus", 1, 2));
    let mut one_by_one = request(2);
    one_by_one.boot_jobs = 1;
    let out = pools(&f, &f.tool()).up(one_by_one, &|_| {}).unwrap();
    assert_eq!((&out.ready, out.failed.len()), (&vec![id(1)], 1), "{out:?}");
    assert!(f.changes_to(&id(2)).is_empty());

    // Renamed while it is shut down to be made slim again.
    let f = Fake::new();
    up(&f, 1).unwrap();
    f.make_stock(&id(1));
    let stock = fs::read(f.store(&id(1))).unwrap();
    f.state().calls.clear();
    f.state().renamed_after = Some(("shutdown", 1, 1));
    assert!(!up(&f, 1).unwrap().ok());
    assert_eq!(fs::read(f.store(&id(1))).unwrap(), stock);
    let calls = f.changes_to(&id(1));
    assert!(calls.last().unwrap().starts_with("shutdown"), "{calls:?}");
}

#[test]
fn a_device_set_symlink_that_moved_does_not_lose_the_pool() {
    let f = Fake::new();
    let alias = f.root.0.join("alias");
    f.root.symlink("alias", &f.root.0);
    let set = alias.display().to_string();
    let g = f.clone();
    let tool = Simctl::fake(&f.root.0, move |token, args| {
        assert_eq!(token, set);
        if g.root.0.join("alias").canonicalize().unwrap() != g.root.0 {
            return Ok(br#"{"devices":{}}"#.to_vec());
        }
        g.simctl(&g.set(), args)
    });
    let make = || Pools {
        sets: DeviceSets::only(vec![alias.display().to_string()]).unwrap(),
        ..pools(&f, &tool)
    };
    assert!(make().up(request(1), &|_| {}).unwrap().ok());
    let record = f.record().unwrap();

    f.root.write("elsewhere/x", "");
    fs::remove_file(&alias).unwrap();
    f.root.symlink("alias", &f.root.0.join("elsewhere"));
    let e = make().down(&name()).unwrap_err().to_string();
    assert!(e.contains("no longer the folder"), "{e}");
    assert!(make().status(&name()).is_err());
    assert!(make().reset(&name(), None, &|_| {}).is_err());
    assert_eq!(f.record().unwrap(), record);

    fs::remove_file(&alias).unwrap();
    f.root.symlink("alias", &f.root.0);
    assert_eq!(make().down(&name()).unwrap().deleted, [id(1)]);
}

#[test]
fn an_unlisted_simulator_still_on_disk_is_not_forgotten() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let sim = f.state().sims.remove(&id(1)).unwrap();
    assert_eq!(down(&f).unwrap().left_alone.len(), 1);
    f.state().sims.insert(id(1), sim);
    assert_eq!(down(&f).unwrap().deleted, [id(1)]);
}

#[test]
fn identity_is_checked_again_right_before_deletion() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let tool = f.tool();
    let pools = pools(&f, &tool);
    let store = Store::new(
        Store::lock(&pools.root, &name()).unwrap(),
        f.record().unwrap(),
    );
    let stranger = ready(9);
    f.add(&id(9), "Slim Pool");
    assert!(pools.delete_recorded(&store, &stranger).is_err());
    // Renamed between the first check and the deletion.
    f.state().renamed_after = Some(("shutdown", 1, 1));
    let member = store.get().members[0].clone();
    let e = pools.delete_recorded(&store, &member).unwrap_err();
    assert!(e.to_string().contains("Mine now"), "{e}");
    assert!(
        f.changes_to(&id(1))
            .iter()
            .any(|c| c.starts_with("shutdown"))
    );
    assert_eq!(f.members(), [id(1), id(9)]);
    assert_eq!(store.get().members, [member]);
}

#[test]
fn a_second_command_on_the_same_pool_is_refused() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let lock = Store::lock(&f.root.0.join("pools"), &name()).unwrap();
    f.state().calls.clear();
    for result in [up(&f, 2), reset(&f, None), down(&f)] {
        let e = result.unwrap_err().to_string();
        assert!(e.contains("another leansim command"), "{e}");
    }
    let changed = |c: &String| !c.starts_with("list");
    assert!(!f.state().calls.iter().any(changed));
    drop(lock);
    assert!(down(&f).unwrap().ok());
}

#[test]
fn the_next_clone_is_made_while_others_boot() {
    let f = Fake::new();
    f.state().boots_need_clones = 3;
    f.state().boots_meet = 2;
    assert!(up(&f, 3).unwrap().ok());
    let s = f.state();
    assert!(!s.late, "the third clone waited for a boot to finish");
    assert_eq!(s.peak, 2);
    drop(s);

    // Its turn to boot comes under pressure, so it goes again.
    let f = Fake::new();
    HOST.set((5, u64::MAX));
    let out = up(&f, 4).unwrap();
    assert_eq!(out.ready.len(), 2);
    assert!(out.ok() && out.failed.is_empty(), "{out:?}");
    assert!(out.stopped.unwrap().contains("memory pressure"));
    assert_eq!(f.members(), [id(1), id(2)]);
    assert_eq!(f.record().unwrap().members, [ready(1), ready(2)]);

    // One that can't be deleted then is reported.
    let f = Fake::new();
    HOST.set((5, u64::MAX));
    f.state().fail = Some(("delete", 3));
    let out = up(&f, 4).unwrap();
    assert!(!out.ok() && out.stopped.is_some(), "{out:?}");
    assert_eq!(out.failed[0].udid, Some(id(3)), "{out:?}");
    assert_eq!(f.record().unwrap().members.len(), 3);
}

#[test]
fn pressure_that_passes_when_boots_finish_does_not_stop_the_pool() {
    let f = Fake::new();
    HOST.set((2, u64::MAX));
    RAISED.set(1);
    f.state().slow_boots = true;
    let out = up(&f, 3).unwrap();
    assert!(out.ok() && out.stopped.is_none(), "{out:?}");
    assert_eq!(out.ready.len(), 3);
}

#[test]
fn reset_sees_a_failure_that_came_while_it_cloned() {
    let f = Fake::new();
    up(&f, 3).unwrap();
    f.state().fail = Some(("boot", 5));
    f.state().slow_clone = 6;
    let out = reset(&f, None).unwrap();
    assert_eq!((&out.ready, out.failed.len()), (&vec![id(4)], 1), "{out:?}");
    assert_eq!(f.members(), [id(2), id(3), id(4)]);
    assert!(f.changes_to(&id(6)).iter().all(|c| !c.starts_with("boot")));

    // Also while the failed one is still being deleted.
    let f = Fake::new();
    up(&f, 3).unwrap();
    f.state().fail = Some(("boot", 5));
    f.state().slow_boots = true;
    f.state().slow_delete = 5;
    let out = reset(&f, None).unwrap();
    assert_eq!((&out.ready, out.failed.len()), (&vec![id(4)], 1), "{out:?}");
    assert_eq!(f.members(), [id(2), id(3), id(4)]);
    assert!(f.changes_to(&id(6)).iter().all(|c| !c.starts_with("boot")));
}

#[test]
fn a_change_that_could_not_be_saved_did_not_happen() {
    let f = Fake::new();
    up(&f, 2).unwrap();
    let root = f.root.0.join("pools");
    let store = Store::new(Store::lock(&root, &name()).unwrap(), f.record().unwrap());
    let folder = root.join("Slim Pool");
    fs::rename(&folder, root.join("elsewhere")).unwrap();
    assert!(store.forget(&id(1)).is_err());
    assert_eq!(store.get().members, [ready(1), ready(2)]);
    fs::rename(root.join("elsewhere"), &folder).unwrap();
}

#[test]
fn says_when_the_golden_ran_only_before_the_last_restart() {
    for (mounted, outdated) in [("old", true), ("new", false)] {
        let f = Fake::new();
        let store = "data/var/db/lsd/com.apple.LaunchServices-1.csstore";
        let app = format!("bdsl /mnt/iOS.{mounted}/RuntimeRoot/Applications/Maps.app");
        seed(&f.root.0.join(GOLDEN).join(store), &app);
        let said = Mutex::new(0);
        let report = |line: &str| *said.lock().unwrap() += usize::from(line.contains("slow"));
        let tool = f.tool();
        let up = |n| pools(&f, &tool).up(request(n), &report).unwrap();
        let out = up(2);
        assert_eq!((out.ready.len(), out.outdated_golden), (2, outdated));
        assert!(!up(2).outdated_golden, "nothing was cloned");
        assert_eq!(*said.lock().unwrap(), usize::from(outdated));
    }
}

#[test]
fn stops_adding_under_pressure_or_low_disk() {
    let f = Fake::new();
    HOST.set((4, u64::MAX));
    let out = up(&f, 4).unwrap();
    assert_eq!(out.ready.len(), 2);
    assert!(out.stopped.as_deref().unwrap().contains("memory pressure"));
    assert!(out.ok(), "a smaller pool is still usable");
    assert_eq!(f.members().len(), 2);
    // Booted members are only checked, so pressure does not hide them.
    let out = up(&f, 4).unwrap();
    assert_eq!((out.ready.len(), out.wanted), (2, 4));

    let f = Fake::new();
    HOST.set((usize::MAX, u64::MAX));
    up(&f, 2).unwrap();
    HOST.set((2, u64::MAX));
    let out = reset(&f, None).unwrap();
    assert_eq!(out.ready.len(), 1);
    assert!(!out.ok(), "an old member is still in the pool");

    let f = Fake::new();
    HOST.set((usize::MAX, DISK_FLOOR - 1));
    let out = up(&f, 2).unwrap();
    assert!(out.stopped.as_deref().unwrap().contains("disk"));
    assert!(!out.ok() && f.members().is_empty());
}

#[test]
fn explains_the_ios_27_2_clone_failure_and_deletes_nothing() {
    let f = Fake::new();
    f.root.write(&format!("{GOLDEN}/{LEFTOVER}"), "");
    f.root
        .write(&format!("{GOLDEN}/data/Library/fine.sb-1"), "");
    f.state().fail = Some(("clone", 1));
    let out = up(&f, 3).unwrap();
    assert_eq!(out.failed.len(), 1, "one clear error, not one per member");
    let e = &out.failed[0].reason;
    let file = f.root.0.join(GOLDEN).join(LEFTOVER);
    for part in [
        "Operation not permitted",
        "188407822",
        file.to_str().unwrap(),
        "has 1 of them",
    ] {
        assert!(e.contains(part), "{part}: {e}");
    }
    assert!(!e.contains("fine.sb-1") && file.exists());
    // The half-made clone that simctl left behind is ours by its label.
    assert!(f.members().is_empty());
    assert!(f.record().unwrap().members.is_empty());

    fs::remove_file(file).unwrap();
    f.state().fail = Some(("clone", 2));
    assert!(!up(&f, 1).unwrap().failed[0].reason.contains("188407822"));
    assert!(up(&f, 1).unwrap().ok());
}

#[test]
fn sandbox_leftover_names() {
    for (name, want) in [
        ("a.sb-12345678-abcdef", true),
        (".sb-12345678-abcdef", true),
        ("a.sb-12345678-abcdefg", false),
        ("a.sb-1234567-abcdefg", false),
        ("sb-12345678-abcdef", false),
    ] {
        assert_eq!(is_sandbox_leftover(name.as_bytes()), want, "{name}");
    }
}

#[test]
fn refuses_a_bad_golden_another_setup_and_namesakes_before_cloning() {
    let f = Fake::new();
    f.state().sims.get_mut(GOLDEN).unwrap().booted = true;
    let e = up(&f, 1).unwrap_err().to_string();
    assert!(e.contains("leansim shutdown"), "{e}");
    f.state().sims.get_mut(GOLDEN).unwrap().booted = false;
    assert!(up(&f, 0).is_err());

    f.add(&id(50), "");
    for namesake in ["slim pool", "Slím Pool"] {
        f.state().sims.get_mut(&id(50)).unwrap().name = namesake.into();
        let e = up(&f, 1).unwrap_err().to_string();
        assert!(e.contains("also named") && e.contains(&id(50)), "{e}");
        assert!(!f.root.0.join("pools/Slim Pool").exists());
    }
    f.state().sims.get_mut(&id(50)).unwrap().name = "Other".into();

    up(&f, 1).unwrap();
    let mut other = request(1);
    other.profile.keep.insert("com.apple.apsd".into());
    let e = pools(&f, &f.tool()).up(other, &|_| {}).unwrap_err();
    assert!(e.to_string().contains("another profile"), "{e}");
    f.state().sims.get_mut(&id(50)).unwrap().name = "SLIM POOL".into();
    let record = f.record().unwrap();
    assert!(pools(&f, &f.tool()).usable(&record, &name()).is_err());
    // A namesake never blocks taking the pool down, and is never deleted.
    assert!(down(&f).unwrap().ok());
    assert_eq!(f.members(), [id(50)]);
}

#[test]
fn down_works_after_the_golden_is_gone() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let golden = f.state().sims.remove(GOLDEN).unwrap();
    assert!(reset(&f, None).is_err());
    assert_eq!(
        f.members(),
        [id(1)],
        "reset deletes nothing it cannot replace"
    );
    assert!(down(&f).unwrap().ok());
    f.state().sims.insert(GOLDEN.into(), golden);
}

#[test]
fn damaged_or_foreign_records_are_refused() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    let path = f.root.0.join("pools/Slim Pool/pool.json");
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (key, value) in [
        ("version", json!(2)),
        ("name", json!("slim pool")),
        ("golden", json!(id(1))),
        ("runtime", json!("other")),
        ("extra", json!(1)),
        ("members", json!([{"stage": "ready", "udid": "all"}])),
        ("members", json!([{"stage": "ready", "udid": GOLDEN}])),
        ("members", json!([{"stage": "new", "udid": id(1)}])),
        (
            "members",
            json!([{"stage": "ready", "udid": id(1), "replaces": id(1)}]),
        ),
        (
            "members",
            json!([{"stage": "ready", "udid": id(1), "replaces": id(2)}, {"stage": "ready", "udid": id(2)}]),
        ),
        (
            "members",
            json!([{"stage": "cloning", "label": "iPhone 17", "lostSince": 0}]),
        ),
        (
            "members",
            json!([{"stage": "unfinished", "udid": id(1), "label": "leansim clone 1"}]),
        ),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        fs::write(&path, bad.to_string()).unwrap();
        assert!(down(&f).is_err(), "{bad}");
    }
    assert_eq!(f.members(), [id(1)]);
}

#[test]
fn test_runners_wait_until_no_unready_simulator_has_the_name() {
    let f = Fake::new();
    up(&f, 1).unwrap();
    // The second member has the pool's name but was never proved ready.
    f.state().crash = Some(("boot", true));
    assert!(std::panic::catch_unwind(|| up(&f, 2)).is_err());
    f.state().crash = None;
    let usable = || pools(&f, &f.tool()).usable(&f.record().unwrap(), &name());
    let e = usable().unwrap_err().to_string();
    assert!(e.contains(&id(2)) && e.contains("pool up"), "{e}");
    assert!(up(&f, 2).unwrap().ok());
    assert_eq!(usable().unwrap(), [id(1), id(3)]);

    f.state().sims.get_mut(&id(1)).unwrap().runtime = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";
    assert!(usable().unwrap_err().to_string().contains(&id(1)));
}

#[test]
fn names_that_applesimutils_cannot_tell_apart() {
    let cafe = PoolName::parse("Cafe 1").unwrap();
    for same in ["cafe 1", "CAFÉ 1", "Cafe\u{301} 1", "Ça\u{300}fé 1"] {
        assert!(cafe.matches(same), "{same}");
    }
    for other in ["Cafe", "Cafe 12", "Cafés 1", "Kafé 1", "", "é", "カフェ"] {
        assert!(!cafe.matches(other), "{other}");
    }
}

#[test]
fn pool_names() {
    for good in ["slim", "iPhone 17 (slim)", "a-b_c.1"] {
        assert_eq!(PoolName::parse(good).unwrap().as_str(), good);
    }
    for bad in [
        "",
        " a",
        "a ",
        ".a",
        "-a",
        "a/b",
        "a\"b",
        "é",
        &"a".repeat(65),
    ] {
        assert!(PoolName::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn ctrl_c_leaves_every_simulator_on_record() {
    const MODE: &str = "LEANSIM_TEST_POOL_INTERRUPT";
    if std::env::var_os(MODE).is_none() {
        let mut cmd =
            crate::simctl::isolated("manage::pool::tests::ctrl_c_leaves_every_simulator_on_record");
        cmd.env(MODE, "1");
        crate::simctl::run_isolated(cmd).unwrap();
        return;
    }
    crate::simctl::install_signal_handlers().unwrap();
    let f = Fake::new();
    f.state().interrupt = true;
    let mut request = request(3);
    request.boot_jobs = 1;
    let out = pools(&f, &f.tool()).up(request, &|_| {}).unwrap();
    assert!(out.stopped.unwrap().contains("interrupted"));
    assert!(out.ready.is_empty());
    // The second clone may be under way while the first one boots.
    let (members, record) = (f.members(), f.record().unwrap().members);
    assert!(matches!(members.len(), 1 | 2), "{members:?}");
    for id in members {
        let name = f.state().sims[&id].name.clone();
        let known = |m: &Member| !m.is_ready() && (m.udid() == Some(&id) || m.has_label(&name));
        assert!(record.iter().any(known), "{id}: {record:?}");
    }
    assert!(!f.state().calls.iter().any(|c| c.starts_with("delete")));
}
