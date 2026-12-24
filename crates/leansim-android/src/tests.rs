pub(super) mod slimming;

use super::*;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Child, Command},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) paths: Paths,
    pub(super) qemu: PathBuf,
    pub(super) children: Vec<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        fs::remove_dir_all(&self.root).unwrap();
    }
}

impl Fixture {
    pub(super) fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "leansim-android-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let sdk = root.join("sdk");
        let host = sdk.join("emulator/qemu").join(launch::qemu_host().unwrap());
        let paths = Paths {
            sdk: Some(sdk.clone()),
            roots: vec![root.join("avd"), root.join("fallback")],
            registration: root.join("running"),
            sockets: Default::default(),
        };
        for path in [
            &paths.roots[0],
            &paths.roots[1],
            &paths.registration,
            &host,
            &sdk.join("platform-tools"),
        ] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        fs::write(
            sdk.join("emulator/source.properties"),
            "Pkg.Revision=37.3.10",
        )
        .unwrap();
        let qemu = host.join("qemu-system-test");
        fs::copy(std::env::current_exe().unwrap(), &qemu).unwrap();
        fs::set_permissions(&qemu, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            root,
            paths,
            qemu,
            children: vec![],
        }
    }

    pub(super) fn launch_fake(&mut self, name: &str, port: u16) -> PathBuf {
        self.launch_with(name, port, false)
    }

    pub(super) fn launch_with(&mut self, name: &str, port: u16, ignore_term: bool) -> PathBuf {
        let dir = self.root.join(format!("{name}.avd"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            self.root.join(format!("avd/{name}.ini")),
            format!("path = {}\ntarget=android-34", dir.display()),
        )
        .unwrap();
        fs::write(
            dir.join("config.ini"),
            "hw.device.name=pixel_7\nhw.gpu.mode=host\nabi.type=arm64-v8a\nhw.ramSize=2G",
        )
        .unwrap();
        let mut cmd = Command::new(&self.qemu);
        if ignore_term {
            use std::os::unix::process::CommandExt;
            // SAFETY: set only the child's signal disposition before exec.
            unsafe {
                cmd.pre_exec(|| {
                    libc::signal(libc::SIGTERM, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        let child = cmd
            .args(["--exact", "tests::fake_qemu", "--ignored"])
            .env("LEANSIM_TEST_STANDIN", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        self.children.push(child);
        self.paths.sockets.insert(
            pid as i32,
            [port, port + 1]
                .map(|p| SocketAddr::from(([127, 0, 0, 1], p)))
                .to_vec(),
        );
        let reg = self.paths.registration.join(format!("pid_{pid}.ini"));
        fs::write(&reg,format!("avd.id={name}\navd.dir={}\nport.serial={port}\nport.adb={}\nemulator.version=37.3.10.0\ngrpc.token=ignored\ncmdline=ignored",dir.display(),port+1)).unwrap();
        fs::set_permissions(&reg, fs::Permissions::from_mode(0o600)).unwrap();
        dir
    }
}

#[test]
fn diagnosis_and_stale_metadata() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("one", 5554);
    let hw = dir.join("hardware-qemu.ini");
    fs::write(&hw, "hw.gpu.mode = lavapipe\nhw.ramSize=2560").unwrap();
    fs::create_dir_all(dir.join("snapshots/old")).unwrap();
    fs::write(dir.join("snapshots/old/hardware.ini"), "hw.ramSize=1536").unwrap();
    let d = f.paths.doctor(Some("one")).unwrap();
    assert_eq!(d.emulator_version.as_deref(), Some("37.3.10"));
    let a = &d.devices[0];
    assert_eq!(a.engine, None);
    assert_eq!(a.configured_ram_mib, Some(2048));
    assert_eq!(a.below_floor, Some(false));
    assert_eq!(a.below_floor_source, Some("hardware-qemu.ini"));
    assert_eq!(a.software_fallback, Some(true));
    assert_eq!(a.snapshots[0].mismatches, ["hw.ramSize"]);
    fs::write(&hw, "hw.gpu.mode=host\nhw.gpu.enabled=false").unwrap();
    let disabled = f.paths.doctor(None).unwrap();
    assert_eq!(
        disabled.devices[0].recorded_gpu.as_deref(),
        Some("disabled")
    );
    assert_eq!(disabled.devices[0].software_fallback, None);
    fs::File::open(hw)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    let d = f.paths.doctor(Some("emulator-5554")).unwrap();
    assert_eq!(d.devices[0].recorded_gpu, None);
    assert_eq!(d.devices[0].below_floor, Some(true));
    assert_eq!(d.devices[0].below_floor_source, Some("config.ini"));
}

#[test]
fn malformed_ini_shadowing_and_duplicate_registration() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("one", 5554);
    fs::write(
        f.root.join("avd/bad.ini"),
        format!("path={}\npath=/other", dir.display()),
    )
    .unwrap();
    fs::write(f.root.join("avd/huge.ini"), vec![b'x'; 200000]).unwrap();
    fs::write(f.root.join("avd/empty.ini"), [0xff, 0]).unwrap();
    let other = f.launch_fake("two", 5554);
    fs::write(
        f.root.join("fallback/one.ini"),
        format!("path={}", other.display()),
    )
    .unwrap();
    let list = f.paths.discover().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].path, dir);
    assert!(list.iter().all(|a| a.running.is_empty()));
}

#[test]
fn only_loopback_and_socket_precedence() {
    use adb::endpoint;
    assert_eq!(
        endpoint(Some(""), Some(""), Some("")).unwrap().to_string(),
        "127.0.0.1:5037"
    );
    assert_eq!(
        endpoint(Some("tcp:127.0.0.1:4321"), Some("10.0.0.1"), Some("42"))
            .unwrap()
            .port(),
        4321
    );
    assert_eq!(
        endpoint(None, Some("::1"), Some("4321"))
            .unwrap()
            .to_string(),
        "[::1]:4321"
    );
    assert!(endpoint(None, Some("example.org"), None).is_err());
    for s in [
        "tcp:10.0.0.1:5037",
        "localfilesystem:/x",
        "tcp:0",
        "tcp:localhost:65536",
    ] {
        assert!(endpoint(Some(s), None, None).is_err());
    }
}

#[test]
fn profile_policy() {
    let p = profiles(34, "macos-arm64").unwrap();
    assert_eq!(p.len(), 4);
    assert_eq!(
        p[1].flags.as_ref().unwrap().join(" "),
        "-gpu host -memory 2560 -cores 2 -no-audio -camera-front none -camera-back none -no-boot-anim -no-window"
    );
    assert_eq!(p[2].slimming, "none");
    assert_eq!(p[2].images, ["aosp_atd", "google_atd"]);
    assert_eq!(
        profiles(34, "macos-aarch64").unwrap()[0].host,
        "macos-arm64"
    );
    assert!(
        p[3].experimental
            && p[3]
                .flags
                .as_ref()
                .unwrap()
                .contains(&"-lowram".to_string())
    );
    let p = profiles(37, "linux-x86_64").unwrap();
    assert_eq!(
        &p[1].flags.as_ref().unwrap()[..4],
        ["-gpu", "software", "-memory", "4096"]
    );
    assert!(p[3].flags.is_none());
}

#[test]
#[ignore = "subprocess for isolated SDK fixtures"]
fn fake_qemu() {
    if std::env::var_os("LEANSIM_TEST_STANDIN").is_some() {
        let _ = io::stdin().read_exact(&mut [0]);
    }
}

#[test]
fn stale_or_unrelated_registrations_cannot_select_a_device() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    let pid = f.children[0].id();
    let reg = f.paths.registration.join(format!("pid_{pid}.ini"));
    fs::copy(
        &reg,
        f.paths
            .registration
            .join(format!("pid_{}.ini", std::process::id())),
    )
    .unwrap();
    fs::File::open(&reg)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    assert!(f.paths.discover().unwrap()[0].running.is_empty());
}

#[test]
fn registration_keeps_only_selected_fields() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    let pid = f.children[0].id();
    let path = f.paths.registration.join(format!("pid_{pid}.ini"));
    let (reg, _) = ini::read(&path, &["avd.id", "port.serial"], true).unwrap();
    assert_eq!(reg.len(), 2);
    assert_eq!(reg["avd.id"], "one");
    assert_eq!(reg["port.serial"], "5554");
}

