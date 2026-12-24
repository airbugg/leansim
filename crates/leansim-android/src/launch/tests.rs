use super::*;
use crate::{ini::Ini, tests::Fixture};
use std::{
    fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::ExitStatusExt,
    },
};

fn options(profile: &str) -> StartOptions<'_> {
    StartOptions {
        profile,
        read_only: false,
        port: None,
        wait: None,
        experimental: false,
    }
}

fn phone() -> Avd {
    Avd {
        name: "Pixel".into(),
        path: "/Pixel.avd".into(),
        api: Some(34),
        abi: Some("arm64-v8a".into()),
        running: vec![],
        config: Ini::from([("hw.lcd.density".into(), "320".into())]),
    }
}

#[test]
fn golden_launch_arguments() {
    check_launch_arguments(5554, "-avd Pixel -port 5554 -grpc 8554 -grpc-use-jwt");
    check_launch_arguments(5584, "-avd Pixel -port 5584 -grpc 8569 -grpc-use-jwt");
}

fn check_launch_arguments(port: u16, prefix: &str) {
    let avd = phone();
    let ci = "-no-audio -camera-front none -camera-back none -no-boot-anim -no-window";
    for (host, gpu) in [
        ("macos-arm64", "host"),
        ("macos-x86_64", "host"),
        ("linux-arm64", "software"),
        ("linux-x86_64", "software"),
    ] {
        for api in 34..=37 {
            let ram = if api == 37 { 4096 } else { 2560 };
            for read_only in [false, true] {
                let suffix = if read_only {
                    " -read-only -no-snapshot-save"
                } else {
                    ""
                };
                for p in profiles(api, host).unwrap() {
                    let flags = match p.name {
                        "dev" => format!("-gpu host -memory {ram} -cores 4 -skin 1080x1920"),
                        "ci" | "ci-atd" => {
                            format!("-gpu {gpu} -memory {ram} -cores 2 {ci} -skin 720x1280")
                        }
                        "ci-lowram" if api == 37 => {
                            assert!(arguments(&avd, p, port, read_only).is_err());
                            continue;
                        }
                        "ci-lowram" => {
                            format!("-gpu {gpu} -memory 1536 -cores 2 -lowram {ci} -skin 720x1280")
                        }
                        _ => panic!("missing golden arguments"),
                    };
                    let (args, reason) = arguments(&avd, p, port, read_only).unwrap();
                    let expected = format!("{prefix} {flags}{suffix}");
                    assert_eq!(args, expected.split_whitespace().collect::<Vec<_>>());
                    assert_eq!(reason, None);
                }
            }
        }
    }
}

#[test]
fn skin_depends_on_the_avd_density() {
    let mut avd = phone();
    for dpi in ["320", "360", "361", "420", "0", "bad", ""] {
        avd.config.insert("hw.lcd.density".into(), dpi.into());
        let p = profile(&avd, "macos-arm64", &options("ci")).unwrap();
        let (args, reason) = arguments(&avd, p, 5554, false).unwrap();
        let skin = matches!(dpi, "320" | "360");
        assert_eq!(args.iter().any(|s| s == "-skin"), skin);
        assert_eq!(reason.is_none(), skin);
        if dpi == "420" {
            assert!(reason.unwrap().contains("320 dp"));
        }
    }
}

#[test]
fn refuses_incompatible_images_and_profiles() {
    let mut avd = phone();
    let host = "macos-arm64";
    assert!(profile(&avd, "macos-x86_64", &options("ci")).is_err());
    assert!(profile(&avd, host, &options("ci-atd")).is_err());
    let mut low = options("ci-lowram");
    assert!(profile(&avd, host, &low).is_err());
    low.experimental = true;
    assert!(profile(&avd, host, &low).is_ok());
    avd.api = Some(37);
    assert!(profile(&avd, host, &low).is_err());
}

#[test]
fn doctor_and_start_agree_on_atd_images() {
    let f = Fixture::new();
    let dir = f.root.join("avd/Pixel.avd");
    fs::create_dir(&dir).unwrap();
    fs::write(
        f.root.join("avd/Pixel.ini"),
        "path.rel=avd/Pixel.avd\ntarget=android-34",
    )
    .unwrap();
    for (setting, atd) in [
        ("tag.id=aosp_atd", true),
        ("tag.ids=other,google_atd", true),
        ("tag.ids=other;aosp_atd more", true),
        ("image.sysdir.1=android-34/google_atd/arm64-v8a/", true),
        ("disk.systemPartition.initPath=/aosp_atd/system.img", true),
        ("tag.id=google_atd_extra", false),
        ("hw.device.name=aosp_atd", false),
    ] {
        let config = format!("abi.type=arm64-v8a\n{setting}");
        fs::write(dir.join("config.ini"), config).unwrap();
        let doctor = f.paths.doctor(Some("Pixel")).unwrap();
        assert_eq!(doctor.devices[0].atd, atd, "{setting}");
        let avds = f.paths.discover().unwrap();
        let accepts = |name| profile(&avds[0], "macos-arm64", &options(name)).is_ok();
        assert_eq!(accepts("ci-atd"), atd, "{setting}");
        assert_eq!(accepts("dev"), !atd, "{setting}");
    }
}

