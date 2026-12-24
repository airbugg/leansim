use super::*;
use crate::fs_writes::fixtures::{Temp, link, mode, seed};
use leansim_core::{Platform, Profile, catalog};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

const ID: &str = "00000000-0000-0000-0000-0000000000A1";
const A: &str = "com.apple.searchd";
const B: &str = "com.apple.searchtoold";
const C: &str = "com.apple.assistant_cdmd";
const SHARED: &str = "com.apple.amsaccountsd";
const NOOP: Report = &|_| {};
fn labels(ls: &[&str]) -> Labels {
    ls.iter().map(|s| s.to_string()).collect()
}
fn profile(ls: &[&str]) -> Profile {
    Profile {
        keep: catalog()
            .slimmable()
            .difference(&labels(ls))
            .cloned()
            .collect(),
        ..Default::default()
    }
}

#[derive(Default)]
struct State {
    calls: Vec<String>,
    device_state: String,
    wrong_path: bool,
    roots: Vec<Option<bool>>,
    fail_next_confirm: bool,
    list_confirmations: bool,
    queried: Vec<String>,
    inspect: Option<fn(&Fake, &[&str])>,
    disabled: Labels,
    loaded: Labels,
    failures: Vec<Error>,
    ignore_store: bool,
    ignore_changes: bool,
    stuck: Labels,
    no_root: bool,
    runtime_lists: usize,
    slow_batch: bool,
    fail_ready: bool,
    fail_boot: bool,
    /// Starts that macOS refuses before it accepts one.
    refusals: usize,
    /// Another tool starts the simulator after a refusal.
    started_by_others: bool,
    fail_shutdown: bool,
    interrupt_shutdown: bool,
    missing: Labels,
    mismatch: Labels,
}
struct Fake {
    root: Temp,
    state: Mutex<State>,
    active: AtomicUsize,
    peak: AtomicUsize,
}
impl Fake {
    fn new() -> Self {
        Self {
            root: Temp::new(),
            state: Mutex::default(),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    fn session(&self, state: &str) -> Session<'_> {
        self.state().device_state = state.into();
        let d = Device {
            udid: ID.into(),
            name: "test".into(),
            platform: Platform::Ios,
            state: state.into(),
            set: self.root.0.display().to_string(),
            data_path: self.root.0.join(ID).join("data"),
            runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-18-5".into(),
            os_version: "18.5".into(),
        };
        if !d.data_path.exists() {
            seed(&d.data_path.join("marker"), "");
        }
        let mut sets = DeviceSets::default();
        sets.register(&d.set);
        let mut session = Session::resolved(
            d,
            &sets,
            self,
            Timeouts {
                boot: Duration::from_secs(10),
                spawn: Duration::from_secs(1),
            },
            &self.root.0,
            Instant::now(),
        );
        session.pinned = crate::disk::open_data(&session.device).ok().map(Into::into);
        session
    }
    fn store(&self) -> PathBuf {
        self.root.0.join(format!(
            "com.apple.CoreSimulator.SimDevice.{ID}/disabled.plist"
        ))
    }
    fn count(&self, verb: &str) -> usize {
        self.state()
            .calls
            .iter()
            .filter(|c| c.split_whitespace().next() == Some(verb))
            .count()
    }
    fn save(&self) -> String {
        self.root.0.join("dev.json").display().to_string()
    }
}
fn failure(n: u32, msg: &str) -> Error {
    Error::Simctl {
        args: String::new(),
        status: format!("exit status {n}"),
        output: msg.into(),
    }
}
fn timeout() -> Error {
    Error::Timeout {
        args: String::new(),
        seconds: 1,
    }
}
impl Runner for Fake {
    fn launchd_alive(&self, udid: &str) -> Result<Option<bool>> {
        assert_eq!(udid, ID);
        Ok(self.state().roots.pop().unwrap_or(Some(false)))
    }
    fn confirm(&self, sets: &DeviceSets, d: &Device, limit: Duration) -> Result<Device> {
        if self.state().list_confirmations {
            return sets.find_unique(&d.udid, &d.set, |token| {
                self.state().queried.push(token.into());
                self.run(&d.set, &["list", "devices", "-j"], limit)
            });
        }
        let mut state = self.state();
        if std::mem::take(&mut state.fail_next_confirm) {
            return Err(timeout());
        }
        let mut current = d.clone();
        current.state = state.device_state.clone();
        if state.wrong_path {
            current.data_path = self.root.0.join("different");
        }
        Ok(current)
    }
    fn read_job(&self, path: &Path) -> Option<Vec<u8>> {
        assert!(path.starts_with("/fake/root/System/Library"));
        let name = path.file_stem()?.to_str()?;
        let s = self.state();
        if s.missing.contains(name) {
            return None;
        }
        if name == B && !path.starts_with("/fake/root/System/Library/LaunchAgents") {
            return None;
        }
        let l = if s.mismatch.contains(name) {
            "unmanaged"
        } else {
            name
        };
        let mut data = vec![];
        let dict =
            plist::Dictionary::from_iter([("Label".to_owned(), plist::Value::String(l.into()))]);
        if name == B {
            plist::Value::Dictionary(dict)
                .to_writer_xml(&mut data)
                .unwrap()
        } else {
            plist::Value::Dictionary(dict)
                .to_writer_binary(&mut data)
                .unwrap()
        }
        Some(data)
    }
    fn run(&self, set: &str, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        assert!(!limit.is_zero());
        if args == ["list", "runtimes", "-j"] {
            self.state().runtime_lists += 1;
            assert_eq!(Path::new(set), self.root.0);
            if self.state().no_root {
                return Ok(b"{}".to_vec());
            }
            return Ok(br#"{"runtimes":[{"identifier":"other","runtimeRoot":"/other"},{"identifier":"com.apple.CoreSimulator.SimRuntime.iOS-18-5","runtimeRoot":"/fake/root"}]}"#.to_vec());
        }
        assert_eq!(Path::new(set), self.root.0);
        let cmd = match args {
            ["spawn", ID, "launchctl", rest @ ..] => {
                assert!(limit <= Duration::from_secs(1));
                rest
            }
            ["boot" | "shutdown", ID] | ["bootstatus", ID, "-b"] | ["list", "devices", "-j"] => {
                args
            }
            _ => panic!("unresolved device: {args:?}"),
        };
        if matches!(cmd[0], "disable" | "enable") {
            let count = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(count, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(3));
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
        let inspect = self.state().inspect;
        if let Some(inspect) = inspect {
            inspect(self, cmd);
        }
        let mut s = self.state();
        s.calls.push(cmd.join(" "));
        if args[0] == "spawn"
            && let Some(e) = s.failures.pop()
        {
            return Err(e);
        }
        match cmd {
            ["boot", _] if s.refusals > 0 => {
                s.refusals -= 1;
                if s.started_by_others {
                    s.device_state = "Booting".into();
                }
                return Err(failure(
                    22,
                    "An error was encountered processing the command (domain=NSPOSIXErrorDomain, code=22):\nThe operation couldn’t be completed.",
                ));
            }
            ["boot", _] if s.fail_boot => return Err(failure(1, "no space left on device")),
            ["boot", _] => {}
            ["bootstatus", _, _] => {
                s.device_state = "Booted".into();
                if s.fail_ready {
                    return Err(failure(1, "still booting"));
                }
                if !s.ignore_store
                    && let Ok(v) = plist::Value::from_file(self.store())
                {
                    s.disabled = v
                        .as_dictionary()
                        .unwrap()
                        .iter()
                        .filter(|(_, v)| v.as_boolean() == Some(true))
                        .map(|(k, _)| k.clone())
                        .collect()
                }
            }
            ["shutdown", _] if s.fail_shutdown => return Err(failure(1, "busy")),
            ["shutdown", _] if s.interrupt_shutdown => {
                s.device_state = "Shutting Down".into();
                // SAFETY: only the isolated shutdown test enables this branch.
                assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
            }
            ["shutdown", _] => s.device_state = "Shutdown".into(),
            ["list", "devices", "-j"] => {
                let path = if s.wrong_path {
                    self.root.0.join("different")
                } else {
                    self.root.0.join(ID).join("data")
                };
                return Ok(serde_json::to_vec(
                    &serde_json::json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-18-5":[{"isAvailable":true,"udid":ID,"state":s.device_state,"dataPath":path}]}}),
                )
                .unwrap());
            }
            ["print-disabled", "system"] => {
                return Ok(s
                    .disabled
                    .iter()
                    .map(|l| format!("{l:?} => disabled\n"))
                    .collect::<String>()
                    .into_bytes());
            }
            ["list"] => {
                return Ok(s
                    .loaded
                    .iter()
                    .map(|l| format!("- 0 {l}\n"))
                    .collect::<String>()
                    .into_bytes());
            }
            ["load" | "unload", "-w", paths @ ..] | ["bootstrap", "system", paths @ ..] => {
                assert!(!paths.is_empty() && paths.len() <= 64);
                if s.slow_batch {
                    return Err(timeout());
                }
                for p in paths {
                    let l = Path::new(p).file_stem().unwrap().to_str().unwrap();
                    assert!(catalog().managed().contains(l) && !s.mismatch.contains(l));
                    if s.ignore_changes {
                        continue;
                    }
                    if cmd[0] == "unload" {
                        s.disabled.insert(l.into());
                        if !s.stuck.contains(l) {
                            s.loaded.remove(l);
                        }
                    } else {
                        s.disabled.remove(l);
                        if !s.stuck.contains(l) {
                            s.loaded.insert(l.into());
                        }
                    }
                }
            }
            [verb, target] => {
                let l = target.strip_prefix("system/").unwrap();
                assert!(catalog().managed().contains(l));
                if !s.ignore_changes {
                    match *verb {
                        "disable" => {
                            s.disabled.insert(l.into());
                        }
                        "enable" => {
                            s.disabled.remove(l);
                        }
                        "bootout" => {
                            if !s.loaded.remove(l) {
                                return Err(failure(3, "No such process"));
                            }
                        }
                        _ => panic!("unexpected {cmd:?}"),
                    }
                }
            }
            _ => panic!("unexpected {cmd:?}"),
        }
        Ok(vec![])
    }
}

fn seed_shutdown_plist(f: &Fake) {
    seed(
        &f.root.0.join(ID).join("device.plist"),
        &format!(
            "<plist version=\"1.0\"><dict><key>UDID</key><string>{ID}</string><key>state</key><integer>1</integer></dict></plist>"
        ),
    );
}
#[test]
fn shutdown_command_skips_every_non_booted_state() {
    for state in ["Creating", "Shutdown", "Booting", "Shutting Down"] {
        let f = Fake::new();
        assert!(!f.session(state).shutdown_if_booted().unwrap());
        assert!(f.state().calls.is_empty());
    }
}

#[test]
fn shutdown_needs_simctl_even_with_matching_plist() {
    let f = Fake::new();
    seed_shutdown_plist(&f);
    assert!(f.session("Booted").shutdown_if_booted().unwrap());
    assert_eq!(
        f.state().calls,
        [format!("shutdown {ID}"), "list devices -j".into()]
    );
}

#[test]
fn status_and_verify_use_live_state_and_sorted_drift() {
    let f = Fake::new();
    let s = f.session("Booted");
    seed(
        &f.store(),
        "<plist version=\"1.0\"><dict><key>com.apple.searchd</key><true/></dict></plist>",
    );
    let stock = s.status(true).unwrap();
    assert_eq!(
        serde_json::to_string(&stock).unwrap(),
        format!(
            r#"{{"managedDisabled":0,"managedTotal":{},"booted":true,"persistent":true,"verdict":"stock"}}"#,
            catalog().slimmable().len()
        )
    );
    let p = profile(&[B, A, C]);
    assert_eq!(s.verify(&p).unwrap().missing, [C, A, B]);
    f.state().disabled = labels(&[C, A, B, "unmanaged"]);
    let st = s.status(true).unwrap();
    assert_eq!(st.managed_disabled, 3);
    assert_eq!(st.verdict, "partially slim");
    assert_eq!(st.dropped.len(), 2);
    assert_eq!(st.dropped[0].id, "siri");
    assert_eq!(st.dropped[1].labels, [A, B]);
    assert!(s.status(false).unwrap().dropped.is_empty());
    assert_eq!(
        serde_json::to_string(&s.verify(&p).unwrap()).unwrap(),
        format!(r#"{{"udid":"{ID}","ok":true}}"#)
    );
    f.state().disabled = labels(&[B, "com.apple.assistantd", "unmanaged"]);
    let r = s.verify(&p).unwrap();
    assert!(!r.ok);
    assert_eq!(r.missing, [C, A]);
    assert_eq!(r.extra, ["com.apple.assistantd"]);
    assert!(f.session("Shutdown").status(false).is_err());
}

const MANIFEST: &str = r#"{"idleSeconds":30,"jobs":["dev.simslim.auto.ours","dev.simslim.auto.slimmed"],"disabled":["ours"]}"#;
const OVERRIDES: &str = r#"<plist version="1.0"><dict>
  <key>ours</key><true/>
  <key>theirs</key><true/>
  <key>stock.enabled</key><false/>
  <key>slimmed</key><true/>
</dict></plist>"#;
const UNRELATED: [&str; 9] = [
    "com.example.mine.plist",
    "dev.simslim.auto.backup.txt",
    "dev.simslim.autox.keep.plist",
    "com.example.dev.simslim.auto.other.plist",
    "dev.simslim.auto.ours.plist.bak",
    "dev.simslim.other.plist",
    "com.example.one.plist",
    "com.example.two.plist",
    "com.example.three.plist",
];

fn assert_only_unrelated(jobs: &Path) {
    assert_eq!(fs::read_dir(jobs).unwrap().count(), UNRELATED.len());
    for name in UNRELATED {
        assert_eq!(fs::read_to_string(jobs.join(name)).unwrap(), name);
    }
}

fn legacy_fixture(f: &Fake) -> (PathBuf, PathBuf) {
    let lib = f.root.0.join(ID).join("data/Library");
    let state = lib.join("simslim");
    let jobs = lib.join("job-fixtures");
    seed(&state.join("auto.json"), MANIFEST);
    for name in [
        "ready",
        "started/123",
        "auto.log",
        "auto.json.tmp",
        "libauto.dylib.tmp",
        "libauto.dylib",
    ] {
        seed(&state.join(name), "");
    }
    for name in [
        "dev.simslim.auto.ours.plist",
        "dev.simslim.auto.slimmed.plist",
        "dev.simslim.auto.unrecorded.plist",
    ] {
        seed(&jobs.join(name), "");
    }
    for name in UNRELATED {
        seed(&jobs.join(name), name);
    }
    seed(&f.store(), OVERRIDES);
    (state, jobs)
}

#[test]
fn stale_booted_plist_does_not_delay_shutdown() {
    let f = Fake::new();
    seed(
        &f.root.0.join(ID).join("device.plist"),
        &format!(
            "<plist><dict><key>UDID</key><string>{ID}</string><key>state</key><integer>3</integer></dict></plist>"
        ),
    );
    let mut s = f.session("Booted");
    s.timeouts.boot = Duration::from_secs(1);
    s.configure(Some(&profile(&[A])), false, NOOP).unwrap();
    assert_eq!(f.count("list"), 1);
    assert_eq!(f.count("boot"), 1);
}

#[test]
fn preserve_preboot_failure_never_shuts_down() {
    let f = Fake::new();
    let mut s = f.session("Shutdown");
    s.device.os_version = "17.0".into();
    assert!(s.configure(Some(&profile(&[A])), true, NOOP).is_err());
    assert!(f.state().calls.is_empty());
}

#[test]
fn go_restore_and_bootstatus_error_prefixes() {
    for (fail_ready, fail_shutdown) in [(true, true), (false, true), (true, false)] {
        let f = Fake::new();
        f.state().fail_shutdown = fail_shutdown;
        f.state().fail_ready = fail_ready;
        let err = f
            .session("Shutdown")
            .configure(None, true, NOOP)
            .unwrap_err();
        let restore = "restore original shutdown state: simctl shutdown: exit status 1: busy";
        let boot = format!(
            "xcrun simctl --set {} bootstatus {ID} -b: exit status 1: still booting",
            f.root.0.display()
        );
        let expected = if fail_ready && fail_shutdown {
            format!("{boot}; additionally could not restore original shutdown state: {restore}")
        } else if fail_shutdown {
            restore.into()
        } else {
            boot
        };
        assert_eq!(err.to_string(), expected);
    }
}

#[test]
fn planted_runtime_cannot_override_simctl() {
    if std::env::var_os("LEANSIM_TEST_RUNTIME").is_some() {
        let f = Fake::new();
        let s = f.session("Booted");
        assert_eq!(s.runtime_root(), Some("/fake/root".into()));
        f.state().no_root = true;
        assert_eq!(s.runtime_root(), None);
        return;
    }
    let temp = Temp::new();
    let contents=temp.0.join("Platforms/test.platform/Library/Developer/CoreSimulator/Profiles/Runtimes/stale.simruntime/Contents");
    seed(
        &contents.join("Info.plist"),
        r#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.apple.CoreSimulator.SimRuntime.iOS-18-5</string></dict></plist>"#,
    );
    seed(&contents.join("Resources/RuntimeRoot/file"), "");
    let mut cmd = crate::simctl::isolated("launchd::tests::planted_runtime_cannot_override_simctl");
    cmd.env("LEANSIM_TEST_RUNTIME", "1")
        .env("DEVELOPER_DIR", &temp.0);
    crate::simctl::run_isolated(cmd).unwrap();
}

#[test]
fn readonly_commands_share_a_retry_deadline() {
    for command in ["status", "verify", "doctor"] {
        let f = Fake::new();
        let d = f.session("Booted").device;
        f.state().failures.push(timeout());
        let s = Session::resolved(
            d,
            &DeviceSets::default(),
            &f,
            Timeouts {
                boot: Duration::from_millis(15),
                spawn: Duration::from_secs(1),
            },
            &f.root.0,
            Instant::now(),
        );
        let result = match command {
            "status" => s.status(false).map(|_| ()),
            "verify" => s.verify(&Profile::default()).map(|_| ()),
            _ => s.read_disabled().map(|_| ()),
        };
        assert!(result.is_err());
        assert_eq!(f.count("print-disabled"), 1);
    }
}

#[test]
fn unconfirmed_shutdown_prevents_offline_changes_and_boot() {
    for on in [false, true] {
        let f = Fake::new();
        seed_shutdown_plist(&f);
        f.state().disabled = if on { Labels::new() } else { labels(&[A]) };
        f.state().inspect = Some(|f, cmd| {
            if cmd == ["shutdown", ID] {
                f.state().wrong_path = true;
            }
        });
        let p = profile(&[A]);
        let result = f.session("Booted").configure(on.then_some(&p), false, NOOP);
        assert!(matches!(result, Err(Error::NoSuchDevice(_))));
        assert_eq!(f.count("shutdown"), 1);
        assert_eq!(f.count("boot"), 0);
        assert!(!f.store().exists());
    }
}

#[test]
fn new_orphan_after_check_is_never_unlinked() {
    let f = Fake::new();
    let jobs = f.root.0.join(ID).join("data/Library/job-fixtures");
    seed(&jobs.join("dev.simslim.auto.enabled.plist"), "");
    seed(&f.store(), OVERRIDES);
    let late = jobs.join("dev.simslim.auto.ours.plist");
    let result = f.session("Shutdown").configure(None, false, &|line| {
        if line.starts_with("Warning") {
            seed(&late, "keep");
        }
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&late).unwrap(), "keep");
    assert_eq!(f.count("boot"), 0);
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn swapped_data_directory_stops_legacy_removal() {
    let f = Fake::new();
    let (_, jobs) = legacy_fixture(&f);
    let err = f
        .session("Booted")
        .configure(None, false, &|line| {
            if line.starts_with("Removing") {
                f.root.move_aside(&f.root.0.join(ID).join("data"));
                legacy_fixture(&f);
            }
        })
        .unwrap_err();
    assert!(err.to_string().contains("directory changed"));
    assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
    assert_eq!(f.count("boot"), 0);
}

#[test]
fn replacement_at_same_path_invalidates_pending_mutations() {
    let f = Fake::new();
    let mut session = f.session("Shutdown");
    let dir = &session.device.data_path;
    f.root.move_aside(dir);
    seed(&dir.join("new"), "");
    assert!(session.boot(NOOP).is_err());
    assert!(session.shutdown().is_err());
    assert!(
        session
            .configure(Some(&profile(&[A])), false, NOOP)
            .is_err()
    );
    assert!(
        session
            .services(&services(&[A], true, &f.save()).unwrap(), NOOP)
            .is_err()
    );
    assert!(!f.store().exists());
    assert!(!Path::new(&f.save()).exists());
    assert!(f.state().calls.is_empty());
}

#[test]
fn changed_identity_after_live_reads_blocks_writes() {
    for enable in [false, true] {
        let f = Fake::new();
        f.state().inspect = Some(|f, cmd| {
            if cmd == ["print-disabled", "system"] {
                f.state().wrong_path = true;
            }
        });
        let result = f
            .session("Booted")
            .services(&services(&[A], enable, &f.save()).unwrap(), NOOP);
        assert!(result.is_err());
        assert!(!Path::new(&f.save()).exists());
        for verb in [
            "load",
            "unload",
            "enable",
            "disable",
            "bootout",
            "bootstrap",
        ] {
            assert_eq!(f.count(verb), 0);
        }
    }
}

#[test]
fn counts_follow_live_state_only_while_booted() {
    let f = Fake::new();
    let s = f.session("Shutdown");
    assert_eq!(s.counts().unwrap(), (0, 173));
    seed(
        &f.store(),
        &format!(
            r#"<plist version="1.0"><dict><key>{A}</key><true/><key>foreign</key><true/><key>{C}</key><false/></dict></plist>"#
        ),
    );
    assert_eq!(s.counts().unwrap(), (1, 173));
    assert!(f.state().calls.is_empty());
    f.state().disabled = labels(&[A, B, "foreign"]);
    let live = f.session("Booted");
    assert_eq!(live.counts().unwrap(), (2, 173));
    assert_eq!(f.state().calls, ["print-disabled system"]);
    f.state().failures.push(failure(1, "bad"));
    assert_eq!(
        live.counts().unwrap_err().to_string(),
        "launchctl print-disabled: exit status 1: bad"
    );
}

#[test]
fn replacement_after_progress_cannot_redirect_store_write() {
    let f = Fake::new();
    let mut s = f.session("Shutdown");
    let data = s.device.data_path.clone();
    let result = s.configure(Some(&profile(&[A])), false, &|message| {
        if message.starts_with("Reconfiguring") {
            f.root.move_aside(&data);
            seed(&data.join("replacement"), "");
        }
    });
    assert!(matches!(result, Err(Error::NoSuchDevice(_))));
    assert!(!f.store().exists());
    assert_eq!(f.count("boot"), 0);
}

#[test]
fn failed_confirmation_before_boot_does_not_trigger_preserve_shutdown() {
    let f = Fake::new();
    let mut session = f.session("Shutdown");
    f.state().fail_next_confirm = true;
    assert!(matches!(
        session.configure(None, true, NOOP),
        Err(Error::Timeout { .. })
    ));
    assert_eq!(f.count("boot"), 0);
    assert_eq!(f.count("shutdown"), 0);
}

#[test]
fn changed_set_alias_cannot_redirect_a_pending_action() {
    let f = Fake::new();
    let mut session = f.session("Booted");
    let alias = f.root.0.join("alias");
    link(&alias, &f.root.0);
    session.device.set = alias.display().to_string();
    let other = Temp::new();
    seed(&other.0.join(ID).join("data/marker"), "");
    f.root.move_aside(&alias);
    link(&alias, &other.0);
    assert!(matches!(session.shutdown(), Err(Error::NoSuchDevice(_))));
    assert!(f.state().calls.is_empty());
}

#[test]
fn expanded_restore_cannot_make_the_store_unreadable() {
    let f = Fake::new();
    let (state, _) = legacy_fixture(&f);
    // XML escapes ampersands, so this valid manifest would create a >1 MiB store.
    let manifest = serde_json::json!({"disabled":["&".repeat(220_000)]}).to_string();
    seed(&state.join("auto.json"), &manifest);
    let err = f
        .session("Shutdown")
        .configure(None, false, NOOP)
        .unwrap_err();
    assert!(err.to_string().contains("file exceeds 1 MiB"));
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
    assert_eq!(
        fs::read_to_string(state.join("auto.json")).unwrap(),
        manifest
    );
    assert_eq!(f.count("boot"), 0);
}

#[test]
fn on_no_reboot_shares_runtime_listing_with_cache_warning() {
    let f = Fake::new();
    let mut session = f.session("Booted");
    session.missing_dyld_cache();
    session.no_reboot(&profile(&[A]), NOOP).unwrap();
    assert_eq!(f.state().runtime_lists, 1);
}

fn services(ids: &[&str], enable: bool, path: &str) -> Result<Services> {
    Services::new(
        ids.iter().map(|s| s.to_string()).collect(),
        enable,
        path.into(),
    )
}

mod configuration;
mod disk_cleanup;
mod legacy_undo;
mod live_services;
mod lost_list;
mod only_set;

#[test]
fn a_refused_start_is_tried_again() {
    for (refusals, starts, ok) in [(0, 1, true), (4, 5, true), (9, 5, false)] {
        let f = Fake::new();
        f.state().refusals = refusals;
        let result = f.session("Shutdown").boot(NOOP);
        assert_eq!((f.count("boot"), result.is_ok()), (starts, ok));
        if let Err(e) = result {
            assert!(e.to_string().contains("code=22"), "{e}");
        }
    }
    let f = Fake::new();
    f.state().refusals = 1;
    f.state().started_by_others = true;
    let mut attempted = false;
    f.session("Shutdown").ready(false, &mut attempted).unwrap();
    assert_eq!((f.count("boot"), f.count("bootstatus")), (1, 1));
    assert!(!attempted, "not ours to shut down again");

    let f = Fake::new();
    f.state().fail_boot = true;
    assert!(f.session("Shutdown").boot(NOOP).is_err());
    assert_eq!(f.count("boot"), 1, "any other failure is final");
}
