use super::*;
use crate::fs_writes::{
    clone::Paths,
    fixtures::{Temp, link, seed},
};
use leansim_core::{Platform, catalog};
use serde_json::json;
use std::{path::PathBuf, sync::Mutex};

const SOURCE: &str = "11111111-1111-1111-1111-111111111111";
const TARGET: &str = "22222222-2222-2222-2222-22222222222A";
const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";

#[derive(Default)]
struct State {
    calls: Vec<Vec<String>>,
    booted: [bool; 2],
    target: bool,
    unavailable: bool,
    unknown: bool,
    unexpected: bool,
    timeout: bool,
    swap: bool,
    vanish: bool,
    fail_delete: bool,
    fail_restore: bool,
    output: String,
    disabled: String,
}
struct Fake {
    root: Temp,
    state: Mutex<State>,
}
impl Fake {
    fn new() -> Self {
        let f = Self {
            root: Temp::new(),
            state: Mutex::new(State {
                output: format!("\n{TARGET}\n"),
                ..State::default()
            }),
        };
        for id in [SOURCE, TARGET] {
            seed(&f.path(id).join("Library/data"), "fixture")
        }
        f
    }
    fn path(&self, id: &str) -> PathBuf {
        self.root.0.join(id).join("data")
    }
    fn device(&self, id: &str) -> Device {
        let booted = self.state.lock().unwrap().booted[usize::from(id == TARGET)];
        Device {
            udid: id.into(),
            name: "QA".into(),
            set: self.root.0.display().to_string(),
            platform: Platform::Ios,
            os_version: "26.5".into(),
            runtime_id: RUNTIME.into(),
            state: if booted { "Booted" } else { "Shutdown" }.into(),
            data_path: self.path(id),
        }
    }
    fn op(&self) -> Operation<'_> {
        let boot = Duration::from_secs(20);
        Operation {
            sets: DeviceSets::only(vec![self.root.0.display().to_string()]).unwrap(),
            pins: Default::default(),
            runner: self,
            deadline: Instant::now() + boot,
            store_root: &self.root.0,
            timeouts: Timeouts { boot, spawn: boot },
            audit: |_, _| Ok(()),
            same_name: false,
        }
    }
    fn mutations(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let mut result = vec![];
        for (i, call) in state.calls.iter().enumerate() {
            if matches!(call[0].as_str(), "list" | "spawn") {
                continue;
            }
            assert_eq!(state.calls[i - 1], ["list", "devices", "-j"]);
            let which = match call[1].as_str() {
                SOURCE => "source",
                TARGET => "target",
                _ => panic!("unmatched {call:?}"),
            };
            result.push(format!("{} {which}", call[0]));
        }
        result
    }
}
impl Runner for Fake {
    fn launchd_alive(&self, _: &str) -> Result<Option<bool>> {
        Ok(Some(false))
    }
    fn confirm(&self, _: &DeviceSets, _: &Device, _: Duration) -> Result<Device> {
        unreachable!()
    }
    fn run(&self, set: &str, args: &[&str], _: Duration) -> Result<Vec<u8>> {
        assert_eq!(set, self.root.0.to_str().unwrap());
        let mut s = self.state.lock().unwrap();
        s.calls.push(args.iter().map(|s| s.to_string()).collect());
        if args == ["list", "devices", "-j"] {
            let entry = |id: &str, i: usize| json!({"udid":id,"isAvailable":i==0 || !s.unavailable,"dataPath":self.path(id),"state":if s.booted[i]{"Booted"}else{"Shutdown"}});
            let mut devices = vec![entry(SOURCE, 0)];
            if s.target {
                let mut target = entry(TARGET, 1);
                target["name"] = json!("New Phone");
                if s.unexpected {
                    target["dataPath"] = json!(self.root.0.join("unexpected"));
                }
                if s.unknown {
                    return Ok(json!({"devices":{(RUNTIME):devices,"unknown":[target]}})
                        .to_string()
                        .into_bytes());
                }
                devices.push(target)
            }
            return Ok(json!({"devices":{(RUNTIME):devices}})
                .to_string()
                .into_bytes());
        }
        let i = match args[1] {
            SOURCE => 0,
            TARGET => 1,
            _ => panic!("{args:?}"),
        };
        match args {
            ["boot", SOURCE] if s.fail_restore && s.target => {
                return Err(Error::Other("restore failed".into()));
            }
            ["boot", id] => {
                s.booted[i] = true;
                let store = self.root.0.join(format!(
                    "com.apple.CoreSimulator.SimDevice.{id}/disabled.plist"
                ));
                if let Ok(list) = plist::Value::from_file(store) {
                    s.disabled = list
                        .as_dictionary()
                        .unwrap()
                        .iter()
                        .filter(|(_, off)| off.as_boolean() == Some(true))
                        .map(|(label, _)| format!("\"{label}\" => disabled\n"))
                        .collect();
                }
            }
            ["shutdown", _] => {
                s.booted[i] = false;
                if s.swap && i == 1 {
                    self.root.move_aside(&self.path(TARGET));
                    seed(&self.path(TARGET).join("new"), "replaced");
                }
                if s.vanish && i == 1 {
                    s.target = false
                }
            }
            ["bootstatus", _, "-b"] => assert!(s.booted[i]),
            ["spawn", _, "launchctl", "print-disabled", "system"] => {
                assert!(s.booted[i]);
                return Ok(s.disabled.clone().into_bytes());
            }
            ["clone", SOURCE, "copy"] => {
                assert!(!s.booted[0]);
                s.target = true;
                if s.timeout {
                    return Err(Error::Timeout {
                        args: args.join(" "),
                        seconds: 1,
                    });
                }
                return Ok(s.output.clone().into_bytes());
            }
            ["delete", TARGET] if s.fail_delete => {
                return Err(Error::Simctl {
                    args: args.join(" "),
                    status: "exit status 1".into(),
                    output: "busy".into(),
                });
            }
            ["delete", TARGET] => s.target = false,
            ["erase", _] | ["rename", _, "new"] => {}
            _ => panic!("{args:?}"),
        }
        Ok(vec![])
    }
}

