use super::*;
#[test]
fn replaced_data_or_cache_after_planning_is_never_cleared() {
    for replace_data in [true, false] {
        let (_temp, device) = fixture();
        let cache = device.data_path.join("Library/Caches");
        let (victim, file) = if replace_data {
            (&device.data_path, "Library/Caches/keep")
        } else {
            (&cache, "keep")
        };
        write(&victim.join(file), 4);
        let result = clean_device(&device, select("caches"), false, &offline(), || {
            move_aside(victim);
            write(&victim.join(file), 8);
            Ok(device.clone())
        });
        let error = result.unwrap_err().to_string();
        if replace_data {
            assert!(error.ends_with("changed or is not shut down"));
        } else {
            assert!(error.ends_with("cleanup target changed after discovery"));
        }
        assert!(victim.join(file).is_file());
        assert!(victim.with_extension("moved").join(file).is_file());
    }
}

#[test]
fn rescan_cleans_shutdown_created_targets() {
    let (_temp, device) = fixture();
    let planned = device.data_path.join("Library/Caches/old");
    let added = device.data_path.join("other/Caches/new");
    write(&planned, 4);
    let result = clean_device(&device, select("caches"), false, &offline(), || {
        write(&added, 32);
        Ok(device.clone())
    })
    .unwrap();
    assert!(!planned.exists() && !added.exists());
    assert_eq!(result.after_bytes, plan(&device).cleanable_bytes);
    assert!(result.reclaimed_bytes > 0);
}

#[test]
fn inventory_counts_both_names_of_a_hard_link() {
    let (_temp, device) = fixture();
    let cache = device.data_path.join("Caches");
    let file = cache.join("first");
    write(&file, 16);
    hard_link(&file, &cache.join("second"));
    let blocks = fs::metadata(&cache).unwrap().blocks() + 2 * fs::metadata(file).unwrap().blocks();
    assert_eq!(plan(&device).cleanable_bytes, blocks * 512);
}

#[test]
fn missing_and_invalid_data_paths_match_go() {
    let (_temp, mut device) = fixture();
    move_aside(&device.data_path);
    assert_eq!(
        clean(&device, "logs").unwrap_err().to_string(),
        format!(
            "locate simulator data: lstat {}: no such file or directory",
            device.data_path.display()
        )
    );
    write(&device.data_path, 4);
    assert_eq!(
        clean(&device, "logs").unwrap_err().to_string(),
        format!(
            "simulator data path is not a real directory: {}",
            device.data_path.display()
        )
    );
    device.data_path.clear();
    assert_eq!(
        clean(&device, "logs").unwrap_err().to_string(),
        format!("simctl reported no data path for {ID}")
    );
}

#[test]
fn lowercase_documents_survive_on_case_insensitive_volume() {
    let (_temp, d) = fixture();
    let keep = d.data_path.join("documents/Caches/x");
    write(&keep, 4);
    if !d.data_path.join("Documents").exists() {
        eprintln!("skipping case-insensitive alias test on case-sensitive volume");
        return;
    }
    clean(&d, "caches").unwrap();
    assert!(keep.is_file());
}

#[test]
fn protected_aliases_and_inventory_exclusions() {
    let (_temp, d) = fixture();
    for dir in [
        "documents",
        "MOBILE documents",
        "media",
        "mobileasset",
        "containers/bundle",
    ] {
        write(&d.data_path.join(dir).join("Caches/x"), 8);
    }
    let app = d.data_path.join(APP);
    for dir in ["documents", "caches", "logs", "TMP"] {
        write(&app.join(dir).join("item"), 64);
    }
    let before = plan(&d);
    assert!(before.storage[2].bytes < 64 * 1024);
    assert_eq!(before.cleanable_bytes, 0);
    clean(&d, "caches").unwrap();
    for dir in [
        "documents",
        "MOBILE documents",
        "media",
        "mobileasset",
        "containers/bundle",
    ] {
        assert!(d.data_path.join(dir).join("Caches/x").exists());
    }
}

#[test]
fn folded_identity_protects_non_ascii_alias() {
    let (_t, d) = fixture();
    let keep = d.data_path.join("Documentſ/Caches/x");
    write(&keep, 4);
    mkdir(&d.data_path.join("Documents"));
    let ino = fs::metadata(d.data_path.join("Documentſ")).unwrap().ino();
    dir::STAT_HOOK.set(Some(Box::new(move |p, s| {
        if p.ends_with("Documents") {
            s.st_ino = ino;
        }
    })));
    let result = clean(&d, "caches");
    dir::STAT_HOOK.set(None);
    result.unwrap();
    assert!(keep.is_file());
}

