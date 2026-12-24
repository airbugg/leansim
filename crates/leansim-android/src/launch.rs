mod directory;

pub(crate) use directory::Directory;

use crate::{Avd, Instance, Paths, Profile, adb, ini, profiles, running};
use leansim_host::{cancel, proc};
use serde::Serialize;
use std::{
    ffi::{CString, OsString},
    fs::{File, Metadata},
    io,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub struct StartOptions<'a> {
    pub profile: &'a str,
    pub read_only: bool,
    pub port: Option<u16>,
    pub wait: Option<Duration>,
    pub experimental: bool,
}

#[derive(Debug, Serialize)]
pub struct Started {
    pub avd: String,
    pub serial: String,
    pub launcher_pid: u32,
    pub display: &'static str,
    pub display_reason: Option<&'static str>,
    pub qemu_pid: Option<i32>,
    pub ready_seconds: Option<f64>,
    pub guest_ready: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct Stopped {
    pub avd: String,
    pub serial: String,
    pub pid: i32,
}

struct Wait {
    start: Instant,
    end: Instant,
    addr: SocketAddr,
}

impl Wait {
    fn new(timeout: Duration) -> io::Result<Self> {
        let start = Instant::now();
        Ok(Self {
            start,
            end: deadline(start, timeout)?,
            addr: adb::configured().map_err(io::Error::other)?,
        })
    }
}

fn wait_error(
    error: io::Error,
    serial: &str,
    launcher_pid: u32,
    host: Option<(i32, Duration)>,
) -> io::Error {
    let qemu = host
        .map(|(pid, _)| format!(", qemu pid {pid}"))
        .unwrap_or_default();
    let reason = match (error.kind(), host) {
        (io::ErrorKind::TimedOut, Some((_, elapsed))) => {
            let seconds = elapsed.as_secs_f64();
            format!("{error} (host ready after {seconds:.2} s, guest not booted)")
        }
        _ => error.to_string(),
    };
    io::Error::new(
        error.kind(),
        format!(
            "{serial} (launcher pid {launcher_pid}{qemu}): {reason}. \
             The emulator may still be running. Run `leansim android stop {serial}` to stop it."
        ),
    )
}

fn profile(avd: &Avd, host: &str, options: &StartOptions) -> io::Result<Profile> {
    let api = avd.api.ok_or_else(|| io::Error::other("unknown AVD API"))?;
    let profile = profiles(api, host)
        .map_err(io::Error::other)?
        .into_iter()
        .find(|p| p.name == options.profile)
        .ok_or_else(|| io::Error::other("unknown Android profile"))?;
    if avd.abi.as_deref() != Some(profile.abi) {
        return Err(io::Error::other("AVD must use the host's native ABI"));
    }
    if let Some(reason) = profile.unavailable {
        return Err(io::Error::other(reason));
    }
    if profile.experimental && !options.experimental {
        return Err(io::Error::other("profile requires --experimental"));
    }
    if (profile.name == "ci-atd") != ini::is_atd(&avd.config) {
        return Err(io::Error::other("ATD image and profile mismatch"));
    }
    Ok(profile)
}

fn grpc_port(port: u16) -> u16 {
    8554 + (port - 5554) / 2
}

pub(crate) fn bind_port(port: u16) -> Option<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()
}

pub(crate) fn choose_port<T>(
    avds: &[Avd],
    requested: Option<u16>,
    bind: impl Fn(u16) -> Option<T>,
) -> io::Result<u16> {
    // The launch range is narrower than the range accepted for discovery.
    let mut ports = (5554..=5584).step_by(2);
    let probe = |name: &str, port| {
        bind(port).ok_or_else(|| io::Error::other(format!("{name} port {port} is busy")))
    };
    let check = |port| {
        let serial = format!("emulator-{port}");
        let mut running = avds.iter().flat_map(|a| &a.running);
        if running.any(|i| i.serial == serial) {
            return Err(io::Error::other(format!("{serial} is busy")));
        }
        // Hold all three listeners together, then release them before exec.
        let _console = probe("console", port)?;
        let _adb = probe("adb", port + 1)?;
        let _grpc = probe("gRPC", grpc_port(port))?;
        Ok(port)
    };
    if let Some(port) = requested {
        if !ports.any(|p| p == port) {
            return Err(io::Error::other("expected an even port from 5554 to 5584"));
        }
        return check(port);
    }
    ports
        .find_map(|port| check(port).ok())
        .ok_or_else(|| io::Error::other("no free set of Android console, adb and gRPC ports"))
}

