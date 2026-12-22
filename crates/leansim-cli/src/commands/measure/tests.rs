use super::*;
use leansim_core::Platform;

fn row(name: &str, processes: usize, bytes: u64, cpu: f64) -> Row {
    let device = Device {
        udid: name.into(),
        name: name.into(),
        state: "Booted".into(),
        platform: Platform::Ios,
        os_version: "26.5".into(),
        set: "default".into(),
        data_path: Default::default(),
        runtime_id: String::new(),
    };
    let mut row = Row::new(device, None);
    row.memory = Some(Measurement {
        processes,
        bytes,
        cpu,
        ..Default::default()
    });
    row
}

fn key(m: &mut Model, c: char) -> bool {
    m.key(KeyEvent::from(KeyCode::Char(c)))
}

fn fleet() -> Model {
    let mut m = Model::new("");
    let f = Fleet {
        sims: vec![
            row("a", 100, 300, 5.),
            row("b", 50, 100, 30.),
            row("c", 200, 200, 1.),
        ],
        total_bytes: 600,
    };
    m.update(Ok(f), Snapshot::new());
    m
}

fn json(v: &impl Serialize) -> String {
    String::from_utf8(crate::commands::json_bytes(v).unwrap()).unwrap()
}

#[test]
fn measurement_json() {
    let m = Measurement {
        processes: 70,
        bytes: 123,
        cpu: 12.,
        shared_cache_unshared: true,
        dyld_cache_missing: true,
        runtime_id: "iOS".into(),
    };
    assert_eq!(
        json(&m),
        r#"{
  "processes": 70,
  "bytes": 123,
  "cpu": 12,
  "sharedCacheUnshared": true,
  "dyldCacheMissing": true,
  "runtimeId": "iOS"
}
"#
    );
    assert!(warning(&m).contains("no dyld shared cache"));
    assert!(!warning(&m).contains("__DATA_CONST"));
}

#[test]
fn refresh_keeps_all_rows_in_order_with_more_devices_than_workers() {
    use std::{collections::HashSet, sync::Condvar};

    #[derive(Default)]
    struct Progress {
        workers: HashSet<thread::ThreadId>,
        active: usize,
        peak: usize,
        ninth_started: bool,
    }

    let devices = (0..17)
        .map(|i| row(&i.to_string(), 0, 0, 0.).device)
        .collect();
    let mut snapshot = Snapshot::new();
    for id in ["0", "3", "12"] {
        snapshot.insert(id.into(), Ok(vec![]));
    }
    let progress = Mutex::new(Progress::default());
    let ready = Condvar::new();
    let fleet = refresh_fleet(devices, &snapshot, false, |d| {
        let id = d.udid.parse::<usize>().unwrap();
        let mut state = progress.lock().unwrap();
        state.workers.insert(thread::current().id());
        state.active += 1;
        state.peak = state.peak.max(state.active);
        state.ninth_started |= id == 8;
        ready.notify_all();

        // Once all eight are busy, only device 3 can finish. Its worker must
        // start device 8 before device 0 (tied with 3 on memory) can return.
        let (mut state, timeout) = ready
            .wait_timeout_while(state, Duration::from_secs(3), |s| {
                s.peak < 8 || (id != 3 && !s.ninth_started)
            })
            .unwrap();
        assert!(!timeout.timed_out(), "device {id} stalled");
        state.active -= 1;
        Ok((id, 17))
    })
    .unwrap();
    let state = progress.into_inner().unwrap();
    assert_eq!(state.peak, 8);
    assert_eq!(state.workers.len(), 8);
    let order: Vec<_> = fleet
        .sims
        .iter()
        .map(|r| r.managed_disabled.unwrap())
        .collect();
    assert_eq!(
        order,
        [0, 3, 12, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16]
    );
}