use std::os::unix::net::UnixStream;
impl adb::Stream for UnixStream {
    fn nonblocking(&self) -> io::Result<()> {
        self.set_nonblocking(true)
    }
}

const DEVICES: &str = "PHONE123 device usb:1 transport_id:1\nemulator-5554 device transport_id:2\nemulator-5556 device transport_id:3\n";
const MEMORY: &str =
    "Total RAM: 2,500,000K (normal)\r\n Free RAM: 111K\n Used RAM: 222K\n Lost RAM: -45,120K\n";

#[derive(Clone, Copy)]
enum Scenario {
    Good,
    Boot(&'static str),
    Dead,
    Rebound,
    BeforeChange,
    Usb,
    Huge,
    Rejected,
    MissingId,
    Duplicate,
    EarlyClose,
    BadVersion,
}

fn request(stream: &mut impl Read, expected: &str) {
    let frame = format!("{:04x}{expected}", expected.len());
    let mut buf = vec![0; frame.len()];
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(buf, frame.as_bytes());
}

fn handshake<S: Read + Write>(mut accept: impl FnMut() -> S, scenario: Scenario) -> Option<S> {
    let reply = |mut stream: S, service: &str, body: &str| {
        request(&mut stream, service);
        write!(stream, "OKAY{:04x}{body}", body.len()).unwrap();
    };
    if matches!(scenario, Scenario::BadVersion) {
        reply(accept(), "host:version", "oops");
        return None;
    }
    reply(accept(), "host:version", "0001");
    let devices = match scenario {
        Scenario::Dead => return None,
        Scenario::Usb => "emulator-5556 device usb:9 transport_id:3",
        Scenario::MissingId => "emulator-5556 device",
        Scenario::Duplicate => {
            "emulator-5556 device transport_id:3\nemulator-5556 device transport_id:4"
        }
        _ => DEVICES,
    };
    reply(accept(), "host:devices-l", devices);
    if devices != DEVICES {
        return None;
    }
    let mut stream = accept();
    request(&mut stream, "host:transport-id:3");
    if matches!(scenario, Scenario::Rejected) {
        stream.write_all(b"FAIL0004nope").unwrap();
        return None;
    }
    if matches!(scenario, Scenario::EarlyClose) {
        stream.write_all(b"OK").unwrap();
        return None;
    }
    stream.write_all(b"OKAY").unwrap();
    if matches!(scenario, Scenario::Rebound) {
        reply(
            accept(),
            "host:devices-l",
            "emulator-5556 device transport_id:4",
        );
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        return None;
    }
    reply(accept(), "host:devices-l", DEVICES);
    if matches!(scenario, Scenario::BeforeChange) {
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        return None;
    }
    Some(stream)
}

fn serve<S: Read + Write>(accept: impl FnMut() -> S, scenario: Scenario) {
    let Some(mut stream) = handshake(accept, scenario) else {
        return;
    };
    if let Scenario::Boot(value) = scenario {
        request(&mut stream, "shell:getprop sys.boot_completed");
        writeln!(stream, "OKAY{value}").unwrap();
        return;
    }
    request(&mut stream, "shell:dumpsys meminfo");
    stream.write_all(b"OKAY").unwrap();
    if matches!(scenario, Scenario::Huge) {
        let _ = stream.write_all(&vec![b'x'; 4 * 1024 * 1024 + 1]);
    } else {
        stream.write_all(MEMORY.as_bytes()).unwrap();
    }
}

fn local_pair<T>(
    scenario: Scenario,
    run: impl FnOnce(&mut dyn FnMut(SocketAddr, Duration) -> io::Result<UnixStream>) -> T,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel::<UnixStream>();
    let server = thread::spawn(move || {
        let accept = || {
            let stream = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
        };
        if matches!(scenario, Scenario::Boot(_)) {
            serve(accept, Scenario::Boot("0"));
        }
        serve(accept, scenario)
    });
    let mut count = 0;
    let result = run(&mut |_, _| {
        count += 1;
        if count > 1 && matches!(scenario, Scenario::Dead) {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        let (client, stream) = UnixStream::pair()?;
        tx.send(stream)
            .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))?;
        Ok(client)
    });