#[test]
fn nested_targets_count_once_and_remain_selectable() {
    let (_t, d) = fixture();
    let dir = d.data_path.join("Logs");
    let file = dir.join("Caches/x");
    write(&file, 8);
    let bytes = inventory::allocated(&Dir::open(&dir).unwrap(), false).unwrap();
    assert_eq!(plan(&d).cleanable_bytes, bytes);
    clean(&d, "caches").unwrap();
    assert!(!file.exists());
}

#[test]
fn data_path_must_belong_to_set() {
    let (_t, d) = fixture();
    let (other, mut forged) = fixture();
    forged.set = d.set.clone();
    let keep = other.0.join(ID).join("data/Caches/x");
    write(&keep, 4);
    assert!(device_disk_usage(&forged).is_err());
    assert!(open_data(&forged).is_err());
    assert!(clean(&forged, "caches").is_err() && keep.exists());
    for suffix in [".", ".."] {
        let mut bad = d.clone();
        bad.data_path.push(suffix);
        assert!(device_disk_usage(&bad).is_err() && open_data(&bad).is_err());
    }
    let outside = other.0.join("real");
    mkdir(&outside);
    swap(&d.data_path, &outside);
    assert!(device_disk_usage(&d).is_err());
}

#[test]
fn set_root_alias_is_allowed_and_pinned() {
    let (t, mut d) = fixture();
    let alias = t.0.join("alias");
    link(&t.0, &alias);
    d.set = alias.to_str().unwrap().to_owned();
    let file = d.data_path.join("Caches/x");
    write(&file, 8);
    let expected = du_bytes(d.data_path.parent().unwrap());
    assert_eq!(device_disk_usage(&d).unwrap().bytes, expected);
    d.data_path = alias.join(ID).join("data");
    assert_eq!(device_disk_usage(&d).unwrap().bytes, expected);
    clean(&d, "caches").unwrap();
    assert!(!file.exists());
}

#[test]
fn state_change_stops_next_target_and_reports_progress() {
    let (_t, d) = fixture();
    let first = d.data_path.join("Caches/first");
    let second = d.data_path.join("Logs/second");
    write(&first, 4);
    write(&second, 4);
    let device = d.data_path.parent().unwrap().to_owned();
    let trigger = first.clone();
    dir::STAT_HOOK.set(Some(Box::new(move |path, _| {
        if path.ends_with("device.plist") && !trigger.exists() {
            state(&device, ID, 3);
        }
    })));
    let result = clean(&d, "caches,logs");
    dir::STAT_HOOK.set(None);
    let failure = result.unwrap_err();
    assert_eq!(failure.cleared, [std::path::PathBuf::from("Caches")]);
    assert_eq!(failure.removed_entries, 1);
    let err = failure.to_string();
    assert!(
        err.contains("Caches") && err.contains("not shut down"),
        "{err}"
    );
    assert!(!first.exists() && second.exists());
}

#[test]
fn empty_unreadable_child_can_be_unlinked() {
    let (_t, d) = fixture();
    let child = d.data_path.join("Caches/empty");
    mkdir(&child);
    chmod(&child, 0);
    let result = clean(&d, "caches");
    if child.exists() {
        chmod(&child, 0o700);
    }
    result.unwrap();
    assert!(!child.exists());
}

#[test]
fn confirmation_is_bound_to_device() {
    let (_t, d) = fixture();
    let file = d.data_path.join("Caches/file");
    write(&file, 4);
    let selection =
        Selection::confirmed("00000000-0000-0000-0000-000000000099", "caches", true).unwrap();
    assert!(clean_device(&d, selection, false, &offline(), || Ok(d.clone())).is_err());
    assert!(file.is_file());
}

#[test]
fn allocated_bytes_saturate() {
    let (_t, d) = fixture();
    write(&d.data_path.join("huge"), 4);
    dir::STAT_HOOK.set(Some(Box::new(|p, s| {
        if p.ends_with("huge") {
            s.st_blocks = i64::MAX;
        }
    })));
    let size = device_disk_usage(&d);
    dir::STAT_HOOK.set(None);
    assert_eq!(size.unwrap().bytes, u64::MAX);
}

#[test]
fn thousand_level_walks_do_not_overflow() {
    raise_descriptor_limit();
    let (_t, d) = fixture();
    let logs = d.data_path.join(APP).join("Logs");
    deep_tree(&logs, 1000);
    assert!(device_disk_usage(&d).is_ok());
    assert_eq!(plan(&d).categories[1].targets, 1);
    clean(&d, "logs").unwrap();
    assert_eq!(fs::read_dir(logs).unwrap().count(), 0);
}