#[test]
fn normalize_simulator_name() {
    for (input, want) in [
        ("QA iPhone", "QA iPhone"),
        ("  QA iPhone  ", "QA iPhone"),
        ("Démo 📱", "Démo 📱"),
    ] {
        assert_eq!(normalize_name(input).unwrap(), want);
    }
    assert!(normalize_name(&"📱".repeat(128)).is_ok());
    for invalid in ["   ", "QA\nPhone", &"a".repeat(129)] {
        assert!(normalize_name(invalid).is_err())
    }
}

#[test]
fn exact_id_even_after_shutdown() {
    let f = Fake::new();
    for alias in [
        "all",
        "booted",
        "unused",
        "not-a-udid",
        "00000000-0000-0000-0000-00000000000Z",
    ] {
        assert!(f.op().remove(&f.device(alias), "delete").is_err());
    }
    assert!(f.mutations().is_empty());
    {
        let mut s = f.state.lock().unwrap();
        s.target = true;
        s.booted[1] = true;
        s.vanish = true;
    }
    assert!(f.op().remove(&f.device(TARGET), "delete").is_err());
    assert_eq!(f.mutations(), ["shutdown target"]);
}

#[test]
fn management_rechecks_device_path_and_runtime() {
    let f = Fake::new();
    let mut device = f.device(SOURCE);
    device.data_path = f.path(TARGET);
    assert!(f.op().remove(&device, "erase").is_err());
    device.data_path = f.path(SOURCE);
    device.runtime_id = "other".into();
    assert!(f.op().remove(&device, "delete").is_err());
    assert!(f.mutations().is_empty());
}