#[test]
fn exact_name_second_writer_and_registered_port() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("Pixel", 5554);
    let arch = profiles::host_arch().unwrap();
    let abi = profiles::native_abi(arch).unwrap();
    fs::write(dir.join("config.ini"), format!("abi.type={abi}")).unwrap();
    let alias = f.root.join("avd/Alias.ini");
    fs::copy(f.root.join("avd/Pixel.ini"), alias).unwrap();
    let avds = f.paths.discover().unwrap();
    let mut opts = options("ci");
    for target in ["Pix", "pixel", "emulator-5554"] {
        let err = f.paths.start(target, &opts).unwrap_err();
        assert!(err.to_string().contains("exact name"));
    }
    opts.port = Some(5554);
    for name in ["Pixel", "Alias"] {
        let err = f.paths.start(name, &opts).unwrap_err();
        assert!(err.to_string().contains("--read-only"));
    }
    opts.read_only = true;
    let err = f.paths.start("Pixel", &opts).unwrap_err();
    assert!(err.to_string().contains("busy"));
    assert!(choose_port(&avds, Some(5554), |_| Some(())).is_err());
    assert_eq!(choose_port(&avds, None, |_| Some(())).unwrap(), 5556);
}

#[test]
fn launch_ports_are_even_and_bounded() {
    for bad in [5552, 5555, 5586, 5682] {
        assert!(choose_port(&[], Some(bad), |_| Some(())).is_err());
    }
    assert_eq!(choose_port(&[], None, |_| Some(())).unwrap(), 5554);
    let last = |p| matches!(p, 5584 | 5585 | 8569).then_some(());
    assert_eq!(choose_port(&[], None, last).unwrap(), 5584);
    assert!(choose_port(&[], None, |p| (p > 5584).then_some(())).is_err());
}

#[test]
fn busy_grpc_port_blocks_its_console_port() {
    let bind = |p| (p != 8554).then_some(());
    let err = choose_port(&[], Some(5554), bind).unwrap_err();
    assert_eq!(err.to_string(), "gRPC port 8554 is busy");
    assert_eq!(choose_port(&[], None, bind).unwrap(), 5556);
    let no_grpc = |p| (p < 8554).then_some(());
    assert!(choose_port(&[], None, no_grpc).is_err());
}

#[test]
fn refuses_a_listener_on_any_launch_port() {
    for port in [5554, 5555, 8554] {
        let _busy = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            other => other.unwrap(),
        };
        assert!(choose_port(&[], Some(5554), bind_port).is_err());
    }
}

#[test]
fn executable_must_be_confined_and_safe() {
    let f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    let exe = sdk.join("emulator/emulator");
    assert!(executable(sdk).is_err());
    let outside = f.root.join("outside");
    fs::write(&outside, "unused").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    for target in [&outside, &f.qemu] {
        symlink(target, &exe).unwrap();
        assert!(executable(sdk).is_err());
        fs::remove_file(&exe).unwrap();
    }
    fs::write(&exe, "exit 0").unwrap();
    for mode in [0o775, 0o757, 0o644] {
        fs::set_permissions(&exe, fs::Permissions::from_mode(mode)).unwrap();
        assert!(executable(sdk).is_err());
    }
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(executable(sdk).is_ok());
    assert!(spawn(sdk, &[], []).is_err()); // No implicit shell for a missing shebang.
}

fn write_launcher(sdk: &Path, script: &str) -> PathBuf {
    let exe = sdk.join("emulator/emulator");
    fs::write(&exe, script).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    exe
}

