use super::cleanup::{clean_device, plan_at};
use super::*;
use crate::fs_writes::disk_fixture::*;
use crate::simctl::du_reference;
use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const ID: &str = "00000000-0000-0000-0000-000000000012";
const ASSETS: &str = "private/var/MobileAsset/AssetsV2";
const LANGUAGE: &str = "private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_LinguisticData";
const APP: &str = "Containers/Data/Application/A";

fn fixture() -> (Temp, Device) {
    let temp = Temp::new();
    let data_path = temp.0.join(ID).join("data");
    mkdir(&data_path);
    let set = temp.0.to_str().unwrap().to_owned();
    state(data_path.parent().unwrap(), ID, 1);
    (
        temp,
        Device {
            udid: ID.into(),
            name: "Test".into(),
            state: "Shutdown".into(),
            platform: leansim_core::Platform::Ios,
            os_version: "26.5".into(),
            set,
            data_path,
            runtime_id: String::new(),
        },
    )
}

fn plan(device: &Device) -> Plan {
    plan_at(ID, &open_data(device).unwrap()).unwrap()
}

fn select(ids: &str) -> Selection {
    Selection::confirmed(ID, ids, true).unwrap()
}

fn clean(device: &Device, ids: &str) -> std::result::Result<CleanupResult, CleanupFailure> {
    clean_device(
        device,
        select(ids),
        false,
        &offline(),
        || Ok(device.clone()),
    )
}