#[test]
fn skipped_log_link_keeps_json_and_other_targets_intact() {
    let (t, d) = fixture();
    let outside = t.0.join("outside");
    let keep = outside.join("history");
    write(&keep, 4);
    let logs = d.data_path.join("Library/Logs");
    link(&outside, &logs);
    let other = d.data_path.join("var/log/remove");
    write(&other, 4);
    let before = plan(&d);
    assert_eq!(before.skipped, std::slice::from_ref(&logs));
    assert!(
        serde_json::to_value(&before)
            .unwrap()
            .get("skipped")
            .is_none()
    );
    let result = clean(&d, "logs").unwrap();
    assert_eq!(result.skipped, std::slice::from_ref(&logs));
    assert!(
        serde_json::to_value(&result)
            .unwrap()
            .get("skipped")
            .is_none()
    );
    assert!(logs.is_symlink() && keep.is_file() && !other.exists());
}

#[test]
fn data_swap_between_targets_stops_cleanup_and_restore() {
    let (_t, mut d) = fixture();
    d.state = "Booted".into();
    let data = d.data_path.clone();
    let first = data.join("Caches/first");
    write(&first, 4);
    write(&data.join("Logs/second"), 4);
    let lifecycle = FakeLifecycle::default();
    dir::STAT_HOOK.set(Some(Box::new(move |p, _| {
        if p.ends_with("device.plist") && !first.exists() && !data.with_extension("moved").exists()
        {
            move_aside(&data);
            write(&data.join("Logs/second"), 4);
        }
    })));
    let result = clean_device(&d, select("caches,logs"), true, &lifecycle, || {
        Ok(Device {
            state: "Shutdown".into(),
            ..d.clone()
        })
    });
    dir::STAT_HOOK.set(None);
    assert_eq!(result.unwrap_err().removed_entries, 1);
    assert!(!lifecycle.restored.get());
    for path in [&d.data_path, &d.data_path.with_extension("moved")] {
        assert!(path.join("Logs/second").exists());
    }
}

#[test]
fn inventory_saturates_totals() {
    let (_t, d) = fixture();
    for name in ["Caches/huge", "tmp/huge", "Media/huge"] {
        write(&d.data_path.join(name), 4);
    }
    dir::STAT_HOOK.set(Some(Box::new(|p, s| {
        if p.ends_with("huge") {
            s.st_blocks = i64::MAX;
        }
    })));
    let result = plan_at(ID, &open_data(&d).unwrap());
    dir::STAT_HOOK.set(None);
    let p = result.unwrap();
    assert_eq!(
        (p.total_bytes, p.cleanable_bytes, p.storage[3].bytes),
        (u64::MAX, u64::MAX, u64::MAX)
    );
}

#[test]
fn retargeted_set_alias_prevents_deletion_and_restore() {
    let (temp, mut d) = fixture();
    let (other, _) = fixture();
    let alias = temp.0.join("set-link");
    link(&temp.0, &alias);
    d.set = alias.to_str().unwrap().into();
    d.state = "Booted".into();
    let original = d.data_path.join("Caches/x");
    let replacement = other.0.join(ID).join("data/Caches/x");
    write(&original, 4);
    write(&replacement, 4);
    let lifecycle = FakeLifecycle::default();
    let result = clean_device(&d, select("caches"), true, &lifecycle, || {
        swap(&alias, &other.0);
        Ok(Device {
            state: "Shutdown".into(),
            ..d.clone()
        })
    });
    assert!(result.is_err() && !lifecycle.restored.get());
    assert!(original.exists() && replacement.exists());
}

#[test]
fn failed_second_target_reports_first() {
    let (_t, d) = fixture();
    let first = d.data_path.join("Caches/old");
    let blocked = d.data_path.join("Logs/blocked");
    write(&first, 4);
    write(&blocked.join("keep"), 4);
    chmod(&blocked, 0);
    if fs::read_dir(&blocked).is_ok() {
        chmod(&blocked, 0o700);
        eprintln!("skipping permission test for a user who can read mode 000");
        return;
    }
    let result = clean(&d, "caches,logs");
    chmod(&blocked, 0o700);
    let err = result.unwrap_err();
    assert_eq!(err.removed_entries, 1);
    assert_eq!(err.cleared, [PathBuf::from("Caches")]);
    assert!(err.to_string().contains("Cleared Caches"));
    assert!(err.to_string().contains("Logs"));
    assert!(!first.exists() && blocked.join("keep").exists());
}

#[test]
fn fixed_log_alias_and_nested_target_count_once() {
    let (_t, d) = fixture();
    let dir = d.data_path.join("library/Logs");
    write(&dir.join("Logs/file"), 16);
    let plan = plan(&d);
    assert_eq!(plan.categories[1].targets, 1);
    assert_eq!(
        plan.total_bytes,
        inventory::allocated(&Dir::open(&dir).unwrap(), false).unwrap()
    );
}
