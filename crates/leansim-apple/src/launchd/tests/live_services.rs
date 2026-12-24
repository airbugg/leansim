use super::*;
#[test]
fn batch_checks_binary_xml_labels_and_retries_stuck_jobs() {
    let f = Fake::new();
    f.state().loaded = labels(&[A, B, C]);
    f.state().stuck = labels(&[A]);
    f.state().mismatch = labels(&[C]);
    let mut s = f.session("Booted");
    assert!(s.no_reboot(&profile(&[A, B, C]), NOOP).unwrap());
    assert_eq!(f.count("unload"), 1);
    assert_eq!(f.count("disable"), 2);
    assert_eq!(f.count("bootout"), 2);
    assert!(
        f.state()
            .calls
            .iter()
            .any(|c| c.contains("LaunchAgents/com.apple.searchtoold.plist"))
    );
    assert!(f.state().loaded.is_empty());
    assert_eq!(f.state().disabled, labels(&[A, B, C]));
    assert!(!s.no_reboot(&profile(&[A, B, C]), NOOP).unwrap());
    assert_eq!(f.count("unload"), 1);
    assert_eq!(f.count("disable"), 2);
    assert_eq!(f.count("shutdown"), 0);
}

#[test]
fn missing_root_retries_disabled_jobs_and_accepts_bootout_gone() {
    let f = Fake::new();
    f.state().no_root = true;
    f.state().disabled = labels(&[A, C]);
    f.state().loaded = labels(&[A]);
    let mut s = f.session("Booted");
    s.device.os_version = "18.3".into();
    assert!(s.no_reboot(&profile(&[A, B]), NOOP).unwrap());
    assert_eq!(f.count("unload"), 0);
    assert_eq!(f.count("bootout"), 2);
    assert_eq!(f.count("shutdown") + f.count("enable"), 0);
    assert_eq!(f.state().disabled, labels(&[A, B, C]));
    assert!(f.state().loaded.is_empty());
}

#[test]
fn full_profile_batches_and_leaves_platform_jobs_running() {
    let f = Fake::new();
    let mut s = f.session("Shutdown");
    s.device.platform = Platform::VisionOs;
    let p = Profile::default();
    f.state().missing = labels(&[A]);
    s.no_reboot(&p, NOOP).unwrap();
    let desired = p.desired_for(Platform::VisionOs);
    assert_eq!(f.count("unload"), (desired.len() - 1).div_ceil(64));
    assert_eq!(f.count("disable"), 1);
    assert_eq!(f.count("bootout"), 1);
    assert_eq!(f.state().disabled, desired);
    assert!(!f.state().disabled.contains("com.apple.mobileassetd"));
}

#[test]
fn slow_chunk_stops_batching_and_workers_are_bounded() {
    let f = Fake::new();
    f.state().slow_batch = true;
    let p = Profile::default();
    f.session("Booted").no_reboot(&p, NOOP).unwrap();
    assert_eq!(f.count("unload"), 1);
    assert_eq!(f.count("disable"), p.desired().len());
    assert_eq!(f.state().disabled, p.desired());
    assert!((2..=8).contains(&f.peak.load(Ordering::SeqCst)));
}
#[test]
fn retries_only_failed_transitions() {
    let f = Fake::new();
    f.state().failures.push(timeout());
    f.session("Booted")
        .apply(&managed(&labels(&[A, B])).unwrap(), &[], false, NOOP)
        .unwrap();
    assert_eq!(f.count("disable"), 3);
    assert_eq!(f.state().disabled, labels(&[A, B]));
}
#[test]
fn reads_retry_teardown_and_timeout_only() {
    for e in [
        failure(124, ""),
        failure(1, "Domain is tearing down"),
        failure(1, "code=124)"),
        failure(1, "code=1240"),
        timeout(),
    ] {
        let f = Fake::new();
        f.state().failures.push(e);
        f.session("Booted").read_disabled().unwrap();
        assert_eq!(f.count("print-disabled"), 2)
    }
    let f = Fake::new();
    f.state()
        .failures
        .push(failure(2, "invalid device code=123"));
    assert_eq!(
        f.session("Booted").read_disabled().unwrap_err().to_string(),
        "launchctl print-disabled: exit status 2: invalid device code=123"
    );
    assert_eq!(f.count("print-disabled"), 1);
}
#[test]
fn overall_timeout_bounds_retries() {
    let f = Fake::new();
    f.state().failures.push(timeout());
    let mut s = f.session("Booted");
    s.timeouts.boot = Duration::from_millis(5);
    assert!(s.no_reboot(&profile(&[A]), NOOP).is_err());
    assert_eq!(f.count("print-disabled"), 1);
}

