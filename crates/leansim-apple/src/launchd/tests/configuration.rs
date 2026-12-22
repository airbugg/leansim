use super::*;
#[test]
fn exact_id_gate() {
    for id in [
        "all",
        "booted",
        "../",
        "00000000-0000-0000-0000-0000000000ZZ",
        "",
    ] {
        assert!(check_id(id).is_err())
    }
    let f = Fake::new();
    let s = f.session("Booted");
    check_device(s.device()).unwrap();
    assert!(f.state().calls.is_empty());
}

#[test]
fn on_queries_only_the_selected_set_unless_another_entry_is_possible() {
    for duplicate in [false, true] {
        let f = Fake::new();
        let mut session = f.session("Shutdown");
        let other = Temp::new();
        other.write(
            "device_set.plist",
            r#"<plist version="1.0"><dict><key>Version</key><integer>0</integer></dict></plist>"#,
        );
        let token = other.0.display().to_string();
        session.sets.tokens = vec![token.clone(), session.device.set.clone()];
        if duplicate {
            other.write(&format!("{ID}/data/marker"), "");
        }
        f.state().list_confirmations = true;
        let result = session.configure(Some(&profile(&[A])), false, NOOP);
        if duplicate {
            assert_eq!(
                result.unwrap_err().to_string(),
                format!("ambiguous simulator {ID}")
            );
            assert_eq!(f.state().queried, [token]);
            assert_eq!(f.count("boot"), 0);
            assert!(!f.store().exists());
        } else {
            assert!(result.unwrap());
            let state = f.state();
            assert!(!state.queried.is_empty());
            assert!(state.queried.iter().all(|t| *t == session.device.set));
        }
    }
}

#[test]
fn first_on_creates_store_and_boots_once() {
    let f = Fake::new();
    let mut s = f.session("Shutdown");
    assert!(!f.store().parent().unwrap().exists());
    assert!(s.configure(Some(&profile(&[A, B])), false, NOOP).unwrap());
    assert_eq!(
        f.state().calls,
        [
            "list devices -j".into(),
            format!("boot {ID}"),
            format!("bootstatus {ID} -b"),
            "print-disabled system".into()
        ]
    );
    assert_eq!(f.state().disabled, labels(&[A, B]));
    let path = f.store();
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o644);
    assert_eq!(
        path.parent().unwrap().metadata().unwrap().uid(),
        f.root.0.metadata().unwrap().uid()
    );
    assert_eq!(
        path.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    assert!(f.session("Shutdown").configure(None, true, NOOP).unwrap());
    assert!(f.state().disabled.is_empty());
    assert_eq!(f.count("shutdown"), 1);
}
#[test]
fn offline_merge_preserves_unmanaged_and_explicit_enables() {
    let f = Fake::new();
    let path = f.store();
    seed(
        &path,
        r#"<plist version="1.0"><dict>
    <key>com.apple.assistantd</key><true/><key>foreign</key><true/>
    <key>enabled</key><false/><key>other</key><string>keep</string>
    </dict></plist>"#,
    );
    let before = path.metadata().unwrap().ino();
    let mut s = f.session("Booted");
    assert!(s.configure(Some(&profile(&[A])), false, NOOP).unwrap());
    assert_eq!(f.count("shutdown"), 1);
    assert_eq!(f.count("bootstatus"), 2);
    assert_eq!(f.count("disable"), 0);
    assert_ne!(path.metadata().unwrap().ino(), before);
    let dict = plist::Value::from_file(&path)
        .unwrap()
        .into_dictionary()
        .unwrap();
    for (key, on) in [
        (A, true),
        ("foreign", true),
        ("enabled", false),
        ("com.apple.assistantd", false),
    ] {
        assert_eq!(dict[key].as_boolean(), Some(on));
    }
    assert_eq!(dict["other"].as_string(), Some("keep"));
}
#[test]
fn already_slim_still_waits_for_readiness() {
    let f = Fake::new();
    f.state().disabled = labels(&[A]);
    let mut s = f.session("Booted");
    assert!(!s.configure(Some(&profile(&[A])), false, NOOP).unwrap());
    assert_eq!(
        f.state().calls,
        [
            format!("bootstatus {ID} -b"),
            "print-disabled system".into()
        ]
    );
    f.state().fail_ready = true;
    assert!(s.configure(Some(&profile(&[A])), false, NOOP).is_err());
    assert_eq!(f.count("print-disabled"), 1);
}
#[test]
fn preserve_restores_even_on_failure() {
    let f = Fake::new();
    f.state().fail_ready = true;
    assert!(f.session("Shutdown").configure(None, true, NOOP).is_err());
    assert_eq!(f.count("shutdown"), 1);
    assert!(!f.store().exists())
}
#[test]
fn ignored_store_uses_online_reboot_and_checks_result() {
    for lost in [false, true] {
        let f = Fake::new();
        f.state().ignore_store = true;
        f.state().ignore_changes = lost;
        let r = f
            .session("Shutdown")
            .configure(Some(&profile(&[A])), false, NOOP);
        if lost {
            assert!(r.unwrap_err().to_string().contains("1 of 1 changes lost"))
        } else {
            assert!(r.unwrap())
        }
        assert_eq!(f.count("disable"), 1);
        assert_eq!(f.count("boot"), 2);
        assert_eq!(f.count("print-disabled"), 3);
    }
}
#[test]
fn invalid_and_symlink_stores_fall_back_without_writes() {
    for mode in 0..4 {
        let f = Fake::new();
        let target = f.root.0.join("safe/disabled.plist");
        seed(&target, "untouched");
        let path = f.store();
        match mode {
            0 => link(&path, &target),
            1 => link(path.parent().unwrap(), target.parent().unwrap()),
            2 => seed(&path, "broken"),
            _ => seed(path.parent().unwrap(), "blocked"),
        }
        f.state().ignore_store = true;
        assert!(
            f.session("Shutdown")
                .configure(Some(&profile(&[A])), false, NOOP)
                .unwrap()
        );
        assert_eq!(f.count("disable"), 1);
        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
        if mode == 0 {
            assert!(path.is_symlink())
        }
        if mode == 2 {
            assert_eq!(fs::read_to_string(path).unwrap(), "broken")
        }
    }
}
#[test]
fn persistence_gate() {
    let f = Fake::new();
    let mut s = f.session("Shutdown");
    for (version, ok) in [
        ("17.5", false),
        ("18.3", false),
        ("18.4.1", false),
        ("18.5", true),
        ("18.5.1", true),
        ("26.5", true),
        ("18", false),
        ("", false),
        ("garbage", false),
    ] {
        s.device.os_version = version.into();
        assert_eq!(s.persistent(), ok);
    }
    for (platform, major) in [
        (Platform::WatchOs, 11),
        (Platform::VisionOs, 2),
        (Platform::TvOs, 18),
    ] {
        s.device.platform = platform;
        s.device.os_version = format!("{major}.4");
        assert!(!s.persistent());
        s.device.os_version = format!("{major}.5");
        assert!(s.persistent());
    }
    s.device.platform = Platform::Ios;
    s.device.os_version = "18.3".into();
    assert_eq!(
        s.configure(Some(&Profile::default()), false, NOOP)
            .unwrap_err()
            .to_string(),
        "iOS 18.3 runtime cannot persist launchd disable overrides across reboot; leansim requires iOS 18.5 or newer, or `leansim on --no-reboot` to slim the current boot session only"
    );
    assert!(f.state().calls.is_empty());
}

