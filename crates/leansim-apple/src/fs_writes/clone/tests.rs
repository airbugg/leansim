use super::*;
use crate::fs_writes::fixtures::{Temp, hard_link, link, seed};
use std::fs;

const SOURCE: &str = "ABC11111-1111-1111-1111-111111111111";
const TARGET: &str = "22222222-2222-2222-2222-222222222222";
pub(crate) fn fixture() -> (Temp, Paths) {
    let t = Temp::new();
    for id in [SOURCE, TARGET] {
        seed(&t.0.join(id).join("data/Library/state"), "local")
    }
    let paths = Paths::pin(&t.0.join(SOURCE), &t.0.join(TARGET), &t.0.join("Logs")).unwrap();
    (t, paths)
}

#[test]
fn sanitize_rebases_only_direct_links_and_plists() {
    let (_t, p) = fixture();
    let base = p.target.join("data/Library");
    let source = p.source.join("data/Library/state");
    link(&base.join("absolute"), &source);
    link(
        &base.join("sub/relative"),
        &PathBuf::from(format!("../../../../{SOURCE}/data/Library/state")),
    );
    link(&base.join("local"), Path::new("state"));
    link(
        &base.join("runtime"),
        Path::new("/Library/Developer/CoreSimulator/Volumes/iOS"),
    );
    link(&base.join("Logs"), &p.source_logs);
    let plist = base.join("Preferences/springboard.PLIST");
    seed(
        &plist,
        &format!("bplist00\0file://{SOURCE}/Poster\0{SOURCE}"),
    );
    let before = plist.metadata().unwrap().mode();
    seed(&base.join("other"), SOURCE);
    p.sanitize().unwrap();
    assert_eq!(
        base.join("absolute").read_link().unwrap(),
        base.join("state")
    );
    assert_eq!(
        base.join("sub/relative").read_link().unwrap(),
        Path::new("../state")
    );
    assert_eq!(base.join("local").read_link().unwrap(), Path::new("state"));
    assert_eq!(
        base.join("runtime").read_link().unwrap(),
        Path::new("/Library/Developer/CoreSimulator/Volumes/iOS")
    );
    assert_eq!(base.join("Logs").read_link().unwrap(), p.target_logs);
    assert_eq!(
        fs::read_to_string(&plist).unwrap(),
        format!("bplist00\0file://{TARGET}/Poster\0{TARGET}")
    );
    assert_eq!(plist.metadata().unwrap().mode(), before);
    assert_eq!(fs::read_to_string(base.join("other")).unwrap(), SOURCE);
}

#[test]
fn clears_only_generated_stores_and_system_caches() {
    let (_t, p) = fixture();
    let data = p.target.join("data");
    let remove = [
        "var/db/lsd/com.apple.LaunchServices-1-v2.csstore",
        "Library/FrontBoard/applicationState.db",
    ];
    for name in remove {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            seed(&data.join(format!("{name}{suffix}")), "stale")
        }
    }
    let clear = [
        "Library/AppleMediaServices/Engagement/internal/database",
        "Library/Spotlight",
        "Library/chronod/replicator",
        "Library/com.apple.nsurlsessiond",
        "private/var/MobileAsset/AssetsV2/locks",
        "private/var/MobileAsset/AssetsV2/persisted",
        "private/var/db/assetsubscriptiond/history",
        "var/db/diagnostics/Persist",
        "var/db/diagnostics/Special",
        "Containers/Shared/AppGroup/SYSTEM/replicatord",
        "Library/Caches",
        "tmp",
    ];
    for dir in clear {
        seed(&data.join(dir).join("nested/db"), "stale")
    }
    let keep = [
        "var/db/lsd/SystemDataOnly-com.apple.LaunchServices-1.csstore",
        "var/db/lsd/com.apple.LaunchServicesAppProtectionStore.plist",
        "var/db/lsd/unrelated.db",
        "private/var/MobileAsset/AssetsV2/model/AssetData/model.bin",
        "Containers/Bundle/Application/APP/App.app/App",
        "Containers/Data/Application/APP/Documents/db",
        "Containers/Data/Application/APP/Library/Caches/cache",
    ];
    for file in keep {
        seed(&data.join(file), "keep")
    }
    p.sanitize().unwrap();
    for name in remove {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            assert!(!data.join(format!("{name}{suffix}")).exists())
        }
    }
    for dir in clear {
        assert_eq!(data.join(dir).read_dir().unwrap().count(), 0)
    }
    for file in keep {
        assert_eq!(fs::read_to_string(data.join(file)).unwrap(), "keep")
    }
}

