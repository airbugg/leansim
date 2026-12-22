use super::*;
#[test]
fn status_and_live_refusals_with_legacy_installation() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let mut s = f.session("Booted");
    let st = s.status(false).unwrap();
    assert_eq!(
        serde_json::to_string(&st).unwrap(),
        format!(
            r#"{{"managedDisabled":0,"managedTotal":{},"booted":true,"persistent":true,"auto":true,"verdict":"stock"}}"#,
            catalog().slimmable().len()
        )
    );
    assert!(s.verify(&profile(&[])).unwrap().ok);
    f.state().calls.clear();
    let err = "services on this simulator start on demand (`simslim auto`); run `leansim on` or `leansim off` first";
    assert_eq!(
        s.no_reboot(&Profile::default(), NOOP)
            .unwrap_err()
            .to_string(),
        err
    );
    for boot in ["Shutdown", "Booted"] {
        for enable in [true, false] {
            let req = services(&[A], enable, &f.save()).unwrap();
            assert_eq!(
                f.session(boot)
                    .services(&req, NOOP)
                    .unwrap_err()
                    .to_string(),
                err
            );
        }
    }
    assert!(!Path::new(&f.save()).exists());
    assert!(state.join("auto.json").exists());
    assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
    assert!(f.state().calls.is_empty());
}