pub(crate) fn arguments(
    avd: &Avd,
    profile: Profile,
    port: u16,
    read_only: bool,
) -> io::Result<(Vec<String>, Option<&'static str>)> {
    let mut args = vec![
        "-avd".into(),
        avd.name.clone(),
        "-port".into(),
        port.to_string(),
        // With -port, the emulator only writes its registration if gRPC starts.
        "-grpc".into(),
        grpc_port(port).to_string(),
        "-grpc-use-jwt".into(),
    ];
    let reason = display_reason(avd, &profile);
    let Some(flags) = profile.flags else {
        return Err(io::Error::other("profile unavailable"));
    };
    args.extend(flags);
    if reason.is_none() {
        args.push("-skin".into());
        args.push(format!("{}x{}", profile.width, profile.height));
    }
    if read_only {
        args.push("-read-only".into());
        args.push("-no-snapshot-save".into());
    }
    Ok((args, reason))
}

pub(crate) fn display_reason(avd: &Avd, profile: &Profile) -> Option<&'static str> {
    let density = avd
        .config
        .get("hw.lcd.density")
        .and_then(|s| s.parse::<u32>().ok());
    let narrow = profile.width.min(profile.height);
    match density {
        None | Some(0) => Some("missing or invalid hw.lcd.density"),
        Some(dpi) if narrow * 160 / dpi < 320 => Some("profile would be narrower than 320 dp"),
        Some(_) => None,
    }
}

pub(super) fn qemu_host() -> io::Result<&'static str> {
    // Use the native host even under Rosetta. SDK names differ from profile names.
    match (std::env::consts::OS, profiles::host_arch()) {
        ("macos", Some("arm64")) => Ok("darwin-aarch64"),
        ("macos", Some("x86_64")) => Ok("darwin-x86_64"),
        ("linux", Some("arm64")) => Ok("linux-aarch64"),
        ("linux", Some("x86_64")) => Ok("linux-x86_64"),
        _ => Err(io::Error::other("unknown qemu host")),
    }
}

fn sdk_error(path: &Path, reason: &str) -> io::Error {
    io::Error::other(format!("unsafe SDK path {}: {reason}", path.display()))
}

fn open_sdk(path: &Path, flags: i32) -> io::Result<(File, Metadata)> {
    #[cfg(target_os = "macos")]
    let nofollow = libc::O_NOFOLLOW_ANY;
    #[cfg(target_os = "linux")]
    let nofollow = libc::O_NOFOLLOW;
    let file = File::options()
        .read(true)
        .custom_flags(flags | nofollow)
        .open(path)
        .map_err(|e| {
            let message = format!("cannot open {}: {e}", path.display());
            io::Error::new(e.kind(), message)
        })?;
    let meta = file.metadata()?;
    if meta.uid() != proc::uid() && meta.uid() != 0 {
        return Err(sdk_error(path, "owner must be the current user or root"));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(sdk_error(path, "writable by group or others"));
    }
    Ok((file, meta))
}

fn sdk_binary(path: &Path) -> io::Result<File> {
    #[cfg(target_os = "macos")]
    let flags = libc::O_NONBLOCK | libc::O_EXEC;
    #[cfg(target_os = "linux")]
    let flags = libc::O_NONBLOCK;
    let (file, meta) = open_sdk(path, flags)?;
    if !meta.is_file() || meta.mode() & 0o111 == 0 {
        return Err(sdk_error(path, "expected a regular executable"));
    }
    Ok(file)
}