#[test]
fn keeps_an_app_database_it_can_move_to_the_clone() {
    let database =
        |id: &str| app_database::tests::database(format!("/{id}/data/App.app").as_bytes());
    for (other, kept) in [
        (None, true),
        (Some("com.apple.LaunchServices-1-v2.csstore-wal"), false),
        (Some("com.apple.LaunchServices-2-v2.csstore"), false),
    ] {
        let (_t, p) = fixture();
        let lsd = p.target.join("data/var/db/lsd");
        let store = lsd.join("com.apple.LaunchServices-1-v2.csstore");
        seed(&store, "");
        fs::write(&store, database(SOURCE)).unwrap();
        if let Some(other) = other {
            seed(&lsd.join(other), "x");
        }
        p.sanitize().unwrap();
        assert_eq!(fs::read(&store).ok(), kept.then(|| database(TARGET)));
        assert_eq!(lsd.read_dir().unwrap().count(), usize::from(kept));
    }
}

#[test]
fn refuses_unknown_source_links_and_hard_links() {
    let (_t, p) = fixture();
    link(
        &p.target.join("data/Library/unknown"),
        &PathBuf::from(format!("/unrecognized/{SOURCE}/state")),
    );
    assert!(
        p.sanitize()
            .unwrap_err()
            .to_string()
            .contains("source simulator")
    );
    let (_t, p) = fixture();
    let file = "data/Library/shared.db";
    seed(&p.source.join(file), "shared");
    hard_link(&p.target.join(file), &p.source.join(file));
    assert!(
        p.sanitize()
            .unwrap_err()
            .to_string()
            .contains("hard-linked")
    );
}

#[test]
fn rejects_linked_store_or_ancestor_and_never_writes_through_links() {
    for path in [
        "var/db/lsd",
        "var/db",
        "Library/FrontBoard",
        "Library/Spotlight",
        "tmp",
    ] {
        let (_t, p) = fixture();
        let outside = p.source.join("data/Library");
        let store = outside.join("com.apple.LaunchServices-1.csstore");
        seed(&store, "safe");
        link(&p.target.join("data").join(path), &outside);
        assert!(p.sanitize().is_err(), "{path}");
        assert_eq!(fs::read_to_string(store).unwrap(), "safe");
    }
    let (_t, p) = fixture();
    let file = p.source.join("data/Library/state");
    link(
        &p.target
            .join("data/var/db/lsd/com.apple.LaunchServices-1.csstore"),
        &file,
    );
    assert!(
        p.sanitize()
            .unwrap_err()
            .to_string()
            .contains("not a regular file")
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "local");
}

#[test]
fn walks_skip_only_a_real_data_tmp() {
    let (_t, p) = fixture();
    let tmp = p.target.join("data/tmp");
    let source = p.source.join("data/Library/state");
    link(&tmp.join("link"), &source);
    seed(&tmp.join("state.plist"), SOURCE);
    p.walk(&p.target_dir, Path::new(""), true, &mut Links::new())
        .unwrap();
    p.verify().unwrap();
    assert_eq!(tmp.join("link").read_link().unwrap(), source);
    assert_eq!(fs::read_to_string(tmp.join("state.plist")).unwrap(), SOURCE);
    link(&p.target.join("data/Library/Caches/link"), &source);
    assert!(p.verify().is_err());
    let (_t, p) = fixture();
    seed(&p.target.join("data/tmp"), "file");
    link(&p.target.join("data/var/link"), &p.source);
    assert!(p.verify().is_err());
}
#[test]
fn source_paths_match_case_and_inode_aliases() {
    let (t, p) = fixture();
    let src = p.source.join("data/Library/state");
    let alias = t.0.join("alias");
    link(&alias, &p.source);
    let alias_file = alias.join("data/Library/state");
    let lower = PathBuf::from(src.to_string_lossy().to_ascii_lowercase());
    assert!(p.references_source(&lower));
    assert!(p.references_source(&alias_file));
    assert!(p.references_source(&alias.join("data/missing")));
    assert!(!p.references_source(&t.0.join(format!("{SOURCE}-other/data"))));
    for (name, path) in [("alias", alias_file), ("lower", lower)] {
        link(&p.target.join(name), &path);
    }
    p.sanitize().unwrap();
    assert_eq!(
        p.target.join("alias").read_link().unwrap(),
        p.target.join("data/Library/state")
    );
    assert!(
        p.target
            .join("lower")
            .read_link()
            .unwrap()
            .starts_with(&p.target)
    );
}