fn du_bytes(root: &Path) -> u64 {
    let out = du_reference(root);
    assert!(out.status.success());
    let kib: u64 = std::str::from_utf8(&out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    kib * 1024
}

#[test]
fn usage_measures_the_parent_of_data_path_only() {
    let (temp, device) = fixture();
    let root = device.data_path.parent().unwrap();
    write(&device.data_path.join("inside"), 16);
    write(&root.join("device.plist"), 32);
    write(&temp.0.join("other-device/data/outside"), 64);

    let measured = device_disk_usage(&device).unwrap().bytes;
    assert_eq!(measured, du_bytes(root));
    assert!(measured > du_bytes(&device.data_path));
    assert!(measured < du_bytes(&temp.0));
}

#[test]
fn usage_matches_du_for_sparse_linked_and_unusual_files() {
    let (temp, device) = fixture();
    let root = device.data_path.parent().unwrap();
    let file = root.join("data/Library/regular");
    write(&file, 128);
    sparse(&root.join("data/Library/sparse"));
    write(&temp.0.join("outside/big"), 512);
    link(&temp.0.join("outside"), &root.join("data/Library/link"));
    link(Path::new("missing"), &root.join("dangling"));
    // First split links across workers, then also put one at the device root.
    for name in ["data/Containers/second name", "third"] {
        hard_link(&file, &root.join(name));
        assert_eq!(device_disk_usage(&device).unwrap().bytes, du_bytes(root));
    }
}

#[test]
fn usage_skips_an_already_counted_directory_identity() {
    let (_temp, device) = fixture();
    let root = device.data_path.parent().unwrap();
    write(&device.data_path.join("file"), 16);
    let original = du_bytes(root);
    // Ordinary users cannot create directory hard links. Simulate a second
    // name for the root, which must not be traversed a second time.
    mkdir(&root.join("mirror"));
    let ino = fs::metadata(root).unwrap().ino();
    dir::STAT_HOOK.set(Some(Box::new(move |path, stat| {
        if path.ends_with("mirror") {
            stat.st_ino = ino;
            stat.st_nlink = 2;
        }
    })));
    let result = device_disk_usage(&device);
    dir::STAT_HOOK.set(None);
    assert_eq!(result.unwrap().bytes, original);
}

#[test]
fn usage_rounds_the_combined_block_count_up_to_whole_kib() {
    let (_temp, device) = fixture();
    let root = device.data_path.parent().unwrap();
    write(&root.join("first"), 1);
    write(&device.data_path.join("second"), 1);
    // APFS normally allocates whole 4 KiB chunks. Supply half-KiB allocations
    // and make the directory subtotal an even number of blocks.
    let root_blocks = fs::metadata(root).unwrap().blocks();
    let base = root_blocks.next_multiple_of(2) * 512;
    for (first, second, expected) in [
        (0, 0, 0),
        (1, 0, 1024),
        (1, 1, 1024),
        (1, 2, 2048),
        (1, 9_495_455, 4_861_673_472),
    ] {
        dir::STAT_HOOK.set(Some(Box::new(move |path, stat| {
            stat.st_blocks = if path.ends_with("data") {
                (root_blocks % 2) as i64
            } else if path.ends_with("device.plist") {
                0
            } else if path.ends_with("first") {
                first
            } else {
                second
            };
        })));
        let result = device_disk_usage(&device);
        dir::STAT_HOOK.set(None);
        assert_eq!(result.unwrap().bytes, base + expected);
    }
}

#[test]
fn unreadable_subtree_fails_size_instead_of_reporting_partial_usage() {
    let (_temp, device) = fixture();
    let root = device.data_path.parent().unwrap();
    for dir in [
        device.data_path.join("secret"),
        device.data_path.clone(),
        root.to_owned(),
    ] {
        write(&dir.join("hidden"), 20);
        chmod(&dir, 0o100);
        let result = device_disk_usage(&device);
        let out = du_reference(root);
        chmod(&dir, 0o700);
        assert_eq!(result.is_ok(), out.status.success());
        // The product emulates BSD du. GNU du uses a different diagnostic.
        #[cfg(target_os = "macos")]
        if !out.status.success() {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            );
            let expected = format!(
                "measure simulator disk usage: exit status 1: {}",
                combined.trim()
            );
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
    }
}

#[test]
fn categories_have_distinct_recovery_and_safe_defaults() {
    let mut seen = HashSet::new();
    for c in CATEGORIES {
        assert!(!c.id.is_empty() && seen.insert(c.id));
        match c.id {
            "required-siri-assets" => {
                assert!(!c.can_clean && !c.default_selected);
                assert!(c.recovery.contains("return automatically"));
            }
            "linguistic-data" => {
                assert!(c.can_clean && !c.default_selected);
                assert!(c.recovery.contains("downloads"));
                assert_eq!(c.risk, "Restored on demand");
            }
            _ => {
                assert!(c.can_clean && c.default_selected);
                assert!(c.recovery.contains("deleted"));
            }
        }
    }
    assert_eq!(seen.len(), 5);
}

#[test]
fn confirmation_and_selection_are_mandatory() {
    for (ids, confirm, error) in [
        (
            "caches",
            false,
            format!(
                "disk-clean permanently deletes data; pass --confirm after reviewing `leansim disk-plan {ID}`"
            ),
        ),
        (
            " , ",
            true,
            "select at least one cleanable disk category".into(),
        ),
        (
            "logs,required-siri-assets",
            true,
            "disk cleanup category \"required-siri-assets\" is measured only and cannot be cleaned"
                .into(),
        ),
        (
            "caches,documents",
            true,
            "unknown disk cleanup category \"documents\"".into(),
        ),
    ] {
        assert_eq!(
            Selection::confirmed(ID, ids, confirm)
                .unwrap_err()
                .to_string(),
            error
        );
    }
}

#[test]
fn cleanup_removes_only_selected_contents() {
    let (_temp, device) = fixture();
    let data = &device.data_path;
    let removed = [
        "Library/Caches",
        "var/db/diagnostics",
        "var/db/uuidtext",
        "var/log",
        "Library/Logs",
        "Containers/Data/Application/A/tmp",
        LANGUAGE,
    ];
    for dir in removed {
        write(&data.join(dir).join("sub/file"), 32);
    }
    let mut keep = Vec::new();
    for protected in [
        "Containers/Data/Application/A/Documents",
        "Media",
        "Mobile Documents",
        "MobileAsset",
        "Library/LaunchDaemons",
        "Containers/Data/Application/A/Library/LaunchAgents",
    ] {
        for name in ["Caches", "Logs", "tmp"] {
            keep.push(data.join(protected).join(name).join("file"));
        }
    }
    for suffix in [
        "UAF_Siri_Understanding",
        "TTS",
        "VoiceServices_Model",
        "VoiceTrigger",
        "PKITrustStore",
        "LinguisticData_other",
    ] {
        keep.push(
            data.join(ASSETS)
                .join(format!("com_apple_MobileAsset_{suffix}/Caches/asset")),
        );
    }
    for path in &keep {
        write(path, 16);
    }
    let before = plan(&device);
    assert!(before.categories.iter().all(|r| r.bytes > 0));
    assert_eq!(
        before
            .categories
            .iter()
            .map(|r| r.targets)
            .collect::<Vec<_>>(),
        [1, 4, 1, 1, 4]
    );
    assert_eq!(
        before.total_bytes,
        before.cleanable_bytes + before.categories[4].bytes
    );
    let result = clean(&device, "temporary,logs, caches,logs, linguistic-data,").unwrap();
    assert_eq!(
        result.category_ids,
        ["caches", "linguistic-data", "logs", "temporary"]
    );
    assert_eq!(result.before_bytes, before.cleanable_bytes);
    assert!(result.reclaimed_bytes > 0);
    assert_eq!(
        result.reclaimed_bytes,
        result.before_bytes - result.after_bytes
    );
    for dir in removed {
        assert_eq!(fs::read_dir(data.join(dir)).unwrap().count(), 0);
    }
    for path in keep {
        assert!(path.is_file(), "{}", path.display());
    }
    assert_eq!(
        serde_json::to_string(&result).unwrap(),
        format!(
            r#"{{"udid":"{ID}","categoryIds":["caches","linguistic-data","logs","temporary"],"beforeBytes":{},"afterBytes":{},"reclaimedBytes":{},"wasBooted":false,"bootStateRestored":false}}"#,
            result.before_bytes, result.after_bytes, result.reclaimed_bytes
        )
    );
}

#[test]
fn bundle_resources_stay_out_of_cleanup() {
    for (id, name) in [("caches", "Caches"), ("logs", "Logs"), ("temporary", "tmp")] {
        let (_temp, device) = fixture();
        let bundle = device.data_path.join("Containers/Bundle/Application");
        let mut resources = Vec::new();
        for dir in [
            "Example.app",
            "Example.app/PlugIns/Example.appex",
            "Example.app/Frameworks/Example.framework",
        ] {
            let path = bundle.join(dir).join(name).join("file");
            write(&path, 4);
            resources.push(path);
        }
        let disposable = device.data_path.join(APP).join(name);
        write(&disposable.join("remove"), 8);
        let before = plan(&device);
        assert_eq!(
            before
                .categories
                .iter()
                .find(|r| r.category.id == id)
                .unwrap()
                .targets,
            1
        );
        assert_eq!(
            before.cleanable_bytes,
            inventory::allocated(&Dir::open(&disposable).unwrap(), false).unwrap()
        );
        assert_eq!(
            before.storage[0].bytes,
            inventory::allocated(&Dir::open(&bundle).unwrap(), false).unwrap()
        );
        clean(&device, id).unwrap();
        assert!(resources.iter().all(|path| path.is_file()));
        assert!(disposable.is_dir() && !disposable.join("remove").exists());
    }
}

#[test]
fn storage_stays_separate_from_cleanup() {
    let (_temp, device) = fixture();
    let data = &device.data_path;
    for name in [
        "Containers/Bundle/Application/Example.app/bin",
        "Containers/Data/Application/A/Documents/project",
        "Containers/Shared/AppGroup/B/Documents/group",
        "Containers/Data/Application/A/Library/Application Support/db",
        "Media/DCIM/photo",
    ] {
        write(&data.join(name), 24);
    }
    let before = plan(&device);
    assert_eq!(before.cleanable_bytes, 0);
    assert!(before.storage.iter().all(|row| row.bytes > 0));
    assert!(before.storage[1].bytes >= 48 * 1024);
    let app = data.join(APP);
    for path in ["Library/Caches/response", "Library/Logs/info", "tmp/work"] {
        write(&app.join(path), 64);
    }
    let sizes = plan(&device).storage;
    write(&app.join("Library/Caches/larger"), 512);
    let after = plan(&device);
    assert_eq!(after.storage[2].bytes, sizes[2].bytes);
    assert!(after.storage[2].bytes < 64 * 1024);
    assert!(after.cleanable_bytes >= 704 * 1024);
    let json = serde_json::to_string(&after).unwrap();
    assert!(json.starts_with(&format!(
        r#"{{"udid":"{ID}","totalBytes":{},"cleanableBytes":{},"categories":[{{"id":"caches""#,
        after.total_bytes, after.cleanable_bytes
    )));
    assert!(json.contains(r#""storage":[{"id":"installed-apps","name":"Installed Apps","#));
}

#[test]
fn nested_targets_and_excluded_ancestors_match_go() {
    let (_temp, device) = fixture();
    for path in [
        "Caches/tmp/Logs/file",
        "tmp/Logs/item",
        "tmp/Caches/Caches/file",
        "Logs/Logs/file",
        "var/log/Logs/item",
    ] {
        write(&device.data_path.join(path), 4);
    }
    let before = plan(&device);
    assert_eq!(
        before
            .categories
            .iter()
            .map(|r| r.targets)
            .collect::<Vec<_>>(),
        [1, 2, 1, 0, 0]
    );
    clean(&device, "logs").unwrap();
    assert!(device.data_path.join("tmp/Logs/item").is_file());
    assert!(device.data_path.join("Caches/tmp/Logs/file").is_file());
}
#[test]
fn intermediate_and_target_symlinks_never_reach_outside() {
    for relative in [LANGUAGE, "var/log", "var/db/diagnostics", "Library/Logs"] {
        let components: Vec<_> = relative.split('/').collect();
        for index in 0..components.len() {
            let (temp, device) = fixture();
            let outside = temp.0.join("outside");
            let keep = outside.join(components[index + 1..].join("/")).join("keep");
            write(&keep, 4);
            let path = device.data_path.join(components[..=index].join("/"));
            link(&outside, &path);
            let result = clean(&device, "logs,linguistic-data");
            if index + 1 < components.len() {
                assert!(result.is_ok(), "{}", path.display());
            }
            assert!(path.is_symlink() && keep.is_file());
        }
    }
}

#[test]
fn refuses_symlinked_device_or_data_directory() {
    for suffix in ["data", ""] {
        let (temp, device) = fixture();
        let path = if suffix.is_empty() {
            temp.0.join(ID)
        } else {
            device.data_path.clone()
        };
        let outside = temp.0.join("outside");
        let keep = outside.join(if suffix.is_empty() {
            "data/Caches/keep"
        } else {
            "Caches/keep"
        });
        write(&keep, 4);
        swap(&path, &outside);
        let err = clean(&device, "caches").unwrap_err();
        if suffix.is_empty() {
            assert!(
                err.to_string()
                    .contains("device path is not a real directory")
            );
        } else {
            assert!(
                err.to_string()
                    .starts_with("simulator data path is not a real directory:")
            );
        }
        assert!(keep.is_file());
    }
}

#[test]
fn internal_symlinks_cannot_redirect_fixed_targets() {
    let (_temp, device) = fixture();
    let private = device.data_path.join("private/var");
    let keep = private.join("log/keep");
    write(&keep, 4);
    link(&private, &device.data_path.join("var"));
    clean(&device, "logs").unwrap();
    assert!(keep.is_file());
}

#[test]
fn child_symlinks_are_unlinked_without_following() {
    let (temp, device) = fixture();
    let outside = temp.0.join("outside");
    write(&outside.join("keep"), 4);
    let path = device.data_path.join("Library/Caches/sub/link");
    link(&outside, &path);
    clean(&device, "caches").unwrap();
    assert!(!path.is_symlink());
    assert!(outside.join("keep").is_file());
}

#[test]
fn rejects_root_parent_and_absolute_components() {
    let (temp, device) = fixture();
    let data = open_data(&device).unwrap();
    let outside = temp.0.join("outside");
    write(&outside.join("keep"), 4);
    write(&data.path.join("keep"), 4);
    let identity = Dir::open(&outside).unwrap().identity;
    for path in [
        Path::new(""),
        Path::new("."),
        Path::new(".."),
        Path::new("../../outside"),
        Path::new("Library/../../../outside"),
        &data.path,
        &outside,
    ] {
        assert!(clear_directory_contents(&data, path, identity).is_err());
    }
    assert!(dir::component(outside.as_os_str()).is_err());
    assert!(outside.join("keep").is_file() && data.path.join("keep").is_file());
}

#[test]
fn swap_after_stat_cannot_redirect_open_or_unlink() {
    for relative in ["Library", "Library/Caches", "Library/Caches/sub"] {
        let (temp, device) = fixture();
        let data = open_data(&device).unwrap();
        let path = Path::new("Library/Caches");
        write(&data.path.join(path).join("sub/item"), 4);
        let identity = Dir::open(&data.path.join(path)).unwrap().identity;
        let outside = temp.0.join("outside");
        let keep = outside.join(match relative {
            "Library" => "Caches/sub/item",
            "Library/Caches" => "sub/item",
            _ => "item",
        });
        write(&keep, 4);
        let victim = data.path.join(relative);
        dir::STAT_HOOK.set(Some(Box::new(move |path, _| {
            if path == victim {
                swap(path, &outside);
            }
        })));
        let result = clear_directory_contents(&data, path, identity);
        dir::STAT_HOOK.set(None);
        assert!(result.is_err());
        assert!(data.path.join(relative).is_symlink());
        assert!(keep.is_file());
    }
}

#[test]
fn simulated_mount_is_rejected_before_descent_or_unlink() {
    for relative in ["Caches", "Caches/mount", "Caches/mount/keep"] {
        let (temp, device) = fixture();
        let data = open_data(&device).unwrap();
        let outside = temp.0.join("outside/keep");
        write(&outside, 4);
        let keep = data.path.join("Caches/mount/keep");
        hard_link(&outside, &keep);
        let victim = data.path.join(relative);
        let identity = Dir::open(&data.path.join("Caches")).unwrap().identity;
        dir::STAT_HOOK.set(Some(Box::new(move |path, stat| {
            if path == victim {
                stat.st_dev ^= 1;
            }
        })));
        let result = clear_directory_contents(&data, Path::new("Caches"), identity);
        dir::STAT_HOOK.set(None);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("filesystem boundary")
        );
        assert!(outside.is_file() && keep.is_file());
    }
}

#[test]
fn transient_missing_target_is_ok_but_replacement_is_not() {
    let (temp, device) = fixture();
    let data = open_data(&device).unwrap();
    let tmp = Path::new("tmp");
    assert!(clear_directory_contents(&data, tmp, (0, 0)).is_ok());
    let outside = temp.0.join("outside");
    write(&outside.join("keep"), 4);
    link(&outside, &data.path.join(tmp));
    assert!(clear_directory_contents(&data, tmp, (0, 0)).is_err());
    assert!(outside.join("keep").is_file());
}

#[test]
fn aliases_and_running_or_transitioning_devices_cannot_be_cleaned() {
    let (_temp, device) = fixture();
    let keep = device.data_path.join("Caches/keep");
    write(&keep, 4);
    for state in ["Booted", "Booting", "Shutting Down", "Unknown"] {
        let mut running = device.clone();
        running.state = state.into();
        assert_eq!(
            clean(&running, "caches").unwrap_err().to_string(),
            format!("refusing disk cleanup: simulator {ID} is not shut down")
        );
        assert_eq!(
            clean_device(&device, select("caches"), true, &offline(), || Ok(
                running.clone()
            ))
            .unwrap_err()
            .to_string(),
            format!("refusing disk cleanup: simulator {ID} changed or is not shut down")
        );
    }
    for alias in ["all", "booted", "../data"] {
        let mut other = device.clone();
        other.udid = alias.into();
        assert!(clean(&other, "caches").is_err());
    }
    assert!(keep.is_file());
}

#[derive(Default)]
struct FakeLifecycle {
    stopped: Cell<bool>,
    restored: Cell<bool>,
    fail_boot: bool,
    refuse_shutdown: bool,
}

fn offline() -> FakeLifecycle {
    FakeLifecycle {
        refuse_shutdown: true,
        ..Default::default()
    }
}

impl Lifecycle for FakeLifecycle {
    fn check_idle(&self) -> Result<()> {
        Ok(())
    }
    fn shutdown_and_wait(&self, device: &Device) -> Result<()> {
        assert_eq!(device.udid, ID);
        if self.refuse_shutdown {
            return Err(Error::Other(format!(
                "refusing disk cleanup: simulator {ID} is not shut down"
            )));
        }
        self.stopped.set(true);
        Ok(())
    }
    fn boot_and_wait(&self, device: &Device, check_pin: &dyn Fn() -> Result<()>) -> Result<()> {
        check_pin()?;
        assert_eq!(device.udid, ID);
        assert!(self.stopped.get());
        self.restored.set(true);
        if self.fail_boot {
            Err(Error::Other("boot failed".into()))
        } else {
            Ok(())
        }
    }
}

#[test]
fn shutdown_precedes_deletion_and_preserve_controls_restore() {
    for preserve in [true, false] {
        let (_temp, mut device) = fixture();
        device.state = "Booted".into();
        let item = device.data_path.join("tmp/item");
        write(&item, 4);
        let lifecycle = FakeLifecycle::default();
        let result = clean_device(&device, select("temporary"), preserve, &lifecycle, || {
            assert!(lifecycle.stopped.get() && item.is_file());
            Ok(Device {
                state: "Shutdown".into(),
                ..device.clone()
            })
        })
        .unwrap();
        assert!(!item.exists() && result.was_booted);
        assert_eq!(result.boot_state_restored, preserve);
        assert_eq!(lifecycle.restored.get(), preserve);
    }
}

#[test]
fn lost_device_prevents_restore() {
    let (_temp, mut device) = fixture();
    device.state = "Booted".into();
    let lifecycle = FakeLifecycle {
        fail_boot: true,
        ..Default::default()
    };
    let error = clean_device(&device, select("caches"), true, &lifecycle, || {
        Err(Error::Other("lost device".into()))
    })
    .unwrap_err();
    assert!(!lifecycle.restored.get());
    assert_eq!(error.to_string(), "lost device");
}

mod safety;