    drop(tx);
    server.join().unwrap();
    result
}

#[test]
fn wait_polls_boot_on_the_verified_transport_or_reports_host_only() {
    let mut f = Fixture::new();
    f.launch_fake("two", 5556);
    let avds = f.paths.discover().unwrap();
    let (avd, inst) = running(&avds, "two").unwrap();
    let addr = "127.0.0.1:55555".parse().unwrap();
    let current = || f.paths.current(avd, inst);
    let end = Instant::now() + Duration::from_secs(10);
    let ready = local_pair(Scenario::Boot("1"), |connect| {
        adb::wait_for_boot(addr, &inst.serial, end, connect, current)
    });
    assert_eq!(ready.unwrap(), Some(true));
    let absent = adb::wait_for_boot(
        addr,
        &inst.serial,
        end,
        |_, _| -> io::Result<UnixStream> { Err(io::ErrorKind::ConnectionRefused.into()) },
        current,
    );
    assert_eq!(absent.unwrap(), None);
}

impl Fixture {
    fn sample(&self, scenario: Scenario) -> Measurement {
        let addr = SocketAddr::from(([127, 0, 0, 1], 55555));
        local_pair(scenario, |connect| {
            self.paths
                .measure("emulator-5556", Ok(addr), connect)
                .unwrap()
        })
    }
}

