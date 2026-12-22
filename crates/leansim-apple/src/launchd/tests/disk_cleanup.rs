use super::*;
fn disk_selection() -> crate::disk::Selection {
    crate::disk::Selection::confirmed(ID, "logs,caches", true).unwrap()
}

#[test]
fn disk_clean_waits_for_simctl_and_restores_only_on_request() {
    for preserve in [false, true] {
        let f = Fake::new();
        let session = f.session("Booted");
        let data = &session.device.data_path;
        crate::fs_writes::disk_fixture::state(data.parent().unwrap(), ID, 3);
        seed(&data.join("Caches/item"), "delete");
        f.state().inspect = Some(|f, cmd| {
            let item = f.root.0.join(ID).join("data/Caches/item");
            match cmd {
                ["shutdown", ID] => {
                    assert!(item.exists());
                    seed_shutdown_plist(f);
                }
                ["list", "devices", "-j"] => assert!(item.exists()),
                ["boot", ID] => assert!(!item.exists()),
                _ => (),
            }
        });
        let result = crate::disk::clean(&session, disk_selection(), preserve).unwrap();
        let mut calls = vec![format!("shutdown {ID}"), "list devices -j".into()];
        if preserve {
            calls.extend([format!("boot {ID}"), format!("bootstatus {ID} -b")]);
        }
        assert_eq!(f.state().calls, calls);
        assert!(!data.join("Caches/item").exists());
        assert!(data.join("Caches").is_dir());
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            format!(
                r#"{{"udid":"{ID}","categoryIds":["caches","logs"],"beforeBytes":{},"afterBytes":{},"reclaimedBytes":{},"wasBooted":true,"bootStateRestored":{preserve}}}"#,
                result.before_bytes,
                result.after_bytes,
                result.before_bytes.saturating_sub(result.after_bytes)
            )
        );
    }
}

#[test]
fn disk_clean_unconfirmed_shutdown_leaves_everything_intact() {
    let f = Fake::new();
    let session = f.session("Booted");
    seed_shutdown_plist(&f);
    let file = session.device.data_path.join("Caches/keep");
    seed(&file, "keep");
    f.state().inspect = Some(|f, cmd| {
        if cmd == ["shutdown", ID] {
            f.state().wrong_path = true;
        }
    });
    let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
    assert_eq!(err.removed_entries, 0);
    assert_eq!(f.count("shutdown"), 1);
    assert_eq!(f.count("list"), 1);
    assert_eq!(f.count("boot"), 0);
    assert!(file.exists());
}

#[test]
fn disk_clean_requires_fresh_evidence_before_every_target() {
    for evidence in [Some(true), None] {
        let f = Fake::new();
        let session = f.session("Booted");
        seed_shutdown_plist(&f);
        let data = &session.device.data_path;
        seed(&data.join("Caches/first"), "first");
        seed(&data.join("Logs/second"), "second");
        f.state().roots = vec![evidence, Some(false)];
        let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
        assert!(err.to_string().contains("launchd_sim"));
        assert_eq!(err.removed_entries, 1);
        assert_eq!(err.cleared, [PathBuf::from("Caches")]);
        assert!(data.join("Logs/second").exists());
        assert_eq!(f.count("boot"), 0);
    }
}

#[test]
fn disk_clean_reports_boot_failure_after_deletion() {
    let f = Fake::new();
    let session = f.session("Booted");
    seed_shutdown_plist(&f);
    seed(&session.device.data_path.join("Logs/file"), "delete");
    f.state().fail_ready = true;
    let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("disk cleanup finished, but could not restore boot state: xcrun simctl")
    );
    assert_eq!(err.removed_entries, 1);
}

#[test]
fn disk_clean_interrupt_reports_partial_target_and_restores_boot() {
    const MODE: &str = "LEANSIM_TEST_CLEAN_INTERRUPT";
    if std::env::var_os(MODE).is_none() {
        let mut cmd = crate::simctl::isolated(
            "launchd::tests::disk_cleanup::disk_clean_interrupt_reports_partial_target_and_restores_boot",
        );
        cmd.env(MODE, "1");
        crate::simctl::run_isolated(cmd).unwrap();
        return;
    }
    crate::simctl::install_signal_handlers().unwrap();
    let f = Fake::new();
    let mut session = f.session("Booted");
    let deadline = Instant::now() + Duration::from_millis(500);
    session.deadline = deadline;
    seed_shutdown_plist(&f);
    let data = &session.device.data_path;
    seed(&data.join("Caches/one"), "one");
    let logs = data.join("Logs");
    for name in ["two", "three"] {
        seed(&logs.join(name), name);
    }
    crate::disk::dir::STAT_HOOK.set(Some(Box::new(move |path, _| {
        if path.parent() == Some(&logs) && fs::read_dir(&logs).unwrap().count() == 1 {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            // SAFETY: SIGINT is delivered only to this isolated test process.
            assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        }
    })));
    let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
    crate::disk::dir::STAT_HOOK.set(None);
    assert!(err.to_string().contains("context canceled"), "{err}");
    assert!(
        err.to_string()
            .ends_with("Already removed 2 entries.\nCleared Caches"),
        "{err}"
    );
    assert_eq!(fs::read_dir(data.join("Logs")).unwrap().count(), 1);
    assert_eq!(f.count("boot"), 1);
    assert_eq!(f.count("bootstatus"), 1);
    assert!(crate::simctl::check_cancelled().is_err());
}

#[test]
fn disk_clean_lost_mutation_pin_after_planning_blocks_delete_and_reboot() {
    let f = Fake::new();
    let session = f.session("Booted");
    seed_shutdown_plist(&f);
    let file = session.device.data_path.join("Logs/keep");
    seed(&file, "keep");
    f.state().inspect = Some(|f, cmd| {
        if cmd == ["list", "devices", "-j"] {
            f.state().fail_next_confirm = true;
        }
    });
    let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
    assert!(matches!(err.error, Error::Timeout { .. }));
    assert_eq!(err.removed_entries, 0);
    assert!(file.exists());
    assert_eq!(f.count("boot"), 0);
}

#[test]
fn disk_interrupt_during_shutdown_waits_before_restore() {
    const MODE: &str = "LEANSIM_TEST_INTERRUPTED_SHUTDOWN";
    if std::env::var_os(MODE).is_none() {
        let mut cmd = crate::simctl::isolated(
            "launchd::tests::disk_cleanup::disk_interrupt_during_shutdown_waits_before_restore",
        );
        cmd.env(MODE, "1");
        crate::simctl::run_isolated(cmd).unwrap();
        return;
    }
    crate::simctl::install_signal_handlers().unwrap();
    let f = Fake::new();
    let session = f.session("Booted");
    let item = session.device.data_path.join("Logs/untouched");
    seed(&item, "keep");
    f.state().interrupt_shutdown = true;
    f.state().roots = vec![Some(false), Some(false), Some(true)];
    f.state().inspect = Some(|f, cmd| {
        if cmd == ["list", "devices", "-j"] {
            assert_eq!(f.state().device_state, "Shutting Down");
            seed_shutdown_plist(f);
            f.state().device_state = "Shutdown".into();
        }
    });
    let err = crate::disk::clean(&session, disk_selection(), true).unwrap_err();
    assert!(err.to_string().contains("context canceled"), "{err}");
    assert!(item.exists());
    assert_eq!(f.count("bootstatus"), 1);
    assert!(crate::simctl::check_cancelled().is_err());
}