fn executable(sdk: &Path) -> io::Result<(PathBuf, File)> {
    // Discovery canonicalizes the SDK. Resolving descendants here would
    // hide symlinks from the no-follow opens.
    if !sdk.is_absolute() {
        return Err(io::Error::other("expected an absolute SDK path"));
    }
    let dir = sdk.join("emulator");
    let qemu = dir.join("qemu");
    let host = qemu.join(qemu_host()?);
    for path in [sdk, &dir, &qemu, &host] {
        let (_, meta) = open_sdk(path, libc::O_DIRECTORY)?;
        if !meta.is_dir() {
            return Err(sdk_error(path, "expected a directory"));
        }
    }
    // The launcher chooses which qemu binary to exec in its place.
    let mut found = false;
    for entry in host.read_dir()? {
        cancel::check_cancelled()?;
        let entry = entry?;
        if entry.file_name().as_bytes().starts_with(b"qemu-system-") {
            sdk_binary(&entry.path())?;
            found = true;
        }
    }
    if !found {
        return Err(sdk_error(&host, "missing qemu-system-* executable"));
    }
    let path = dir.join("emulator");
    let file = sdk_binary(&path)?;
    Ok((path, file))
}

fn is_loader_variable(os: &str, key: &[u8]) -> bool {
    match os {
        "macos" => key.starts_with(b"DYLD_"),
        "linux" => matches!(key, b"LD_PRELOAD" | b"LD_AUDIT"),
        _ => false,
    }
}

fn exec_pointers(strings: &[CString]) -> Vec<*const libc::c_char> {
    let mut pointers: Vec<_> = strings.iter().map(|s| s.as_ptr()).collect();
    pointers.push(std::ptr::null());
    pointers
}