#[test]
fn status_reports_only_decodable_manifests_even_without_jobs() {
    let f = Fake::new();
    let s = f.session("Booted");
    let path = s.device.data_path.join("Library/simslim/auto.json");
    f.state().disabled = labels(&[A]);
    for (data, expected) in [
        ("{}", true),
        ("null", true),
        (
            r#"{"JOBS":[null],"disabled":null,"idleSeconds":null}"#,
            true,
        ),
        (r#"{"disabled":["bad/label"],"unknown":true}"#, true),
        (MANIFEST, true),
        ("{", false),
        ("[]", false),
        (r#"{"jobs":false,"jobs":[]}"#, false),
        (r#"{"IdleSeconds":"30"}"#, false),
        (r#"{"DISABLED":[4]}"#, false),
        (r#"{"jobs":[{}]}"#, false),
    ] {
        seed(&path, data);
        for dropped in [false, true] {
            let st = s.status(dropped).unwrap();
            assert_eq!(st.auto, expected, "{data}");
            assert_eq!(st.managed_disabled, 1);
            assert_eq!(!st.dropped.is_empty(), dropped);
            assert_eq!(
                serde_json::to_value(&st).unwrap().get("auto"),
                expected.then_some(&serde_json::Value::Bool(true))
            );
        }
    }
    seed(&path, MANIFEST);
    mode(&path, 0o622);
    assert!(!s.status(false).unwrap().auto);
    seed(&path, &format!("{MANIFEST}{}", " ".repeat(1 << 20)));
    assert!(!s.status(false).unwrap().auto);
}

#[test]
fn on_off_undo_auto_before_plain_reconfiguration() {
    for on in [false, true] {
        let f = Fake::new();
        let (state, jobs) = legacy_fixture(&f);
        let mut s = f.session("Booted");
        seed_shutdown_plist(&f);
        f.state().inspect = Some(|f, cmd| {
            let lib = f.root.0.join(ID).join("data/Library");
            let jobs = lib.join("job-fixtures");
            let state = lib.join("simslim");
            match cmd {
                ["list", "devices", "-j"] => {
                    assert_eq!(fs::read_dir(jobs).unwrap().count(), UNRELATED.len() + 3);
                    assert_eq!(
                        fs::read_to_string(state.join("auto.json")).unwrap(),
                        MANIFEST
                    );
                    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
                }
                ["boot", ID] => {
                    assert_only_unrelated(&jobs);
                    let store = plist::Value::from_file(f.store()).unwrap();
                    assert_eq!(
                        store.as_dictionary().unwrap()["ours"].as_boolean(),
                        Some(false)
                    );
                    assert!(!state.exists());
                }
                _ => {}
            }
        });
        let p = profile(&[A]);
        let lines = std::cell::RefCell::new(Vec::new());
        let changed = s
            .configure(on.then_some(&p), true, &|line| {
                lines.borrow_mut().push(line.to_string())
            })
            .unwrap();
        assert!(changed);
        assert_eq!(
            &lines.borrow()[..2],
            [
                "Shutting the simulator down to reconfigure it...",
                "Removing on-demand services..."
            ]
        );
        let calls = f.state().calls.clone();
        assert_eq!(
            &calls[..5],
            [
                "list devices -j",
                &format!("shutdown {ID}"),
                "list devices -j",
                &format!("boot {ID}"),
                &format!("bootstatus {ID} -b"),
            ]
        );
        assert_eq!(calls.len(), 7);
        assert!(calls[5..].contains(&"print-disabled system".to_string()));
        assert!(calls[5..].contains(&"list".to_string()));
        assert!(!state.exists());
        assert_only_unrelated(&jobs);
        let dict = plist::Value::from_file(f.store())
            .unwrap()
            .into_dictionary()
            .unwrap();
        assert_eq!(dict.len(), 4 + usize::from(on));
        for (name, value) in [
            ("ours", false),
            ("stock.enabled", false),
            ("theirs", true),
            ("slimmed", true),
        ] {
            assert_eq!(dict[name].as_boolean(), Some(value));
        }
        assert_eq!(f.state().disabled.contains(A), on);
        assert!(!s.auto_enabled());
    }
}

#[test]
fn shutdown_confirmation_cannot_come_from_a_stale_plist() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    seed_shutdown_plist(&f);
    let mut s = f.session("Booted");
    f.state().inspect = Some(|f, cmd| {
        if cmd == ["list", "devices", "-j"] && f.count("shutdown") == 1 {
            if f.count("list") == 1 {
                f.state().device_state = "Shutting Down".into();
            } else {
                f.state().wrong_path = true;
            }
        }
    });
    let result = s.configure(None, false, NOOP);
    assert!(matches!(result, Err(Error::NoSuchDevice(_))));
    assert_eq!(f.count("shutdown"), 1);
    assert_eq!(f.count("list"), 3);
    assert_eq!(f.count("boot"), 0);
    assert_eq!(fs::read_dir(jobs).unwrap().count(), UNRELATED.len() + 3);
    assert_eq!(
        fs::read_to_string(state.join("auto.json")).unwrap(),
        MANIFEST
    );
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn unreadable_manifest_during_shutdown_cannot_lose_restore_targets() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    f.state().inspect = Some(|f, cmd| {
        if cmd == ["shutdown", ID] {
            seed(
                &f.root.0.join(ID).join("data/Library/simslim/auto.json"),
                "{",
            );
        }
    });
    let err = f
        .session("Booted")
        .configure(None, false, NOOP)
        .unwrap_err();
    assert!(err.to_string().contains("invalid auto.json"));
    assert_eq!(f.count("boot"), 0);
    assert_eq!(fs::read_dir(jobs).unwrap().count(), UNRELATED.len() + 3);
    assert!(state.join("libauto.dylib").exists());
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn unremovable_job_stops_before_store_or_state_changes() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    // A non-empty directory at a job name cannot be unlinked as a file.
    seed(&jobs.join("dev.simslim.auto.blocked.plist/child"), "keep");
    let err = f
        .session("Shutdown")
        .configure(Some(&profile(&[A])), false, NOOP)
        .unwrap_err();
    assert!(err.to_string().contains("dev.simslim.auto.blocked.plist"));
    assert_eq!(f.state().calls, ["list devices -j"]);
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
    assert_eq!(
        fs::read_to_string(state.join("auto.json")).unwrap(),
        MANIFEST
    );
    assert!(state.join("libauto.dylib").exists());
    f.root
        .move_aside(&jobs.join("dev.simslim.auto.blocked.plist"));
    assert!(
        f.session("Shutdown")
            .configure(Some(&profile(&[A])), false, NOOP)
            .unwrap()
    );
    assert_only_unrelated(&jobs);
    assert!(!state.exists());
    assert_eq!(f.state().disabled, labels(&["theirs", "slimmed", A]));
}

#[test]
fn failed_legacy_store_update_preserves_manifest_for_retry() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let mut s = f.session("Shutdown");
    let lock = crate::fs_writes::StoreDir::open(f.store().parent().unwrap(), true).unwrap();
    let err = s.configure(None, false, NOOP).unwrap_err();
    assert!(err.to_string().contains("run the command again"));
    assert_eq!(f.state().calls, ["list devices -j"]);
    assert_only_unrelated(&jobs);
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
    assert_eq!(
        fs::read_to_string(state.join("auto.json")).unwrap(),
        MANIFEST
    );
    assert!(state.join("libauto.dylib").exists());
    drop(lock);
    seed(&f.store(), "unreadable");
    assert!(
        s.configure(None, false, NOOP)
            .unwrap_err()
            .to_string()
            .contains("run the command again")
    );
    assert_eq!(f.count("boot"), 0);
    assert!(state.join("auto.json").exists());
    seed(&f.store(), OVERRIDES);
    assert!(s.configure(None, false, NOOP).unwrap());
    assert!(!state.exists());
    assert!(!f.state().disabled.contains("ours"));
    assert!(f.state().disabled.contains("theirs"));
    assert!(!f.session("Booted").configure(None, false, NOOP).unwrap());
}

#[test]
fn interrupted_library_cleanup_leaves_restored_store_and_manifest() {
    let f = Fake::new();
    let state = f.root.0.join(ID).join("data/Library/simslim");
    seed(&state.join("auto.json"), MANIFEST);
    seed(&state.join("libauto.dylib/child"), "keep");
    seed(&f.store(), OVERRIDES);
    assert!(f.session("Shutdown").configure(None, false, NOOP).is_err());
    assert_eq!(f.state().calls, ["list devices -j"]);
    let store = plist::Value::from_file(f.store()).unwrap();
    assert_eq!(
        store.as_dictionary().unwrap()["ours"].as_boolean(),
        Some(false)
    );
    assert_eq!(
        fs::read_to_string(state.join("auto.json")).unwrap(),
        MANIFEST
    );
    f.root.move_aside(&state.join("libauto.dylib"));
    assert!(f.session("Shutdown").configure(None, false, NOOP).unwrap());
    assert!(!state.exists());
    assert_eq!(plist::Value::from_file(f.store()).unwrap(), store);
    assert_eq!(f.count("boot"), 1);
}

#[test]
fn legacy_manifest_restores_only_disabled_originals_after_partial_removal() {
    let f = Fake::new();
    let state = f.root.0.join(ID).join("data/Library/simslim");
    seed(
        &state.join("auto.json"),
        r#"{
  "idleSeconds": 30,
  "jobs": [
    "dev.simslim.auto.com.example.First",
    "dev.simslim.auto.com.example.AlreadySlim",
    "dev.simslim.auto.com.example.Last"
  ],
  "disabled": [
    "com.example.First",
    "com.example.Last"
  ]
}"#,
    );
    seed(
        &f.store(),
        r#"<plist version="1.0"><dict>
      <key>com.example.First</key><false/>
      <key>com.example.AlreadySlim</key><true/>
      <key>com.example.Last</key><true/>
    </dict></plist>"#,
    );
    assert!(f.session("Shutdown").configure(None, false, NOOP).unwrap());
    let store = plist::Value::from_file(f.store())
        .unwrap()
        .into_dictionary()
        .unwrap();
    assert_eq!(store.len(), 3);
    assert_eq!(store["com.example.First"].as_boolean(), Some(false));
    assert_eq!(store["com.example.Last"].as_boolean(), Some(false));
    assert_eq!(store["com.example.AlreadySlim"].as_boolean(), Some(true));
    assert!(!state.exists());
}

#[test]
fn legacy_missing_files_still_restore_and_leave_unrelated_data() {
    let f = Fake::new();
    let state = f.root.0.join(ID).join("data/Library/simslim");
    seed(&state.join("auto.json"), MANIFEST);
    seed(&state.join("started/notes"), "keep");
    seed(&state.join("unrelated"), "keep");
    seed(&f.store(), OVERRIDES);
    let mut s = f.session("Shutdown");
    assert!(s.configure(None, true, NOOP).unwrap());
    assert_eq!(f.count("shutdown"), 1);
    assert_eq!(
        fs::read_to_string(state.join("started/notes")).unwrap(),
        "keep"
    );
    assert_eq!(fs::read_to_string(state.join("unrelated")).unwrap(), "keep");
    assert!(!state.join("auto.json").exists());
    assert!(!f.state().disabled.contains("ours"));
}

#[test]
fn bad_manifest_keeps_every_file_before_shutdown() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let mut s = f.session("Booted");
    for bad in [
        "{",
        "null",
        r#"{"disabled":["ours"],"jobs":12}"#,
        r#"{"disabled":["ours",42]}"#,
        r#"{"disabled":["bad/label"],"DISABLED":[]}"#,
        r#"{"jobs":[null]}"#,
        r#"{"disabled":["ours"]}{}"#,
    ] {
        seed(&state.join("auto.json"), bad);
        assert!(
            s.configure(None, false, NOOP)
                .unwrap_err()
                .to_string()
                .contains("auto.json")
        );
        assert_eq!(fs::read_to_string(state.join("auto.json")).unwrap(), bad);
        assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
        assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
        assert!(state.join("libauto.dylib").exists());
    }
    assert!(f.state().calls.is_empty());
}

#[test]
fn orphan_jobs_block_disabled_unmanaged_originals() {
    let f = Fake::new();
    let jobs = f.root.0.join(ID).join("data/Library/job-fixtures");
    for name in ["ours", "theirs"] {
        seed(&jobs.join(format!("dev.simslim.auto.{name}.plist")), "");
    }
    seed(&f.store(), OVERRIDES);
    let mut s = f.session("Booted");
    let err = s.configure(None, false, NOOP).unwrap_err().to_string();
    for part in ["ours", "theirs", "by hand", "erase"] {
        assert!(err.contains(part), "{err}");
    }
    assert!(f.state().calls.is_empty());
    assert_eq!(fs::read_dir(jobs).unwrap().count(), 2);
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn safe_orphans_warn_without_writing_inferred_labels() {
    let f = Fake::new();
    let job = f
        .root
        .0
        .join(ID)
        .join("data/Library/job-fixtures/dev.simslim.auto.enabled.plist");
    seed(&job, "");
    seed(&f.store(), OVERRIDES);
    let mut s = f.session("Booted");
    assert!(!s.status(true).unwrap().auto);
    assert!(s.no_reboot(&profile(&[]), NOOP).is_err());
    let warned = std::cell::Cell::new(false);
    s.configure(None, false, &|line| {
        if line.contains("Warning") && line.contains("overrides were left alone") {
            warned.set(true)
        }
    })
    .unwrap();
    assert!(warned.get());
    assert!(!job.exists());
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn legacy_cleanup_does_not_follow_directory_links() {
    for part in [
        "data",
        "data/Library",
        "data/Library/simslim",
        "data/Library/job-fixtures",
        "data/Library/simslim/started",
    ] {
        let f = Fake::new();
        let outside = f.root.0.join("outside");
        for name in [
            "123",
            "auto.json",
            "libauto.dylib",
            "dev.simslim.auto.ours.plist",
            "Library/simslim/auto.json",
            "simslim/auto.json",
        ] {
            seed(&outside.join(name), MANIFEST);
        }
        let device = f.root.0.join(ID);
        if part.ends_with("job-fixtures") || part.ends_with("started") {
            seed(&device.join("data/Library/simslim/auto.json"), MANIFEST)
        }
        link(&device.join(part), &outside);
        let mut s = f.session("Shutdown");
        assert!(s.configure(None, false, NOOP).is_err(), "{part}");
        assert_eq!(f.count("boot"), 0);
        for name in [
            "123",
            "auto.json",
            "libauto.dylib",
            "dev.simslim.auto.ours.plist",
            "Library/simslim/auto.json",
            "simslim/auto.json",
        ] {
            assert_eq!(fs::read_to_string(outside.join(name)).unwrap(), MANIFEST);
        }
    }
}

#[test]
fn legacy_cleanup_never_uses_manifest_entries_as_paths() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let victim = f.root.0.join("victim");
    seed(&victim, "safe");
    link(&jobs.join("dev.simslim.auto.link.plist"), &victim);
    seed(
        &state.join("auto.json"),
        &format!(r#"{{"jobs":["{}"],"disabled":["ours"]}}"#, victim.display()),
    );
    f.session("Shutdown").configure(None, false, NOOP).unwrap();
    assert_eq!(fs::read_to_string(victim).unwrap(), "safe");
    assert!(!jobs.join("dev.simslim.auto.link.plist").is_symlink());
}

#[test]
fn cleanup_rechecks_exact_device_before_shutdown() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let mut s = f.session("Booted");
    f.state().wrong_path = true;
    assert!(s.configure(None, false, NOOP).is_err());
    assert_eq!(f.count("shutdown") + f.count("boot"), 0);
    assert!(state.join("auto.json").exists());
    assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
    assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
}

#[test]
fn legacy_manifest_link_is_never_read() {
    let f = Fake::new();
    let outside = f.root.0.join("outside");
    seed(&outside, MANIFEST);
    let path = f.root.0.join(ID).join("data/Library/simslim/auto.json");
    link(&path, &outside);
    let mut s = f.session("Booted");
    assert!(!s.status(false).unwrap().auto);
    assert!(s.configure(None, false, NOOP).is_err());
    assert!(path.is_symlink());
    assert!(!f.store().exists());
}

#[test]
fn legacy_restores_forbidden_labels_and_checks_launchd() {
    let f = Fake::new();
    let (state, _) = legacy_fixture(&f);
    seed(
        &state.join("auto.json"),
        r#"{"disabled":["ours","com.apple.sleepd"]}"#,
    );
    seed(
        &f.store(),
        r#"<plist version="1.0"><dict><key>com.apple.sleepd</key><true/><key>ours</key><true/></dict></plist>"#,
    );
    assert!(f.session("Shutdown").configure(None, false, NOOP).unwrap());
    let dict = plist::Value::from_file(f.store()).unwrap();
    assert_eq!(
        dict.as_dictionary().unwrap()["com.apple.sleepd"].as_boolean(),
        Some(false)
    );
    assert!(f.state().disabled.is_empty());
    seed(
        &state.join("auto.json"),
        r#"{"disabled":["com.apple.sleepd"]}"#,
    );
    f.state().ignore_store = true;
    f.state().disabled = labels(&["com.apple.sleepd"]);
    let err = f
        .session("Shutdown")
        .configure(None, false, NOOP)
        .unwrap_err();
    assert!(err.to_string().contains("com.apple.sleepd"));
}

#[test]
fn legacy_readback_rejects_loaded_replacements_and_disabled_originals() {
    for loaded in [true, false] {
        let f = Fake::new();
        legacy_fixture(&f);
        let expected = if loaded {
            f.state().loaded = labels(&["dev.simslim.auto.unlisted"]);
            "dev.simslim.auto.unlisted is still loaded"
        } else {
            f.state().ignore_store = true;
            f.state().disabled = labels(&["ours"]);
            "ours is still disabled"
        };
        let err = f
            .session("Shutdown")
            .configure(None, false, NOOP)
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(f.count("bootstatus"), 1);
        assert_eq!(f.state().calls.len(), 5);
    }
}

#[test]
fn only_requested_profile_labels_may_remain_disabled_after_auto() {
    for requested in [true, false] {
        let f = Fake::new();
        let (state, _) = legacy_fixture(&f);
        seed(
            &state.join("auto.json"),
            &format!(r#"{{"disabled":["ours","{A}"]}}"#),
        );
        f.state().ignore_store = true;
        f.state().disabled = labels(&[A]);
        f.state().loaded = labels(&["dev.simslim.autox.unrelated"]);
        let p = profile(&[A]);
        let result = f
            .session("Shutdown")
            .configure(requested.then_some(&p), false, NOOP);
        if requested {
            assert!(result.unwrap());
        } else {
            assert!(result.unwrap_err().to_string().contains(A));
        }
        assert_eq!(
            f.count("enable") + f.count("bootstrap") + f.count("bootout"),
            0
        );
    }
}

#[test]
fn unmanaged_labels_cannot_reach_mutations() {
    let f = Fake::new();
    let s = f.session("Booted");
    for name in ["outside", "com.apple.sleepd", "dev.simslim.auto.foo"] {
        let names = labels(&[A, name]);
        assert!(
            managed(&names)
                .and_then(|m| s.apply(&m, &[], false, NOOP))
                .is_err()
        );
        assert!(
            managed(&names)
                .and_then(|m| s.configure_store(&m, NOOP))
                .is_err()
        );
        assert!(services(&[name], true, "").is_err());
    }
    assert!(f.state().calls.is_empty());
    assert!(!f.store().exists());
}

#[test]
fn manifest_restore_requires_plain_labels() {
    for label in [
        "",
        "-arg",
        "some name",
        "bad/label",
        "a\nb",
        "a\u{7f}",
        "a\0b",
    ] {
        let f = Fake::new();
        let (state, jobs) = legacy_fixture(&f);
        seed(
            &state.join("auto.json"),
            &serde_json::json!({"disabled":["ours",label]}).to_string(),
        );
        assert!(f.session("Booted").configure(None, false, NOOP).is_err());
        assert!(f.state().calls.is_empty());
        assert_eq!(fs::read_to_string(f.store()).unwrap(), OVERRIDES);
        assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
    }
}

#[test]
fn empty_job_labels_survive_cleanup() {
    let f = Fake::new();
    let (_, jobs) = legacy_fixture(&f);
    let files = ["dev.simslim.auto.plist", "dev.simslim.auto..plist"];
    for name in files {
        seed(&jobs.join(name), "keep")
    }
    f.session("Shutdown").configure(None, false, NOOP).unwrap();
    for name in files {
        assert_eq!(fs::read_to_string(jobs.join(name)).unwrap(), "keep")
    }
}

#[test]
fn unsafe_or_oversized_state_is_rejected() {
    for manifest in [false, true] {
        for permissions in [0o620, 0o602, 0o600] {
            let f = Fake::new();
            let (state, jobs) = legacy_fixture(&f);
            let marker = state.join("auto.json");
            let path = if manifest { marker.clone() } else { f.store() };
            if permissions == 0o600 {
                let data = fs::read_to_string(&path).unwrap();
                seed(&path, &format!("{data}{}", " ".repeat(1 << 20)));
            }
            mode(&path, permissions);
            let bytes = fs::read(&path).unwrap();
            let err = f
                .session("Booted")
                .configure(None, false, NOOP)
                .unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(marker.exists());
            assert_eq!(f.count("boot"), 0);
            if manifest {
                assert!(err.to_string().contains("auto.json"));
                assert_eq!(f.count("shutdown"), 0);
                assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
            } else {
                assert!(err.to_string().contains("run the command again"));
            }
        }
    }
}

#[test]
fn pinned_set_accepts_alias_but_rejects_device_links_and_wrong_sets() {
    let f = Fake::new();
    let (state, _) = legacy_fixture(&f);
    let alias = f.root.0.join("alias");
    link(&alias, &f.root.0);
    let mut s = f.session("Booted");
    s.device.data_path = alias.join(ID).join("data");
    assert!(s.auto_enabled());
    s.device.set = alias.display().to_string();
    assert!(s.auto_enabled());
    let wrong = Temp::new();
    s.device.set = wrong.0.display().to_string();
    assert!(!s.auto_enabled());
    assert!(s.require_plain().is_err());
    link(&wrong.0.join(ID), &f.root.0.join(ID));
    s.device.data_path = wrong.0.join(ID).join("data");
    assert!(!s.auto_enabled());
    assert!(s.require_plain().is_err());
    assert!(state.join("auto.json").exists());
}

#[test]
fn unsupported_persistent_request_leaves_legacy_installation_untouched() {
    let f = Fake::new();
    let (state, jobs) = legacy_fixture(&f);
    let store = fs::read(f.store()).ok();
    for boot in ["Shutdown", "Booted"] {
        let mut s = f.session(boot);
        s.device.os_version = "18.3".into();
        let err = s
            .configure(Some(&Profile::default()), true, NOOP)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cannot persist launchd disable overrides"),
            "{err}"
        );
        assert!(f.state().calls.is_empty());
        assert!(state.join("auto.json").exists());
        assert!(jobs.join("dev.simslim.auto.ours.plist").exists());
        assert_eq!(fs::read(f.store()).ok(), store);
    }
}