#[test]
fn transport_id_and_two_emulators_with_phone() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    f.launch_fake("two", 5556);
    assert!(
        f.paths
            .measure(
                "PHONE123",
                Err("offline"),
                |_, _| -> io::Result<UnixStream> { panic!() }
            )
            .is_err()
    );
    let m = f.sample(Scenario::Good);
    assert_eq!(m.adb_server_version, Some(1));
    assert_eq!(m.pid, f.children[1].id() as i32);
    assert_eq!(m.avd, "two");
    assert!(m.phys_footprint > 0 && m.cpu_seconds >= 0.0 && m.elapsed_seconds >= 0.0);
    let g = m.guest.unwrap();
    assert_eq!(
        (g.total_kib, g.free_kib, g.used_kib, g.lost_kib),
        (2500000, Some(111), Some(222), Some(-45120))
    );
}

#[test]
fn measures_over_tcp() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let mut f = Fixture::new();
    f.launch_fake("two", 5556);
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let start = Instant::now();
        serve(
            || loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Darwin inherits nonblocking mode from the listener.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        break stream;
                    }
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(10) =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("{e}"),
                }
            },
            Scenario::Good,
        )
    });
    let m = f
        .paths
        .measure("two", Ok(addr), |a, d| {
            std::net::TcpStream::connect_timeout(&a, d)
        })
        .unwrap();
    server.join().unwrap();
    assert_eq!(m.guest.unwrap().lost_kib, Some(-45120));
}

#[test]
fn no_server_death_replacement_and_invalid_transports_keep_host_only() {
    let mut f = Fixture::new();
    f.launch_fake("two", 5556);
    let m = f
        .paths
        .measure(
            "two",
            Ok("127.0.0.1:55555".parse().unwrap()),
            |_, _| -> io::Result<UnixStream> { Err(io::ErrorKind::ConnectionRefused.into()) },
        )
        .unwrap();
    assert!(m.adb_skipped.unwrap().contains("no responsive"));
    assert_eq!(m.adb_server_version, None);
    for (scenario, reason) in [
        (Scenario::Dead, "no responsive"),
        (Scenario::BadVersion, "invalid"),
        (Scenario::Rebound, "changed"),
        (Scenario::Usb, "USB"),
        (Scenario::MissingId, "transport"),
        (Scenario::Duplicate, "transport"),
        (Scenario::Rejected, "rejected"),
        (Scenario::EarlyClose, "closed early"),
        (Scenario::Huge, "limit exceeded"),
    ] {
        let m = f.sample(scenario);
        assert!(
            m.adb_skipped.unwrap().contains(reason),
            "{:?}",
            m.adb_skipped
        );
        assert!(m.phys_footprint > 0 && m.guest.is_none());
    }
}

#[test]
fn both_ipv4_listeners_must_belong_to_this_pid() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    let pid = f.children[0].id() as i32;
    for pair in [
        vec!["127.0.0.1:5554"],
        vec!["127.0.0.1:5555"],
        vec!["127.0.0.1:5554", "[::1]:5555"],
        vec!["127.0.0.1:5556", "127.0.0.1:5557"],
    ] {
        f.paths
            .sockets
            .insert(pid, pair.into_iter().map(|s| s.parse().unwrap()).collect());
        assert!(f.paths.discover().unwrap()[0].running.is_empty());
    }
}