pub(crate) fn spawn(
    sdk: &Path,
    args: &[String],
    env: impl IntoIterator<Item = (OsString, OsString)>,
) -> io::Result<Child> {
    let (path, file) = executable(sdk)?;
    let mut cmd = Command::new(&path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // execvp can fall back to /bin/sh on ENOEXEC. Prepare both vectors for
    // execve here so the child doesn't need to allocate after fork.
    let args = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|s| CString::new(s.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let env = env
        .into_iter()
        .filter(|(key, _)| !is_loader_variable(std::env::consts::OS, key.as_bytes()))
        .map(|(mut key, value)| {
            key.push("=");
            key.push(value);
            CString::new(key.into_vec())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let argv = exec_pointers(&args);
    let envp = exec_pointers(&env);
    let argv_addr = argv.as_ptr() as usize;
    let envp_addr = envp.as_ptr() as usize;

    cancel::check_cancelled()?;
    let before = file.metadata()?;
    let (dev, ino) = (before.dev(), before.ino());
    let (now, check) = executable(sdk)?;
    let after = check.metadata()?;
    if now != path || (dev, ino) != (after.dev(), after.ino()) {
        return Err(io::Error::other("SDK emulator changed before launch"));
    }

    #[cfg(target_os = "macos")]
    let dev = dev as libc::dev_t;
    // SAFETY: argv, envp, their strings and the verified file live through spawn.
    // The child only calls async-signal-safe setsid, lstat and execve, reads
    // stat on success and copies thread-local errno without allocating.
    unsafe {
        cmd.pre_exec(move || {
            let argv = argv_addr as *const *const libc::c_char;
            let envp = envp_addr as *const *const libc::c_char;
            let mut stat = std::mem::MaybeUninit::uninit();
            if libc::setsid() >= 0 && libc::lstat(*argv, stat.as_mut_ptr()) == 0 {
                let stat = stat.assume_init();
                if stat.st_dev != dev || stat.st_ino != ino {
                    return Err(io::Error::from_raw_os_error(libc::ESTALE));
                }
                // On macOS execve resolves the path again. This narrows the
                // rename window but cannot close it.
                libc::execve(*argv, argv, envp);
            }
            #[cfg(target_os = "macos")]
            let errno = *libc::__error();
            #[cfg(target_os = "linux")]
            let errno = *libc::__errno_location();
            Err(io::Error::from_raw_os_error(errno))
        });
    }
    cmd.spawn()
}

pub(crate) fn deadline(start: Instant, timeout: Duration) -> io::Result<Instant> {
    start
        .checked_add(timeout)
        .ok_or_else(|| io::Error::other("timeout too large"))
}

pub(super) fn pause(end: Instant, operation: &str) -> io::Result<()> {
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for {operation}"),
        ));
    }
    cancel::pause(left.min(Duration::from_millis(250)))
}

pub fn start(name: &str, options: &StartOptions) -> io::Result<Started> {
    Paths::local()?.start(name, options)
}

pub fn stop(target: &str, timeout: Duration) -> io::Result<Stopped> {
    Paths::local()?.stop(target, timeout)
}

fn probe_pid(pid: i32) -> io::Result<()> {
    // SAFETY: the verified PID is positive and kill(pid, 0) sends no signal.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn gone(
    inst: &Instance,
    start_time: impl FnOnce(i32) -> io::Result<(u64, u64)>,
    probe: impl FnOnce(i32) -> io::Result<()>,
    listed: impl FnOnce(i32) -> io::Result<bool>,
) -> io::Result<bool> {
    // Recheck identity on every poll so we never wait for a reused PID.
    match start_time(inst.pid) {
        Ok(start) => return Ok(start != inst.start),
        Err(e) if proc::exited(&e) => {}
        Err(e) => return Err(e),
    }
    // proc_pidinfo can report ESRCH while qemu is still exiting.
    match probe(inst.pid) {
        Ok(()) => Ok(false),
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => Ok(false),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(!listed(inst.pid)?),
        Err(e) => Err(e),
    }
}

pub(crate) fn named<'a>(avds: &'a [Avd], name: &str) -> io::Result<&'a Avd> {
    avds.iter()
        .find(|a| a.name == name)
        .ok_or_else(|| io::Error::other("no AVD with that exact name"))
}

pub(crate) fn native_profile(avd: &Avd, options: &StartOptions) -> io::Result<Profile> {
    let Some(arch) = profiles::host_arch() else {
        return Err(io::Error::other("unknown host architecture"));
    };
    let host = format!("{}-{arch}", std::env::consts::OS);
    profile(avd, &host, options)
}

pub(crate) fn exited(inst: &Instance) -> io::Result<bool> {
    gone(inst, proc::start_time, probe_pid, proc::pid_listed)
}

impl Paths {
    fn start(&self, name: &str, options: &StartOptions) -> io::Result<Started> {
        let dir = Directory::lock(named(&self.discover()?, name)?)?;
        let avds = self.discover()?;
        let avd = named(&avds, name)?;
        dir.verify(avd)?;
        let profile = native_profile(avd, options)?;
        // Two pointer names can refer to the same writable AVD directory.
        let in_use = avds
            .iter()
            .any(|a| a.path == avd.path && !a.running.is_empty());
        if in_use && !options.read_only {
            return Err(io::Error::other("AVD already running, use --read-only"));
        }
        let port = choose_port(&avds, options.port, bind_port)?;
        let (args, reason) = arguments(avd, profile, port, options.read_only)?;
        let Some(sdk) = &self.sdk else {
            return Err(io::Error::other("Android SDK not found"));
        };
        let wait = options.wait.map(Wait::new).transpose()?;
        // A detached start has no guest wait or load proof. When Quick Boot
        // can run, keep the shared directory locked through host registration
        // so another launcher cannot enter immediately after exec.
        let register = wait.is_none() && dir.default_boot().is_ok();
        let mut child = spawn(sdk, &args, std::env::vars_os())?;
        let mut result = Started {
            avd: name.into(),
            serial: format!("emulator-{port}"),
            launcher_pid: child.id(),
            display: if reason.is_some() { "avd" } else { "profile" },
            display_reason: reason,
            qemu_pid: None,
            ready_seconds: None,
            guest_ready: None,
        };
        if let Some(wait) = wait {
            let (pid, guest) = self.wait_for_ready(avd, &result.serial, &mut child, &wait)?;
            result.qemu_pid = Some(pid);
            result.guest_ready = guest;
            result.ready_seconds = Some(wait.start.elapsed().as_secs_f64());
        } else if register {
            let end = Instant::now() + Duration::from_secs(120);
            let pid = result.launcher_pid;
            self.wait_for_instance(avd, &result.serial, &mut child, end)
                .map_err(|e| wait_error(e, &result.serial, pid, None))?;
        }
        Ok(result)
    }

