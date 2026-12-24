use super::*;
use crate::fs_writes::fixtures::Excluded;
use std::sync::Arc;

#[test]
fn scoped_launchd_and_disk_commands_never_leave_the_pool() {
    let f = Arc::new(Fake::new());
    let (_outside, sets) = Excluded::pool(&f.root.0);
    let timeouts = f.session("Shutdown").timeouts;
    let fake = f.clone();
    let tool = Simctl::fake(&f.root.0, move |token, args| {
        assert_eq!(Path::new(token), fake.root.0);
        fake.run(token, args, Duration::from_secs(1))
    });
    let session = || Session::find_for_mutation(&tool, &sets, ID, timeouts).unwrap();
    let profile = profile(&[A]);
    session().boot(NOOP).unwrap();
    assert!(session().shutdown_if_booted().unwrap());
    session().configure(Some(&profile), false, NOOP).unwrap();
    assert_eq!(f.state().disabled, labels(&[A]));
    session().configure(None, false, NOOP).unwrap();
    assert!(f.state().disabled.is_empty());
    for enable in [false, true] {
        session()
            .services(&services(&[A], enable, "").unwrap(), NOOP)
            .unwrap();
        assert_eq!(f.state().disabled.contains(A), !enable);
    }
    session().no_reboot(&profile, NOOP).unwrap();
    assert!(f.state().disabled.contains(A));
    assert!(f.state().runtime_lists > 0);
    seed_shutdown_plist(&f);
    let item = session().device.data_path.join("Caches/item");
    seed(&item, "remove");
    let mut clean = session();
    // Supply the fake's idle process evidence for the per-target check.
    clean.runner = f.as_ref();
    f.state().list_confirmations = true;
    crate::disk::clean(
        &clean,
        crate::disk::Selection::confirmed(ID, "caches", true).unwrap(),
        true,
    )
    .unwrap();
    assert!(!item.exists());
    assert!(f.state().queried.iter().all(|t| Path::new(t) == f.root.0));
    assert_eq!(f.state().device_state, "Booted");
}