#[test]
fn live_enable_uses_batch_bootstrap_and_per_label_fallback() {
    let f = Fake::new();
    f.state().disabled = labels(&[A, B, C]);
    f.state().missing = labels(&[C]);
    f.state().stuck = labels(&[A]);
    let out = f
        .session("Booted")
        .services(&services(&[A, B, C, A], true, &f.save()).unwrap(), NOOP)
        .unwrap();
    assert_eq!(out.labels, [C, A, B]);
    assert_eq!(out.not_started, [A]);
    assert_eq!(out.saved, f.save());
    assert_eq!(f.count("load"), 1);
    assert_eq!(f.count("bootstrap"), 1);
    assert_eq!(f.count("enable"), 1);
    assert_eq!(f.count("shutdown"), 0);
    assert!(f.state().disabled.is_empty());
    assert!(
        leansim_core::load_slim_profile(Path::new(&f.save()))
            .unwrap()
            .keep
            .contains(A)
    );
}
#[test]
fn disable_keeps_neighbours_unless_named_or_already_broken() {
    for (broken, named) in [(false, false), (false, true), (true, false)] {
        let f = Fake::new();
        if broken {
            f.state().disabled.insert("com.apple.appleaccountd".into());
        }
        let mut ids = vec!["store"];
        if named {
            ids.push(SHARED)
        }
        let out = f
            .session("Booted")
            .services(&services(&ids, false, "").unwrap(), NOOP)
            .unwrap();
        assert_eq!(
            out.still_enabled.contains(&SHARED.into()),
            !named && !broken
        );
        assert_eq!(f.state().disabled.contains(SHARED), named || broken);
        assert_eq!(f.count("unload"), 1);
    }
}
#[test]
fn disable_keeps_platform_jobs_even_if_named() {
    let f = Fake::new();
    let mut s = f.session("Booted");
    s.device.platform = Platform::WatchOs;
    let req = services(&["com.apple.homed"], false, "").unwrap();
    let out = s.services(&req, NOOP).unwrap();
    assert_eq!(out.still_enabled, ["com.apple.homed"]);
    assert!(out.labels.is_empty());
    assert_eq!(f.count("unload"), 0);
}
#[test]
fn bad_ids_and_required_service_rejected() {
    for enable in [true, false] {
        for ids in [vec![], vec!["bogus"], vec!["com.apple.mobiletimerd"]] {
            assert!(services(&ids, enable, "").is_err());
        }
    }
    assert!(
        services(&["com.apple.assistantd"], false, "")
            .unwrap_err()
            .to_string()
            .contains("is never disabled")
    );
    assert!(services(&["com.apple.assistantd"], true, "").is_ok());
}
#[test]
fn save_only_after_live_change_succeeds() {
    for enable in [true, false] {
        let f = Fake::new();
        f.state().ignore_changes = true;
        if enable {
            f.state().disabled.insert(A.into());
        }
        let req = services(&[A], enable, &f.save()).unwrap();
        let err = f
            .session("Booted")
            .services(&req, NOOP)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not changed)"));
        assert!(!Path::new(&f.save()).exists());
    }
}
#[test]
fn shutdown_save_creates_updates_and_removes_without_spawns() {
    let f = Fake::new();
    let path = f.save();
    for state in ["Shutdown", "Booting", "Shutting Down"] {
        let mut s = f.session(state);
        for enable in [true, false] {
            let err = s
                .services(&services(&[A], enable, "").unwrap(), NOOP)
                .unwrap_err();
            assert!(err.to_string().contains("not booted"));
        }
    }
    let mut s = f.session("Shutdown");
    let save = |enable| services(&["search", A, C, "search"], enable, &path).unwrap();
    let out = s.services(&save(true), NOOP).unwrap();
    assert!(!out.live && out.labels.is_empty());
    assert_eq!(
        serde_json::to_string(&out).unwrap(),
        format!(r#"{{"action":"enable","udid":"{ID}","live":false,"labels":[],"saved":"{path}"}}"#)
    );
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "{\n  \"except\": [\n    \"search\"\n  ],\n  \"keep\": [\n    \"com.apple.assistant_cdmd\"\n  ]\n}\n"
    );
    assert!(
        services(&[A], false, &path)
            .unwrap_err()
            .to_string()
            .contains("through category \"search\"")
    );
    s.services(&save(false), NOOP).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
    assert!(f.state().calls.is_empty());
    assert_eq!(
        fs::read_dir(&f.root.0)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name() != ID)
            .count(),
        1
    );
}
#[test]
fn save_preserves_mode_order_symlinks_and_unchanged_bytes() {
    let f = Fake::new();
    let path = f.save();
    let target = f.root.0.join("target");
    let original = "{\"name\":\"<&>\u{2028}\u{2029}\", \"except\":[\"search\"]}";
    seed(&target, original);
    link(Path::new(&path), &target);
    let mut s = f.session("Shutdown");
    s.services(&services(&["search", A], true, &path).unwrap(), NOOP)
        .unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
    s.services(&services(&["icloud"], true, &path).unwrap(), NOOP)
        .unwrap();
    assert!(Path::new(&path).is_symlink());
    assert_eq!(target.metadata().unwrap().mode() & 0o777, 0o600);
    let data = fs::read_to_string(&target).unwrap();
    assert!(data.contains(r#"\u003c\u0026\u003e\u2028\u2029"#));
    assert!(data.find("search") < data.find("icloud"));
}
#[test]
fn invalid_profiles_rejected_before_live_changes() {
    let f = Fake::new();
    for bad in ["", r#"{"exceptt":[]}"#, r#"{"except":["nope"]}"#, "{"] {
        seed(Path::new(&f.save()), bad);
        let err = services(&[A], true, &f.save()).unwrap_err().to_string();
        if bad.is_empty() {
            assert!(err.contains("is empty"))
        }
        assert_eq!(fs::read_to_string(f.save()).unwrap(), bad);
    }
}

#[test]
fn stop_reuses_only_verified_snapshots() {
    for named in [false, true] {
        let f = Fake::new();
        let mut s = f.session("Booted");
        let mut stop = || {
            if named {
                s.services(&services(&[A, B], false, "").unwrap(), NOOP)
                    .unwrap();
            } else {
                s.no_reboot(&profile(&[A, B]), NOOP).unwrap();
            }
        };
        stop();
        // One more to note what an older leansim may have switched off.
        let reads = if named { 3 } else { 2 };
        assert_eq!((f.count("print-disabled"), f.count("list")), (reads, 2));
        assert_eq!(f.count("unload"), 1);
        assert_eq!(f.count("disable"), 0);
        f.state().calls.clear();
        stop();
        assert_eq!((f.count("print-disabled"), f.count("list")), (1, 1));
        assert_eq!(
            f.count("unload") + f.count("disable") + f.count("bootout"),
            0
        );
        f.state().calls.clear();
        f.state().loaded.insert(A.into());
        f.state().stuck.insert(A.into());
        stop();
        assert_eq!((f.count("print-disabled"), f.count("list")), (3, 2));
        let calls = &f.state().calls;
        assert!(calls.ends_with(&[
            format!("disable system/{A}"),
            format!("bootout system/{A}"),
            "print-disabled system".into()
        ]));
    }
}

#[test]
fn keep_accepts_unknown_inline_but_not_from_disk() {
    let unknown = "com.example.outside";
    let inline = leansim_core::build_profile(None, "", unknown).unwrap();
    assert!(inline.keep.contains(unknown));
    assert_eq!(inline.desired(), Profile::default().desired());
    let f = Fake::new();
    let path = f.root.0.join("profile.json");
    seed(&path, r#"{"Keep":["com.example.outside"]}"#);
    assert!(matches!(
        leansim_core::build_profile(Some(&path), "", ""),
        Err(leansim_core::ProfileError::UnmanagedInFile { .. })
    ));
    assert!(services(&[A], true, path.to_str().unwrap()).is_err());
}