    fn wait_for_ready(
        &self,
        avd: &Avd,
        serial: &str,
        child: &mut Child,
        wait: &Wait,
    ) -> io::Result<(i32, Option<bool>)> {
        let launcher_pid = child.id();
        let inst = self
            .wait_for_instance(avd, serial, child, wait.end)
            .map_err(|e| wait_error(e, serial, launcher_pid, None))?;
        let host = (inst.pid, wait.start.elapsed());
        let guest = adb::wait_for_boot(
            wait.addr,
            &inst.serial,
            wait.end,
            |addr, left| TcpStream::connect_timeout(&addr, left),
            || self.current(avd, &inst),
        )
        .map_err(|e| wait_error(e, serial, launcher_pid, Some(host)))?;
        Ok((inst.pid, guest))
    }

    pub(crate) fn wait_for_instance(
        &self,
        avd: &Avd,
        serial: &str,
        child: &mut Child,
        end: Instant,
    ) -> io::Result<Instance> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Err(io::Error::other(format!(
                    "emulator launcher exited before registration ({status})"
                )));
            }
            if let Some(instance) = self
                .discover()?
                .into_iter()
                .filter(|a| a.name == avd.name && a.path == avd.path)
                .flat_map(|a| a.running)
                .find(|i| i.serial == serial && i.pid as u32 == child.id())
            {
                return Ok(instance);
            }
            pause(end, "emulator registration")?;
        }
    }

    fn terminate(&self, avd: &Avd, inst: &Instance) -> io::Result<()> {
        cancel::check_cancelled()?;
        if !self.current(avd, inst) {
            return Err(io::Error::other("emulator changed before stop"));
        }
        // SAFETY: current reopens the registration for a positive PID and
        // rechecks the executable, both listeners and the process start time.
        if unsafe { libc::kill(inst.pid, libc::SIGTERM) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn stop(&self, target: &str, timeout: Duration) -> io::Result<Stopped> {
        self.stop_with(target, timeout, exited)
    }

    fn stop_with(
        &self,
        target: &str,
        timeout: Duration,
        gone: impl FnMut(&Instance) -> io::Result<bool>,
    ) -> io::Result<Stopped> {
        let avds = self.discover()?;
        let (avd, inst) = running(&avds, target)?;
        let _lock = Directory::lock(avd)?;
        self.stop_instance(avd, inst, timeout, gone)
    }

    pub(crate) fn stop_instance(
        &self,
        avd: &Avd,
        inst: &Instance,
        timeout: Duration,
        mut gone: impl FnMut(&Instance) -> io::Result<bool>,
    ) -> io::Result<Stopped> {
        let end = deadline(Instant::now(), timeout)?;
        self.terminate(avd, inst)?;
        while !gone(inst)? {
            pause(end, "emulator exit")?;
        }
        Ok(Stopped {
            avd: avd.name.clone(),
            serial: inst.serial.clone(),
            pid: inst.pid,
        })
    }
}

#[cfg(test)]
mod tests;