#[test]
fn rename_does_not_stop_and_erase_only_stops_a_booted_device() {
    let f = Fake::new();
    f.state.lock().unwrap().booted[0] = true;
    let d = f.device(SOURCE);
    f.op().mutate(&d, &["rename", SOURCE, "new"]).unwrap();
    f.op().remove(&d, "erase").unwrap();
    f.op().remove(&f.device(SOURCE), "erase").unwrap();
    assert_eq!(
        f.mutations(),
        [
            "rename source",
            "shutdown source",
            "erase source",
            "erase source"
        ]
    );
}

#[test]
fn clone_captures_only_slimmable_disables_and_restores_state() {
    let f = Fake::new();
    let cat = catalog();
    let label = cat.slimmable().first().unwrap();
    let required = cat.managed().difference(cat.slimmable()).next().unwrap();
    let other = cat.slimmable().last().unwrap();
    f.state.lock().unwrap().disabled =
        format!("\"{label}\" => disabled\n\"{other}\" => enabled\n\"com.example.test\" => true\n");
    let profile = super::clone::profile(&[label.clone(), required.clone(), "other".into()].into());
    assert_eq!(profile.desired(), [label.clone()].into());
    assert_eq!(
        f.op().clone_device(&f.device(SOURCE), "copy").unwrap(),
        TARGET
    );
    assert_eq!(
        f.mutations(),
        [
            "boot source",
            "bootstatus source",
            "shutdown source",
            "clone source",
            "boot target",
            "bootstatus target",
            "shutdown target"
        ]
    );
    let store = f.root.0.join(format!(
        "com.apple.CoreSimulator.SimDevice.{TARGET}/disabled.plist"
    ));
    let saved = plist::Value::from_file(store).unwrap();
    assert_eq!(saved.as_dictionary().unwrap().len(), 1);
    assert_eq!(
        saved.as_dictionary().unwrap()[label].as_boolean(),
        Some(true)
    );
}

#[test]
fn clone_of_a_source_that_lost_its_list_is_slim() {
    let f = Fake::new();
    let label = catalog().slimmable().first().unwrap();
    let record = json!({"version": 1, "udid": SOURCE, "disabled": [label]});
    seed(
        &f.root.0.join(SOURCE).join("leansim.json"),
        &record.to_string(),
    );
    f.op().clone_device(&f.device(SOURCE), "copy").unwrap();
    let store = f.root.0.join(format!(
        "com.apple.CoreSimulator.SimDevice.{TARGET}/disabled.plist"
    ));
    let saved = plist::Value::from_file(store).unwrap();
    assert_eq!(
        saved.as_dictionary().unwrap()[label].as_boolean(),
        Some(true)
    );
}

#[test]
fn invalid_or_preexisting_clone_output_never_arms_cleanup() {
    for (out, existing) in [
        ("", false),
        ("not-a-udid", false),
        ("00000000-0000-0000-0000-00000000000Z", false),
        (SOURCE, false),
        (TARGET, true),
        (&TARGET.to_lowercase(), true),
        (&format!("{TARGET}\n{SOURCE}"), false),
    ] {
        let f = Fake::new();
        {
            let mut s = f.state.lock().unwrap();
            s.output = out.into();
            s.target = existing;
            s.unavailable = existing;
        }
        let err = f.op().clone_device(&f.device(SOURCE), "copy").unwrap_err();
        assert!(err.to_string().contains("simctl clone returned"), "{err}");
        assert_eq!(
            f.mutations(),
            [
                "boot source",
                "bootstatus source",
                "shutdown source",
                "clone source"
            ]
        );
    }
}

fn fail_audit(_: &Paths, _: Instant) -> Result<()> {
    Err(Error::Other("source path open".into()))
}