#[test]
fn pinned_inode_and_missing_log_tail_identify_source() {
    let (t, p) = fixture();
    let logs = t.0.join("log-alias");
    let actual = t.0.join("physical");
    seed(&actual.join("placeholder"), "");
    link(&logs, &actual);
    let paths = Paths::pin(&p.source, &p.target, &logs.join("missing")).unwrap();
    let logfile = actual.join("missing").join(SOURCE).join("launchd.log");
    assert!(paths.references_source(&logfile));
    link(&p.target.join("log"), &logfile);
    t.move_aside(&p.source);
    let file = t.0.join("obstruction/data/Library/state");
    assert!(paths.references_source(&file));
    link(&p.target.join("moved"), &file);
    paths.sanitize().unwrap();
    assert_eq!(
        p.target.join("moved").read_link().unwrap(),
        p.target.join("data/Library/state")
    );
    assert_eq!(
        p.target.join("log").read_link().unwrap(),
        actual.join("missing").join(TARGET).join("launchd.log")
    );
}

#[test]
fn external_hard_links_with_different_names_fail() {
    let (t, p) = fixture();
    let file = p.target.join("data/a");
    seed(&file, "shared");
    hard_link(&p.target.join("data/b"), &file);
    p.verify().unwrap();
    hard_link(&t.0.join("other"), &file);
    assert!(p.verify().unwrap_err().to_string().contains("data/a"));
}

#[test]
fn protected_jobs_are_read_only_and_checked() {
    assert!(protected(OsStr::new("LaunchAgents")) && protected(OsStr::new("LaunchDaemons")));
    for symlink in [false, true] {
        let (_t, p) = fixture();
        let job = p.target.join("data/Library/job-fixtures/test.plist");
        if symlink {
            link(&job, &PathBuf::from(format!("/unknown/{SOURCE}-suffix")));
        } else {
            seed(&job, &format!("file://{SOURCE}/state"));
        }
        let e = p.sanitize().unwrap_err();
        assert!(e.to_string().contains("test.plist"));
        if symlink {
            assert!(job.read_link().unwrap().to_string_lossy().contains(SOURCE))
        } else {
            assert!(fs::read_to_string(job).unwrap().contains(SOURCE))
        }
    }
}

#[test]
fn binary_and_lowercase_udids_keep_offsets() {
    let (_t, p) = fixture();
    let file = p.target.join("device.plist");
    let bytes = |id: &str| {
        format!(
            "bplist00{}:{}",
            id,
            id.bytes()
                .map(|b| format!("\0{}", b as char))
                .collect::<String>()
        )
    };
    seed(&file, &bytes(&SOURCE.to_ascii_lowercase()));
    p.sanitize().unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), bytes(TARGET));
}

#[cfg(target_os = "macos")]
#[test]
fn plist_replacement_preserves_user_xattr() {
    use crate::fs_writes::fixtures::fixture_xattr;
    let (_t, p) = fixture();
    let file = p.target.join("data/settings.plist");
    seed(&file, SOURCE);
    assert_eq!(fixture_xattr(&file, true), b"fixture");
    p.sanitize().unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), TARGET);
    assert_eq!(fixture_xattr(&file, false), b"fixture");
}

#[test]
fn validate_all_database_sidecars_before_unlink() {
    for suffix in ["-wal", "-shm", "-journal"] {
        let (_t, p) = fixture();
        let lsd = p
            .target
            .join("data/var/db/lsd/com.apple.LaunchServices-1.csstore");
        let db = p.target.join("data/Library/FrontBoard/applicationState.db");
        seed(&lsd, "lsd");
        seed(&db, "db");
        link(
            &db.with_file_name(format!("applicationState.db{suffix}")),
            &p.source,
        );
        assert!(p.sanitize().is_err());
        assert!(lsd.exists() && db.exists());
    }
}