#[test]
fn registration_directory_and_canonical_names() {
    let mut f = Fixture::new();
    f.launch_fake("one", 5554);
    let pid = f.children[0].id();
    let reg = &f.paths.registration;
    for alias in [format!("pid_0{pid}.ini"), format!("pid_+{pid}.ini")] {
        fs::copy(reg.join(format!("pid_{pid}.ini")), reg.join(alias)).unwrap();
    }
    assert_eq!(f.paths.discover().unwrap()[0].running.len(), 1);
    fs::set_permissions(reg, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(f.paths.discover().unwrap()[0].running.is_empty());
    fs::set_permissions(reg, fs::Permissions::from_mode(0o700)).unwrap();
    let moved = f.root.join("moved");
    fs::rename(reg, &moved).unwrap();
    assert!(f.paths.discover().unwrap()[0].running.is_empty());
    std::os::unix::fs::symlink(&moved, reg).unwrap();
    assert!(f.paths.discover().unwrap()[0].running.is_empty());
}

#[test]
fn roots_use_account_home_and_preserve_precedence() {
    let f = Fixture::new();
    let paths = Paths::from_home(&f.root, |k| match k {
        "ANDROID_AVD_HOME" => Some(f.root.join("custom").into()),
        "ANDROID_USER_HOME" => Some(f.root.join("user").into()),
        "HOME" => panic!("inherited HOME"),
        _ => None,
    });
    assert_eq!(
        paths.roots,
        ["custom", "user/avd", ".android/avd"].map(|s| f.root.join(s))
    );
    for (i, root) in paths.roots.iter().enumerate() {
        for name in &["first", "second", "third"][..=i] {
            let dir = root.join(format!("{name}.avd"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                root.join(format!("{name}.ini")),
                format!("path={}\ntarget=android-{}", dir.display(), 34 + i),
            )
            .unwrap();
            fs::write(dir.join("config.ini"), "hw.device.name=pixel_7").unwrap();
        }
    }
    assert_eq!(
        paths
            .discover()
            .unwrap()
            .iter()
            .map(|a| a.api.unwrap())
            .collect::<Vec<_>>(),
        [34, 35, 36]
    );
}

#[test]
fn gpu_modes_describe_only_startup_evidence() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("one", 5554);
    for (configured, recorded, expected) in [
        ("", "swangle_indirect", Some(true)),
        ("hw.gpu.mode=host", "guest", Some(true)),
        ("hw.gpu.mode=auto", "swiftshader_indirect", Some(true)),
        ("hw.gpu.mode=software", "lavapipe", Some(false)),
        ("hw.gpu.mode=host", "host", None),
        ("hw.gpu.mode=host", "angle_indirect", None),
        ("hw.gpu.mode=auto", "metal", None),
        ("hw.gpu.mode=auto", "off", None),
        ("hw.gpu.mode=host", "mystery", None),
        ("hw.gpu.enabled=no\nhw.gpu.mode=host", "software", None),
    ] {
        fs::write(dir.join("config.ini"), configured).unwrap();
        fs::write(
            dir.join("hardware-qemu.ini"),
            format!("hw.gpu.enabled=yes\nhw.gpu.mode={recorded}"),
        )
        .unwrap();
        let d = f.paths.doctor(None).unwrap();
        let a = &d.devices[0];
        assert_eq!(a.recorded_gpu.as_deref(), Some(recorded));
        assert_eq!(a.software_fallback, expected);
        if configured.is_empty() {
            assert_eq!(a.configured_gpu.as_deref(), Some("auto"));
        }
        if configured.starts_with("hw.gpu.enabled=no") {
            assert_eq!(a.configured_gpu.as_deref(), Some("disabled"));
        }
    }
}

#[test]
fn ram_units_api_targets_and_phone_evidence() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("one", 5554);
    fs::write(
        f.root.join("avd/one.ini"),
        format!("path={}", dir.display()),
    )
    .unwrap();
    for (raw, expected) in [
        ("2048 MB", Some(2048)),
        ("2048M", Some(2048)),
        ("2gb", Some(2048)),
        ("4 G", Some(4096)),
        ("1.5 GiB", Some(1536)),
        ("512MiB", Some(512)),
        ("128MMM", None),
        ("0", None),
        ("4294967296G", None),
    ] {
        fs::write(dir.join("config.ini"),format!("hw.device.name=pixel_7\nimage.sysdir.1=system-images/android-36.1/google_apis/arm64-v8a/\nhw.ramSize={raw}")).unwrap();
        let d = f.paths.doctor(None).unwrap();
        assert_eq!(d.devices[0].api, Some(36));
        assert_eq!(d.devices[0].configured_ram_mib, expected);
        assert_eq!(d.devices[0].below_floor, expected.map(|n| n < 2560));
    }
    for kind in [
        "tag.id=android-wear",
        "tag.id=android-tv",
        "tag.id=android-automotive",
        "hw.device.name=pixel_tablet",
        "hw.device.name=pixel_fold",
        "tag.id=google_apis",
    ] {
        fs::write(
            dir.join("config.ini"),
            format!("{kind}\nhw.ramSize=512MB\nimage.sysdir.1=system-images/android-34-ext12/"),
        )
        .unwrap();
        let d = f.paths.doctor(None).unwrap();
        assert_eq!(d.devices[0].api, Some(34));
        assert_eq!(d.devices[0].floor_mib, None);
        assert_eq!(d.devices[0].below_floor_source, None);
    }
}