#[test]
fn failed_clone_deletes_only_new_target_then_restores_source() {
    for fail in [false, true] {
        let f = Fake::new();
        let mut op = f.op();
        op.audit = fail_audit;
        f.state.lock().unwrap().booted[0] = true;
        f.state.lock().unwrap().fail_delete = fail;
        let err = op
            .clone_device(&f.device(SOURCE), "copy")
            .unwrap_err()
            .to_string();
        let end = if fail {
            format!(
                "additionally could not delete the unsafe clone: xcrun simctl --set {} delete {TARGET}: exit status 1: busy; clone {TARGET} still exists",
                f.root.0.display()
            )
        } else {
            "deleted the unsafe clone".into()
        };
        assert_eq!(
            err,
            format!("prepare cloned simulator {TARGET}: source path open; {end}")
        );
        assert!(f.mutations().ends_with(&[
            "shutdown target".into(),
            "delete target".into(),
            "boot source".into(),
            "bootstatus source".into()
        ]));
    }
}

#[test]
fn source_restore_failure_keeps_prepared_clone() {
    let f = Fake::new();
    f.state.lock().unwrap().booted[0] = true;
    f.state.lock().unwrap().fail_restore = true;
    let err = f.op().clone_device(&f.device(SOURCE), "copy").unwrap_err();
    assert!(err.to_string().starts_with(&format!(
        "cloned simulator {TARGET}, but could not restore the source boot state"
    )));
    assert!(f.state.lock().unwrap().target);
}

#[test]
fn refuses_even_malformed_manifest_before_boot() {
    let f = Fake::new();
    for value in ["{}", "bad"] {
        seed(&f.path(SOURCE).join("Library/simslim/auto.json"), value);
        let e = f.op().clone_device(&f.device(SOURCE), "copy").unwrap_err();
        assert_eq!(
            e.to_string(),
            if value == "{}" {
                "services on this simulator start on demand (`simslim auto`); run `leansim on` or `leansim off` first"
            } else {
                "legacy replacement files are present on this simulator; run `leansim on` or `leansim off` first"
            }
        );
    }
    assert!(f.mutations().is_empty());
}

#[test]
fn repair_rejects_different_platform_at_same_version_and_cross_set() {
    let f = Fake::new();
    let mut d = f.device(TARGET);
    d.platform = Platform::TvOs;
    let e = f.op().repair(&f.device(SOURCE), &d).unwrap_err();
    assert_eq!(
        e.to_string(),
        "source and clone runtimes differ (iOS 26.5 and tvOS 26.5)"
    );
    d.set = "default".into();
    assert!(f.op().repair(&f.device(SOURCE), &d).is_err());
    assert!(f.mutations().is_empty());
}

#[test]
fn repair_stops_target_first_and_never_deletes_it() {
    for (boot, fail) in [(true, false), (false, false), (true, true)] {
        let f = Fake::new();
        let mut op = f.op();
        if fail {
            op.audit = fail_audit
        }
        f.state.lock().unwrap().target = true;
        f.state.lock().unwrap().booted = [true, boot];
        let file = f.path(TARGET).join("Library/link");
        link(&file, &f.path(SOURCE));
        let result = op.repair(&f.device(SOURCE), &f.device(TARGET));
        assert_eq!(result.is_err(), fail, "{result:?}");
        assert_eq!(file.read_link().unwrap(), f.path(TARGET));
        if boot {
            assert!(
                f.mutations()
                    .starts_with(&["shutdown target".into(), "shutdown source".into()])
            );
        }
        let s = f.state.lock().unwrap();
        assert_eq!(s.booted, [true, boot && !fail]);
        assert!(s.target);
    }
}

#[test]
fn rollback_never_deletes_after_losing_the_clone() {
    let f = Fake::new();
    f.state.lock().unwrap().vanish = true;
    let mut op = f.op();
    op.audit = fail_audit;
    let e = op.clone_device(&f.device(SOURCE), "copy").unwrap_err();
    assert!(
        e.to_string()
            .contains("additionally could not delete the unsafe clone")
    );
    assert!(!f.mutations().iter().any(|call| call.starts_with("delete ")));
}