#[test]
fn refuses_group_writable_sdk_directories() {
    let f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    write_launcher(sdk, "#!/bin/sh\nexit 0\n");
    assert!(executable(sdk).is_ok());
    let dir = sdk.join("emulator");
    let host = f.qemu.parent().unwrap();
    for path in [sdk, &dir, &dir.join("qemu"), host] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
        let error = executable(sdk).unwrap_err();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn every_qemu_binary_must_be_safe() {
    let f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    write_launcher(sdk, "#!/bin/sh\nexit 0\n");
    let extra = f.qemu.with_file_name("qemu-system-test-headless");
    fs::write(&extra, "unused").unwrap();
    fs::set_permissions(&extra, fs::Permissions::from_mode(0o775)).unwrap();
    let error = executable(sdk).unwrap_err();
    assert!(error.to_string().contains("qemu-system-test-headless"));
    fs::set_permissions(&extra, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(executable(sdk).is_ok());
    fs::remove_file(&extra).unwrap();
    symlink(&f.qemu, &extra).unwrap();
    assert!(executable(sdk).is_err());
    fs::remove_file(&extra).unwrap();
    fs::rename(&f.qemu, f.qemu.with_file_name("unrelated")).unwrap();
    assert!(executable(sdk).is_err());
}

#[test]
fn loader_variables_are_platform_specific() {
    for key in ["DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH", "DYLD_OTHER"] {
        assert!(is_loader_variable("macos", key.as_bytes()));
        assert!(!is_loader_variable("linux", key.as_bytes()));
    }
    assert!(is_loader_variable("macos", b"DYLD_\xff"));
    for key in ["LD_PRELOAD", "LD_AUDIT"] {
        assert!(is_loader_variable("linux", key.as_bytes()));
        assert!(!is_loader_variable("macos", key.as_bytes()));
    }
    for key in ["DYLD", "dyld_test", "LD_PRELOAD_EXTRA", "LD_LIBRARY_PATH"] {
        assert!(!is_loader_variable("macos", key.as_bytes()));
        assert!(!is_loader_variable("linux", key.as_bytes()));
    }
}

#[test]
fn detached_launcher_inherits_only_filtered_environment() {
    let f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    let exe = write_launcher(
        sdk,
        r#"#!/usr/bin/python3
import os, sys
with open(sys.argv[0] + ".env", "wb") as output:
    for key, value in sorted(os.environb.items()):
        if key.startswith((b"DYLD_", b"LD_")) or key in (b"ANDROID_AVD_HOME", b"HOME"):
            output.write(key + b"=" + value + b"\n")
"#,
    );
    let avd_home = OsString::from_vec(b"/avd/dir=\xff".to_vec());
    let env = [
        #[cfg(target_os = "macos")]
        ("DYLD_INSERT_LIBRARIES".into(), "/unused.dylib".into()),
        #[cfg(target_os = "macos")]
        ("DYLD_LIBRARY_PATH".into(), "/unused".into()),
        #[cfg(target_os = "linux")]
        ("LD_PRELOAD".into(), "/unused.so".into()),
        #[cfg(target_os = "linux")]
        ("LD_AUDIT".into(), "/unused.so".into()),
        ("ANDROID_AVD_HOME".into(), avd_home),
        ("HOME".into(), "/home/test user".into()),
    ];
    let mut child = spawn(sdk, &[], env).unwrap();
    assert!(child.wait().unwrap().success());
    let recorded = fs::read(exe.with_extension("env")).unwrap();
    let expected = b"ANDROID_AVD_HOME=/avd/dir=\xff\nHOME=/home/test user\n";
    assert_eq!(recorded, expected);
}

#[test]
fn detached_launcher_records_exact_arguments_and_reports_early_exit() {
    let f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    let exe = write_launcher(
        sdk,
        r#"#!/usr/bin/python3
import os, sys
assert os.getsid(0) == os.getpid()
for fd in range(3):
    assert os.path.samestat(os.fstat(fd), os.stat("/dev/null"))
with open(sys.argv[0] + ".args", "w") as output:
    output.write("\n".join(sys.argv[1:]))
sys.exit(17)
"#,
    );
    let avd = phone();
    let p = profile(&avd, "macos-arm64", &options("dev")).unwrap();
    let (args, _) = arguments(&avd, p, 5554, true).unwrap();
    let mut child = spawn(sdk, &args, std::env::vars_os()).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let error = f
        .paths
        .wait_for_instance(&avd, "emulator-5554", &mut child, end)
        .unwrap_err();
    assert!(error.to_string().contains("exit status: 17"), "{error}");
    let recorded = fs::read_to_string(exe.with_extension("args")).unwrap();
    assert_eq!(recorded, args.join("\n"));
}

#[test]
fn registration_timeout_identifies_the_running_launcher() {
    let mut f = Fixture::new();
    let sdk = f.paths.sdk.as_deref().unwrap();
    write_launcher(sdk, "#!/bin/sh\nexec /bin/sleep 30\n");
    f.children.push(spawn(sdk, &[], []).unwrap());
    let child = &mut f.children[0];
    let start = Instant::now();
    let wait = Wait {
        start,
        end: start + Duration::from_millis(25),
        addr: SocketAddr::from(([127, 0, 0, 1], 5037)),
    };
    let err = f
        .paths
        .wait_for_ready(&phone(), "emulator-5556", child, &wait)
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    let message = err.to_string();
    assert!(message.contains("timed out waiting for emulator registration"));
    assert!(message.contains(&format!("emulator-5556 (launcher pid {})", child.id())));
    assert!(message.contains("may still be running"));
    assert!(message.contains("leansim android stop emulator-5556"));
    assert!(child.try_wait().unwrap().is_none());
}

#[test]
fn guest_wait_errors_include_the_verified_pid_and_preserve_the_cause() {
    let host = Some((456, Duration::from_millis(1250)));
    for (kind, cause) in [
        (io::ErrorKind::TimedOut, "timed out waiting for guest boot"),
        (io::ErrorKind::Interrupted, "context canceled"),
        (io::ErrorKind::Other, "emulator changed during boot"),
    ] {
        let err = wait_error(io::Error::new(kind, cause), "emulator-5554", 123, host);
        assert_eq!(err.kind(), kind);
        let message = err.to_string();
        assert!(message.contains(cause));
        assert!(message.contains("emulator-5554 (launcher pid 123, qemu pid 456)"));
        assert!(message.contains("leansim android stop emulator-5554"));
        assert_eq!(
            message.contains("host ready after 1.25 s, guest not booted"),
            kind == io::ErrorKind::TimedOut
        );
    }
}

#[test]
fn stop_requires_one_verified_instance_and_rechecks_it() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    f.launch_fake("one", 5556);
    let timeout = Duration::from_secs(5);
    assert!(f.paths.stop("one", timeout).is_err());
    let avds = f.paths.discover().unwrap();
    let (avd, inst) = running(&avds, "emulator-5554").unwrap();
    let mut stale = inst.clone();
    stale.start.0 += 1;
    assert!(f.paths.terminate(avd, &stale).is_err());
    let reg = f.paths.registration.join(format!("pid_{}.ini", inst.pid));
    fs::File::open(reg)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    assert!(f.paths.terminate(avd, inst).is_err());
    assert!(f.paths.stop(&inst.serial, timeout).is_err());
    // Reap the child while stop waits for its PID to disappear. Keep stdin
    // open so wait() doesn't end the fake process before SIGTERM.
    let child = &mut f.children[1];
    let (stopped, status) = std::thread::scope(|scope| {
        let stdin = child.stdin.take();
        let reaper = scope.spawn(move || child.wait().unwrap());
        let stopped = f.paths.stop("emulator-5556", timeout);
        drop(stdin);
        (stopped.unwrap(), reaper.join().unwrap())
    });
    assert_eq!(stopped.pid, f.children[1].id() as i32);
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert!(f.children[0].try_wait().unwrap().is_none());
}

#[test]
fn stop_waits_for_both_pid_checks_after_early_esrch() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    let pid = f.children[0].id() as i32;
    let mut probes = 0;
    let mut listings = 0;
    let mut probe = |target| {
        assert_eq!(target, pid);
        probes += 1;
        match probes {
            1 | 2 => Ok(()),
            3 => Err(io::Error::from_raw_os_error(libc::EPERM)),
            _ => Err(io::Error::from_raw_os_error(libc::ESRCH)),
        }
    };
    let mut listed = |target| {
        assert_eq!(target, pid);
        listings += 1;
        Ok(listings == 1)
    };
    let stopped = f
        .paths
        .stop_with("one", Duration::from_secs(5), |inst| {
            let start_time = |_| Err(io::Error::from_raw_os_error(libc::ESRCH));
            gone(inst, start_time, &mut probe, &mut listed)
        })
        .unwrap();
    assert_eq!(stopped.pid, pid);
    assert_eq!(probes, 5);
    assert_eq!(listings, 2);
    assert_eq!(f.children[0].wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test]
fn stop_returns_immediately_on_pid_reuse() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    f.paths
        .stop_with("one", Duration::ZERO, |inst| {
            gone(
                inst,
                |_| Ok((inst.start.0 + 1, inst.start.1)),
                |_| panic!("probed a reused PID"),
                |_| panic!("looked up a reused PID"),
            )
        })
        .unwrap();
}

#[test]
fn stop_timeout_leaves_the_process_alive() {
    let mut f = Fixture::new();
    f.launch_with("one", 5554, true);
    let timeout = Duration::from_millis(100);
    let error = f.paths.stop("one", timeout).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(f.children[0].try_wait().unwrap().is_none());
}
