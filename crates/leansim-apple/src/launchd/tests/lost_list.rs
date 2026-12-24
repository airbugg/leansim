use super::*;

/// What a macOS update can do to /private/var/tmp.
fn wipe(f: &Fake) {
    fs::remove_dir_all(f.store().parent().unwrap()).unwrap();
    f.state().disabled.clear();
}
fn slim(ls: &[&str]) -> Fake {
    let f = Fake::new();
    f.session("Shutdown")
        .configure(Some(&profile(ls)), false, NOOP)
        .unwrap();
    f
}
fn record(f: &Fake) -> PathBuf {
    f.root.0.join(ID).join("leansim.json")
}

#[test]
fn a_lost_list_is_noticed_and_restored_without_a_boot() {
    let f = slim(&[A, B]);
    let s = f.session("Shutdown");
    assert_eq!(s.lost_services().unwrap(), 0);
    assert_eq!(s.restore_lost().unwrap(), 0);

    wipe(&f);
    assert_eq!(s.lost_services().unwrap(), 2);
    let boots = f.count("boot");
    assert_eq!(s.restore_lost().unwrap(), 2);
    assert_eq!(s.lost_services().unwrap(), 0);
    assert_eq!(s.stored_disabled().unwrap(), labels(&[A, B]));
    assert_eq!(f.count("boot"), boots);
}

#[test]
fn a_booted_simulator_reports_what_it_lost_and_is_not_changed() {
    let f = slim(&[A, B]);
    wipe(&f);
    f.state().disabled = labels(&[B]);
    let s = f.session("Booted");
    let status = s.status(false).unwrap();
    assert_eq!(
        (status.verdict, status.lost_services),
        ("partially slim", 1)
    );
    assert!(s.restore_lost().is_err());
    assert!(!f.store().exists());
}

#[test]
fn boot_restores_a_lost_list_first() {
    let f = slim(&[A, B]);
    wipe(&f);
    f.session("Shutdown").boot(NOOP).unwrap();
    assert_eq!(f.state().disabled, labels(&[A, B]));
}

#[test]
fn stock_simulators_have_no_record_and_nothing_to_restore() {
    let f = slim(&[A]);
    assert!(record(&f).exists());
    f.session("Booted").configure(None, false, NOOP).unwrap();
    assert!(!record(&f).exists());
    wipe(&f);
    let s = f.session("Shutdown");
    assert_eq!(s.restore_lost().unwrap(), 0);
    s.clone().boot(NOOP).unwrap();
    assert!(!f.store().exists() && f.state().disabled.is_empty());
}

#[test]
fn services_enabled_later_stay_on_after_a_restore() {
    let f = slim(&[A, B]);
    let enable = Services::new(vec![A.into()], true, String::new()).unwrap();
    f.session("Booted").services(&enable, NOOP).unwrap();
    wipe(&f);
    let s = f.session("Shutdown");
    assert_eq!(s.restore_lost().unwrap(), 1);
    assert_eq!(s.stored_disabled().unwrap(), labels(&[B]));
    let disable = Services::new(vec![A.into()], false, String::new()).unwrap();
    f.session("Booted").services(&disable, NOOP).unwrap();
    wipe(&f);
    assert_eq!(s.lost_services().unwrap(), 2);
}

#[test]
fn a_record_counts_only_for_its_simulator_and_an_unreadable_one_is_an_error() {
    let f = Fake::new();
    let s = f.session("Shutdown");
    let cat = catalog();
    let required = cat.managed().difference(cat.slimmable()).next().unwrap();
    let write = |version: u32, udid: &str| {
        let value = serde_json::json!({
            "version": version, "udid": udid, "disabled": [A, "com.example.other", required],
        });
        fs::write(record(&f), value.to_string()).unwrap();
        s.recorded()
    };
    assert_eq!(write(1, &ID.to_lowercase()).unwrap(), Some(labels(&[A])));
    assert_eq!(
        write(1, "00000000-0000-0000-0000-0000000000A2").unwrap(),
        None
    );
    assert!(write(2, ID).is_err());
    fs::write(record(&f), "{").unwrap();
    assert!(s.recorded().is_err());
    mode(&record(&f), 0o666);
    assert!(s.recorded().is_err() && s.restore_lost().is_err());

    s.clone().boot(NOOP).unwrap();
    f.session("Booted").configure(None, false, NOOP).unwrap();
    assert!(!record(&f).exists());
}

#[test]
fn services_switched_on_on_purpose_are_not_lost() {
    let f = slim(&[A, B]);
    let mut list = plist::Value::from_file(f.store()).unwrap();
    let entries = list.as_dictionary_mut().unwrap();
    entries.insert(A.into(), false.into());
    list.to_file_xml(f.store()).unwrap();
    let s = f.session("Shutdown");
    assert_eq!(s.lost_services().unwrap(), 0);
    assert_eq!(s.restore_lost().unwrap(), 0);
    assert_eq!(s.recorded().unwrap(), Some(labels(&[B])));

    f.state().fail_ready = true;
    assert!(f.session("Shutdown").configure(None, false, NOOP).is_err());
    assert!(!record(&f).exists());
    f.state().fail_ready = false;
    f.session("Shutdown").boot(NOOP).unwrap();
    assert!(f.state().disabled.is_empty());
}

#[test]
fn a_change_to_a_simulator_without_a_record_notes_everything_that_is_off() {
    let f = slim(&[A]);
    fs::remove_file(record(&f)).unwrap();
    let disable = Services::new(vec![B.into()], false, String::new()).unwrap();
    f.session("Booted").services(&disable, NOOP).unwrap();
    assert_eq!(
        f.session("Booted").recorded().unwrap(),
        Some(labels(&[A, B]))
    );
}