#[test]
fn missing_data_never_boots_and_reports_the_path() {
    let f = Fake::new();
    let mut d = f.device(SOURCE);
    d.data_path = f.root.0.join("missing").join(SOURCE).join("data");
    let err = f.op().clone_device(&d, "copy").unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "locate simulator data: lstat {}: no such file or directory",
            d.data_path.display()
        )
    );
    assert!(f.mutations().is_empty());
}

#[test]
fn rollback_uses_raw_listing_for_unusable_clones() {
    for mode in 0..3 {
        let f = Fake::new();
        {
            let mut s = f.state.lock().unwrap();
            s.unavailable = mode == 0;
            s.unknown = mode == 1;
            s.unexpected = mode == 2;
        }
        let err = f.op().clone_device(&f.device(SOURCE), "copy").unwrap_err();
        assert!(
            err.to_string().contains("deleted the unsafe clone"),
            "{err}"
        );
        assert_eq!(f.mutations().last().unwrap(), "delete target");
    }
}
#[test]
fn ambiguous_clone_lists_new_devices_without_deleting() {
    for timeout in [false, true] {
        let f = Fake::new();
        f.state.lock().unwrap().output = "not an id".into();
        f.state.lock().unwrap().timeout = timeout;
        let err = f
            .op()
            .clone_device(&f.device(SOURCE), "copy")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(TARGET)
                && err.contains("New Phone")
                && !err.rsplit_once("new devices").unwrap().1.contains(SOURCE),
            "{err}"
        );
        assert!(!f.mutations().contains(&"delete target".into()));
    }
}
#[test]
fn replaced_data_directory_blocks_delete_and_rollback() {
    for rollback in [false, true] {
        let f = Fake::new();
        let mut op = f.op();
        f.state.lock().unwrap().swap = true;
        if rollback {
            op.audit = fail_audit;
            let err = op.clone_device(&f.device(SOURCE), "copy").unwrap_err();
            assert!(err.to_string().contains("still exists"), "{err}");
        } else {
            f.state.lock().unwrap().target = true;
            f.state.lock().unwrap().booted[1] = true;
            assert!(op.remove(&f.device(TARGET), "delete").is_err());
        }
        assert!(!f.mutations().contains(&"delete target".into()));
    }
}
#[test]
fn lowercase_input_requires_exact_listed_spelling() {
    let f = Fake::new();
    f.state.lock().unwrap().target = true;
    assert!(
        f.op()
            .remove(&f.device(&TARGET.to_ascii_lowercase()), "delete")
            .is_err()
    );
    assert!(f.mutations().is_empty());
}

#[test]
fn interrupt_after_deadline_rolls_back_and_restores_source() {
    const MODE: &str = "LEANSIM_TEST_MANAGE_INTERRUPT";
    let Ok(mode) = std::env::var(MODE) else {
        for mode in ["clone", "repair"] {
            let mut cmd = crate::simctl::isolated(
                "manage::tests::interrupt_after_deadline_rolls_back_and_restores_source",
            );
            cmd.env(MODE, mode);
            crate::simctl::run_isolated(cmd).unwrap();
        }
        return;
    };
    crate::simctl::install_signal_handlers().unwrap();
    let repair = mode == "repair";
    let f = Fake::new();
    f.state.lock().unwrap().booted = [true, repair];
    f.state.lock().unwrap().target = repair;
    let mut op = f.op();
    op.deadline = Instant::now() + Duration::from_millis(500);
    op.audit = |_, deadline| {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        // SAFETY: only the isolated test process receives this signal.
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        Ok(())
    };
    let source = f.device(SOURCE);
    let error = if repair {
        op.repair(&source, &f.device(TARGET)).unwrap_err()
    } else {
        op.clone_device(&source, "copy").unwrap_err()
    };
    assert!(error.to_string().contains("context canceled"), "{error}");
    assert!(crate::simctl::check_cancelled().is_err());
    assert!(
        f.mutations()
            .ends_with(&["boot source".into(), "bootstatus source".into()])
    );
    assert_eq!(f.mutations().contains(&"delete target".into()), !repair);
    let state = f.state.lock().unwrap();
    assert_eq!(state.target, repair);
    assert_eq!(state.booted, [true, false]);
}