#[test]
fn snapshots_separate_unreadable_metadata_from_hardware_differences() {
    let mut f = Fixture::new();
    let dir = f.launch_fake("one", 5554);
    fs::write(
        dir.join("config.ini"),
        "image.sysdir.1=system-images/android-34/x/../arm64/\nhw.ramSize=2 GB",
    )
    .unwrap();
    let root = dir.join("snapshots");
    for name in ["absent", "corrupt", "match", "old"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    fs::write(root.join("corrupt/hardware.ini"), [0xff, 0]).unwrap();
    for (name, api) in [("match", 34), ("old", 33)] {
        fs::write(root.join(name).join("hardware.ini"),format!("hw.ramSize=2048MB\ndisk.systemPartition.initPath={}/system-images/android-{api}/arm64//system.img",f.root.join("sdk").display())).unwrap();
    }
    let d = f.paths.doctor(None).unwrap();
    let s = &d.devices[0].snapshots;
    assert!(s[0].metadata_unreadable && s[1].metadata_unreadable);
    assert!(!s[2].metadata_unreadable && s[2].mismatches.is_empty());
    assert_eq!(s[3].mismatches, ["disk.systemPartition.initPath"]);
}

#[test]
fn interruption_during_measurement_returns_no_partial_result() {
    const CHILD: &str = "LEANSIM_TEST_ANDROID_INTERRUPT";
    if std::env::var_os(CHILD).is_none() {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::interruption_during_measurement_returns_no_partial_result",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success());
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }
    let mut f = Fixture::new();
    f.launch_fake("two", 5556);
    leansim_host::cancel::install_signal_handlers().unwrap();
    let result = f.paths.measure(
        "two",
        Ok("127.0.0.1:55555".parse().unwrap()),
        |_, _| -> io::Result<UnixStream> {
            // SAFETY: this isolated test process handles its own interrupt.
            unsafe {
                libc::raise(libc::SIGINT);
            }
            Err(io::ErrorKind::Interrupted.into())
        },
    );
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
}

#[test]
fn identity_changes_prevent_or_discard_guest_reads() {
    for (stage, scenario) in [(1, Scenario::BeforeChange), (2, Scenario::Good)] {
        let mut f = Fixture::new();
        f.launch_fake("two", 5556);
        let avds = f.paths.discover().unwrap();
        let avd = &avds[0];
        let instance = &avd.running[0];
        let mut check = 0;
        let result = local_pair(scenario, |connect| {
            adb::guest(
                "127.0.0.1:55555".parse().unwrap(),
                &instance.serial,
                &mut None,
                connect,
                || {
                    check += 1;
                    if check == stage {
                        if stage == 1 {
                            fs::write(
                                f.paths
                                    .registration
                                    .join(format!("pid_{}.ini", instance.pid)),
                                "port.serial=5554",
                            )
                            .unwrap();
                        } else {
                            f.children[0].kill().unwrap();
                            f.children[0].wait().unwrap();
                        }
                    }
                    f.paths.current(avd, instance)
                },
            )
        });
        assert_eq!(check, stage);
        assert!(result.unwrap_err().contains("emulator changed"));
    }
}

#[test]
fn only_expected_version_decorations_are_retained() {
    for (value, expected) in [
        ("36.0.0-rc1", Some("36.0.0-rc1")),
        ("35.3.11.0 (build_id 1234)", Some("35.3.11.0")),
        ("36.1.0 (other data)", None),
    ] {
        let ini = ini::Ini::from([("v".into(), value.into())]);
        assert_eq!(ini::version(&ini, "v").as_deref(), expected);
    }
}

#[test]
fn guest_requires_loopback_and_emulator_serial_before_connect() {
    for (addr, serial) in [
        ("127.0.0.1:55555", "PHONE123"),
        ("10.0.0.1:55555", "emulator-5554"),
    ] {
        let r = adb::guest(
            addr.parse().unwrap(),
            serial,
            &mut None,
            |_, _| -> io::Result<UnixStream> { panic!("unexpected connect") },
            || true,
        );
        assert!(r.is_err());
    }
}