#[test]
fn fleet_json() {
    assert_eq!(
        json(&Fleet::default()),
        "{\n  \"sims\": null,\n  \"totalBytes\": 0\n}\n"
    );
    let mut r = row("a", 3, 40, 1.5);
    r.set_status(Ok((0, 158)));
    r.disk_bytes = Some(0);
    assert_eq!(
        json(&Fleet {
            sims: vec![r],
            total_bytes: 40
        }),
        r#"{
  "sims": [
    {
      "udid": "a",
      "name": "a",
      "state": "Booted",
      "platform": "iOS",
      "osVersion": "26.5",
      "set": "default",
      "managedDisabled": 0,
      "managedTotal": 158,
      "memory": {
        "processes": 3,
        "bytes": 40,
        "cpu": 1.5
      },
      "diskBytes": 0
    }
  ],
  "totalBytes": 40
}
"#
    );
}

#[test]
fn top_status_error_keeps_memory_and_zero_total() {
    let mut r = row("a", 3, 40, 1.);
    r.set_status(Err(leansim_apple::Error::Other("failed".into())));
    assert_eq!(r.state(), "?");
    let text = json(&r);
    assert!(!text.contains("managedDisabled"));
    assert!(text.contains(
        r#""managedTotal": 0,
  "statusError": "failed",
  "memory": {"#
    ));
}

#[test]
fn process_json() {
    let p = Process {
        pid: 4,
        command: "<&>\u{2028}\u{2029}".into(),
        bytes: 100,
        cpu: 0.,
    };
    let mut out = TopProcesses {
        udid: "id",
        name: "",
        processes: &[p],
        total_bytes: 100,
    };
    assert_eq!(
        json(&out),
        r#"{
  "udid": "id",
  "processes": [
    {
      "pid": 4,
      "command": "\u003c\u0026\u003e\u2028\u2029",
      "bytes": 100,
      "cpu": 0
    }
  ],
  "totalBytes": 100
}
"#
    );
    out.processes = &[];
    assert!(json(&out).contains("\"processes\": []"));
}