#[test]
fn rollback_does_not_follow_replaced_set() {
    let f = Fake::new();
    let mut source = f.device(SOURCE);
    let sets = Temp::new();
    let replacement = Temp::new();
    let alias = sets.0.join("alias");
    link(&alias, &f.root.0);
    source.set = alias.display().to_string();
    let mut op = f.op();
    op.sets.tokens = vec![source.set.clone()];
    op.pin_set(&source).unwrap();
    sets.move_aside(&alias);
    link(&alias, &replacement.0);
    assert!(op.mutation_listing(&source, TARGET).is_err());
    assert!(f.state.lock().unwrap().calls.is_empty());
}

#[test]
fn malformed_legacy_job_blocks_clone_before_boot() {
    for name in ["dev.simslim.auto..plist", "dev.simslim.auto.plist"] {
        let f = Fake::new();
        seed(
            &f.path(SOURCE).join("Library/job-fixtures").join(name),
            "fixture",
        );
        assert!(f.op().clone_device(&f.device(SOURCE), "copy").is_err());
        assert!(f.mutations().is_empty());
    }
}

#[test]
fn aliased_set_cannot_hide_a_protected_ancestor() {
    let f = Fake::new();
    let real = f.root.0.join("job-fixtures");
    for id in [SOURCE, TARGET] {
        seed(&real.join(id).join("data/marker"), "fixture");
    }
    let alias = f.root.0.join("alias");
    link(&alias, &real);
    let device = |id: &str| Device {
        data_path: alias.join(id).join("data"),
        set: alias.display().to_string(),
        ..f.device(id)
    };
    assert!(Paths::new(&device(SOURCE), &device(TARGET)).is_err());
}

#[test]
fn rename_reports_a_vanished_device_before_an_invalid_name() {
    let f = Arc::new(Fake::new());
    f.state.lock().unwrap().target = true;
    let (_outside, sets) = crate::fs_writes::fixtures::Excluded::pool(&f.root.0);
    let fake = f.clone();
    let tool = Simctl::fake(&f.root.0, move |set, args| {
        let result = fake.run(set, args, SHUTDOWN);
        fake.state.lock().unwrap().target = false;
        result
    });
    let manager = Manager::new(&tool, &sets, f.op().timeouts);
    assert!(matches!(
        manager.rename(TARGET, " "),
        Err(Error::NoSuchDevice(id)) if id == TARGET
    ));
    assert!(f.mutations().is_empty());
}

#[test]
fn only_set_management_and_clone_lifecycle_stay_in_the_pool() {
    let f = Arc::new(Fake::new());
    let (_outside, sets) = crate::fs_writes::fixtures::Excluded::pool(&f.root.0);
    let fake = f.clone();
    let tool = Simctl::fake(&f.root.0, move |set, args| fake.run(set, args, SHUTDOWN));
    let manager = Manager::new(&tool, &sets, f.op().timeouts);
    manager.rename(SOURCE, " new ").unwrap();
    // Without a device_set.plist, discovery also needs one listing.
    assert_eq!(
        f.state.lock().unwrap().calls,
        [
            ["list", "devices", "-j"],
            ["list", "devices", "-j"],
            ["rename", SOURCE, "new"]
        ]
    );
    manager.erase(SOURCE).unwrap();
    let mut op = manager.operation(SHUTDOWN);
    op.audit = |_, _| Ok(());
    let source = manager.find(&op, SOURCE).unwrap();
    assert_eq!(op.clone_device(&source, "copy").unwrap(), TARGET);
    op.repair(&source, &manager.find(&op, TARGET).unwrap())
        .unwrap();
    manager.delete(TARGET).unwrap();
    assert!(!f.state.lock().unwrap().target);
}