#[test]
fn interrupted_configuration_restores_only_the_original_device() {
    const MODE: &str = "LEANSIM_TEST_CONFIG_CANCEL";
    let Ok(mode) = std::env::var(MODE) else {
        for mode in ["on", "off", "replaced", "store"] {
            let mut cmd = crate::simctl::isolated(
                "launchd::tests::configuration::interrupted_configuration_restores_only_the_original_device",
            );
            cmd.env(MODE, mode);
            crate::simctl::run_isolated(cmd).unwrap();
        }
        return;
    };
    crate::simctl::install_signal_handlers().unwrap();
    let f = Fake::new();
    let mut session = f.session("Shutdown");
    if mode != "store" {
        f.state().inspect = Some(|f, cmd| {
            if cmd[0] == "bootstatus" {
                let mode = std::env::var("LEANSIM_TEST_CONFIG_CANCEL").unwrap();
                f.state().wrong_path = mode == "replaced";
                let signal = if mode == "off" {
                    libc::SIGTERM
                } else {
                    libc::SIGINT
                };
                // SAFETY: this test runs in an isolated process with handlers installed.
                assert_eq!(unsafe { libc::raise(signal) }, 0);
            }
        });
    }
    let result = session.configure((mode != "off").then_some(&profile(&[A])), true, &|line| {
        assert!(!line.contains("instead..."));
        if mode == "store" && line.starts_with("Reconfiguring") {
            // SAFETY: only the isolated test receives the signal.
            assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        }
    });
    assert!(result.is_err());
    assert!(crate::simctl::check_cancelled().is_err());
    assert_eq!(
        f.count("shutdown"),
        usize::from(matches!(mode.as_str(), "on" | "off"))
    );
    if mode == "store" {
        assert_eq!(f.count("boot"), 0);
    }
}

#[test]
fn canonical_and_aliased_paths_confirm_the_same_pinned_data() {
    let f = Fake::new();
    let session = f.session("Shutdown");
    let mut current = session.device.clone();
    f.root.symlink("alias", &f.root.0);
    current.data_path = f.root.0.join("alias").join(ID).join("data");
    assert!(session.checked(current.clone()).is_ok());
    f.root.move_aside(&session.device.data_path);
    seed(&session.device.data_path.join("marker"), "");
    assert!(session.checked(current).is_err());
}