#[test]
fn go_float_formatting() {
    for (v, want) in [
        (0.0, "0"),
        (-0.0, "-0"),
        (1.0, "1"),
        (1e-6, "0.000001"),
        (1e-7, "1e-7"),
        (1.25e-6, "0.00000125"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (1.0000000000000002, "1.0000000000000002"),
    ] {
        assert_eq!(json(&v).trim(), want);
    }
}

#[test]
fn dyld_warning() {
    let mut m = Measurement {
        dyld_cache_missing: true,
        runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-26-3".into(),
        ..Measurement::default()
    };
    assert!(warning(&m).contains("the iOS 26.3 simulator runtime has no dyld shared cache"));
    assert!(warning(&m).ends_with("\n  xcrun simctl runtime dyld_shared_cache update com.apple.CoreSimulator.SimRuntime.iOS-26-3\n"));
    m.dyld_cache_missing = false;
    assert!(warning(&m).is_empty());
    m.shared_cache_unshared = true;
    assert!(warning(&m).contains("__DATA_CONST"));
}

#[test]
fn sizes_and_unicode() {
    for (bytes, want) in [
        (0, "0B"),
        (512, "512B"),
        (1024, "1.0K"),
        (1536, "1.5K"),
        (1 << 20, "1.0M"),
        (900 << 20, "900.0M"),
        (1 << 30, "1.0G"),
        ((3 << 30) + (1 << 29), "3.5G"),
    ] {
        assert_eq!(fmt_bytes(bytes), want);
    }
    assert_eq!(human_bytes(8 << 10), "8 KB");
    assert_eq!(human_bytes(3 << 29), "1.50 GB");
    assert_eq!(truncate("模拟器名称", 4), "模拟器…");
    assert_eq!(truncate("short", 10), "short");
}

#[test]
fn state_label() {
    let mut s = row("sim", 1, 1, 0.);
    s.managed_total = 158;
    for (disabled, label) in [
        (Some(158), "slim"),
        (Some(40), "part"),
        (Some(0), "stock"),
        (None, "?"),
    ] {
        s.managed_disabled = disabled;
        assert_eq!(s.state(), label);
    }
    s.status_error = "not booted".into();
    assert_eq!(s.state(), "?");
}

#[test]
fn sort_keys() {
    let mut m = fleet();
    let order = |m: &Model| {
        m.fleet
            .sims
            .iter()
            .map(|s| s.device.name.as_str())
            .collect::<String>()
    };
    assert_eq!(order(&m), "acb");
    for (c, want) in [('c', "bac"), ('c', "cab"), ('p', "cab"), ('n', "cba")] {
        key(&mut m, c);
        assert_eq!(order(&m), want);
    }
    m.disk.insert("a".into(), 123);
    key(&mut m, 'd');
    assert_eq!(order(&m), "acb");
    m.fleet.sims[2].managed_disabled = Some(1);
    key(&mut m, 's');
    assert_eq!(order(&m), "bac");
}

#[test]
fn os_less() {
    for (a, b, less) in [
        ("9.0", "26.4", true),
        ("26.4", "9.0", false),
        ("17.5", "18.3", true),
        ("26.4", "26.10", true),
        ("18.3", "18.3", false),
        ("18", "18.3", true),
        ("", "17.5", true),
    ] {
        assert_eq!(os_cmp(a, b).is_lt(), less);
    }
}

#[test]
fn reanchor_and_remove() {
    let mut m = fleet();
    key(&mut m, 'j');
    m.fleet.sims[1].memory.as_mut().unwrap().bytes = 400;
    m.sort_rows();
    assert_eq!(m.cursor, 0);
    assert_eq!(m.fleet.sims[0].device.udid, "c");
    m.fleet.sims.remove(0);
    m.sort_rows();
    assert_eq!(m.cursor, 0);
    assert_eq!(m.anchor, None);
}

#[test]
fn static_fleet_output() {
    let mut s = row("iPhone 15", 70, 900 << 20, 12.);
    s.device.udid = "ABCD1234-5678".into();
    let out = static_fleet(&Fleet {
        sims: vec![s],
        total_bytes: 900 << 20,
    });
    for expected in [
        "iPhone 15",
        "ABCD1234",
        "70",
        "900.0M",
        "1 booted · total 900.0M",
    ] {
        assert!(out.contains(expected));
    }
    assert!(!out.contains("DISK"));
}

#[test]
fn fleet_platform_order_and_labels() {
    let mut m = Model::new("");
    for (platform, v) in [
        (Platform::WatchOs, "11.5"),
        (Platform::TvOs, "26.0"),
        (Platform::Ios, "26.5"),
        (Platform::TvOs, "18.5"),
    ] {
        let mut s = row("device", 1, 1, 0.);
        s.device.platform = platform;
        s.device.os_version = v.into();
        m.fleet.sims.push(s);
    }
    key(&mut m, 'o');
    key(&mut m, 'o');
    for (s, want) in m
        .fleet
        .sims
        .iter()
        .zip(["iOS 26.5", "tvOS 18.5", "tvOS 26.0", "watchOS 11.5"])
    {
        assert_eq!(s.os(), want);
        assert!(static_fleet(&m.fleet).contains(want));
    }
}

#[test]
fn drill_navigation_and_refresh_errors() {
    let mut m = fleet();
    let rows = (1..=4)
        .map(|pid| Process {
            pid,
            command: format!("cmd{pid}"),
            bytes: pid as u64,
            cpu: 5. - pid as f64,
        })
        .collect();
    m.snapshot.insert("a".into(), Ok(rows));
    assert!(m.view(90, 10)[0].to_string().contains("RAM▼"));
    key(&mut m, 'l');
    assert!(m.view(90, 7)[3].to_string().ends_with("cmd4"));
    key(&mut m, 'c');
    key(&mut m, 'p');
    assert!(m.view(90, 7)[3].to_string().ends_with("cmd1"));
    for _ in 0..5 {
        key(&mut m, 'j');
    }
    assert!(
        m.view(90, 7)
            .last()
            .unwrap()
            .to_string()
            .contains("3–4 of 4")
    );
    key(&mut m, 'h');
    m.update(
        Err(leansim_apple::Error::Other("failed".into())),
        Snapshot::new(),
    );
    assert_eq!(m.fleet.sims.len(), 3);
    assert_eq!(
        m.view(90, 10).last().unwrap().to_string(),
        "refresh error: failed"
    );
    assert!(key(&mut m, 'q'));
    assert!(m.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
}
