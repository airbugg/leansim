use crate::ini::{self, Ini};
use leansim_host::{cancel, proc};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    env, fs, io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[cfg(any(test, target_os = "macos"))]
use std::net::{Ipv4Addr, SocketAddr};

pub(crate) struct Paths {
    pub sdk: Option<PathBuf>,
    pub roots: Vec<PathBuf>,
    pub registration: PathBuf,
    #[cfg(test)]
    pub sockets: std::collections::HashMap<i32, Vec<SocketAddr>>,
}

impl Paths {
    pub fn local() -> io::Result<Self> {
        // No live operations without process and listener verification.
        if cfg!(target_os = "linux") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let home = leansim_host::account_home()
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("home directory unavailable"))?;
        Ok(Self::from_home(&home, |name| env::var_os(name)))
    }

    pub(crate) fn from_home(home: &Path, get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let var = |name: &str| get(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let sdk = var("ANDROID_HOME")
            .or_else(|| var("ANDROID_SDK_ROOT"))
            .unwrap_or_else(|| home.join("Library/Android/sdk"));
        Self {
            sdk: sdk.canonicalize().ok().filter(|p| p.is_dir()),
            roots: [
                var("ANDROID_AVD_HOME"),
                var("ANDROID_USER_HOME").map(|p| p.join("avd")),
                Some(home.join(".android/avd")),
            ]
            .into_iter()
            .flatten()
            .collect(),
            registration: home.join("Library/Caches/TemporaryItems/avd/running"),
            #[cfg(test)]
            sockets: Default::default(),
        }
    }
}

#[derive(Serialize)]
pub struct Avd {
    pub name: String,
    pub path: PathBuf,
    pub api: Option<u32>,
    pub abi: Option<String>,
    pub running: Vec<Instance>,
    #[serde(skip)]
    pub(crate) config: Ini,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Instance {
    pub pid: i32,
    pub serial: String,
    pub version: Option<String>,
    pub build: Option<String>,
    pub engine: Option<String>,
    #[serde(skip)]
    pub(crate) non_classic: bool,
    #[serde(skip)]
    pub(crate) start: (u64, u64),
    #[serde(skip)]
    pub(crate) exe: PathBuf,
    #[serde(skip)]
    registration: (u64, u64, i64, i64),
}

pub(crate) const HARDWARE: &[&str] = &[
    "hw.cpu.arch",
    "hw.cpu.ncore",
    "hw.gpu.enabled",
    "hw.gpu.mode",
    "hw.ramSize",
    "hw.lcd.width",
    "hw.lcd.height",
    "hw.lcd.density",
    "disk.systemPartition.initPath",
];
const CONFIG: &[&str] = &[
    "abi.type",
    "hw.device.name",
    "hw.device.type",
    "hw.formFactor",
    "tag.id",
    "tag.ids",
    "disk.systemPartition.initPath",
    "image.sysdir.1",
    "hw.cpu.arch",
    "hw.cpu.ncore",
    "hw.gpu.enabled",
    "hw.gpu.mode",
    "hw.ramSize",
    "hw.lcd.width",
    "hw.lcd.height",
    "hw.lcd.density",
];

fn api(value: &str) -> Option<u32> {
    let raw = value.strip_prefix("android-")?;
    let number = |s: &str| {
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    if let Some((major, minor)) = raw.split_once("-ext").or_else(|| raw.split_once('.')) {
        number(minor)?;
        return number(major);
    }
    number(raw)
}

fn avd(path: &Path) -> Option<Avd> {
    if path.extension()? != "ini" {
        return None;
    }
    let name = path.file_stem()?.to_str()?;
    if !ini::valid_name(name) {
        return None;
    }
    let (pointer, _) = ini::read(path, &["path", "path.rel", "target"], false)?;
    let dir = if let Some(dir) = pointer.get("path") {
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return None;
        }
        dir
    } else {
        let rel = Path::new(pointer.get("path.rel")?);
        if !rel.starts_with("avd") || rel.components().count() != 2 {
            return None;
        }
        path.parent()?.join(rel.file_name()?)
    };
    let path = dir.canonicalize().ok()?;
    if path.extension()? != "avd" || !path.is_dir() {
        return None;
    }
    let (config, _) = ini::read(&path.join("config.ini"), CONFIG, false)?;
    let target = pointer.get("target").and_then(|v| api(v));
    let image = config
        .get("image.sysdir.1")
        .and_then(|v| v.split('/').find_map(api));
    Some(Avd {
        name: name.into(),
        path,
        api: match (target, image) {
            (Some(a), Some(b)) if a != b => None,
            _ => image.or(target),
        },
        abi: ini::text(&config, "abi.type"),
        config,
        running: vec![],
    })
}

fn qemu(sdk: &Path, pid: i32) -> Option<((u64, u64), PathBuf)> {
    let start = proc::start_time(pid).ok()?;
    #[cfg(target_os = "macos")]
    let mut buf = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    #[cfg(target_os = "linux")]
    let mut buf = [0; 4096];
    let exe = Path::new(std::ffi::OsStr::from_bytes(proc::path(pid, &mut buf).ok()?));
    let rel = exe.strip_prefix(sdk.join("emulator/qemu")).ok()?;
    let name = rel.file_name()?.to_str()?.strip_prefix("qemu-system-")?;
    if !ini::valid_name(name) {
        return None;
    }
    Some((start, exe.to_owned()))
}

impl Paths {
    fn registration_dir(&self) -> Option<fs::File> {
        #[cfg(target_os = "macos")]
        let nofollow = libc::O_NOFOLLOW_ANY;
        #[cfg(target_os = "linux")]
        let nofollow = libc::O_NOFOLLOW;
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | nofollow)
            .open(&self.registration)
            .ok()?;
        let meta = dir.metadata().ok()?;
        (meta.uid() == proc::uid() && meta.mode() & 0o022 == 0).then_some(dir)
    }

    fn owns_ports(&self, pid: i32, console: u16) -> bool {
        #[cfg(test)]
        if let Some(sockets) = self.sockets.get(&pid) {
            return owns_pair(sockets, console);
        }
        #[cfg(target_os = "macos")]
        {
            leansim_host::listeners::tcp(pid).is_ok_and(|s| owns_pair(&s, console))
        }
        #[cfg(target_os = "linux")]
        {
            let _ = (pid, console);
            false
        }
    }

    fn registered(&self, dir: &fs::File, pid: i32) -> Option<(PathBuf, String, Instance)> {
        if pid <= 0 {
            return None;
        }
        let sdk = self.sdk.as_ref()?;
        // Generate only canonical basenames from the UID-filtered live PID list.
        let name = std::ffi::CString::new(format!("pid_{pid}.ini")).ok()?;
        // SAFETY: the pinned directory lives across openat, name is one C component.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: openat returned a new descriptor and ownership passes to File.
        let file = unsafe { fs::File::from_raw_fd(fd) };
        let (start, exe) = qemu(sdk, pid)?;
        let (reg, meta) = ini::parse(
            file,
            &[
                "avd.dir",
                "avd.id",
                "port.serial",
                "port.adb",
                "emulator.version",
                "emulator.build",
                "emulator.engine",
            ],
            true,
        )?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        if (modified.as_secs(), modified.subsec_micros() as u64) < start {
            return None;
        }
        let dir = Path::new(reg.get("avd.dir")?);
        if !dir.is_absolute() {
            return None;
        }
        let path = dir.canonicalize().ok()?;
        let port = reg.get("port.serial")?.parse::<u16>().ok()?;
        if !(5554..=5682).contains(&port)
            || port % 2 != 0
            || reg.get("port.adb")?.parse::<u16>().ok()? != port + 1
            || !self.owns_ports(pid, port)
        {
            return None;
        }
        if proc::start_time(pid).ok()? != start {
            return None;
        }
        Some((
            path,
            ini::text(&reg, "avd.id")?,
            Instance {
                non_classic: reg.get("emulator.engine").is_some_and(|s| s != "classic"),
                engine: ini::text(&reg, "emulator.engine")
                    .filter(|s| matches!(s.as_str(), "classic" | "next-gen")),
                pid,
                registration: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
                serial: format!("emulator-{port}"),
                start,
                exe,
                version: ini::version(&reg, "emulator.version"),
                build: ini::version(&reg, "emulator.build"),
            },
        ))
    }

    pub(crate) fn current(&self, avd: &Avd, instance: &Instance) -> bool {
        self.registration_dir()
            .and_then(|dir| self.registered(&dir, instance.pid))
            .is_some_and(|(dir, id, now)| dir == avd.path && id == avd.name && &now == instance)
    }

    pub fn discover(&self) -> io::Result<Vec<Avd>> {
        let mut avds = BTreeMap::new();
        for root in &self.roots {
            let entries = match fs::read_dir(root) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            for entry in entries {
                cancel::check_cancelled()?;
                if let Some(a) = avd(&entry?.path()) {
                    avds.entry(a.name.clone()).or_insert(a);
                }
            }
        }
        let mut candidates = vec![];
        let mut ports = HashSet::new();
        let mut duplicate = HashSet::new();
        if self.sdk.is_some()
            && let Some(dir) = self.registration_dir()
        {
            for pid in proc::pids()? {
                cancel::check_cancelled()?;
                if let Some((dir, id, instance)) = self.registered(&dir, pid) {
                    if !ports.insert(instance.serial.clone()) {
                        duplicate.insert(instance.serial.clone());
                    }
                    candidates.push((dir, id, instance));
                }
            }
        }
        for (dir, id, instance) in candidates {
            if !duplicate.contains(&instance.serial)
                && let Some(a) = avds.get_mut(&id)
                && a.path == dir
            {
                a.running.push(instance);
            }
        }
        for a in avds.values_mut() {
            a.running.sort_by_key(|i| i.pid);
        }
        Ok(avds.into_values().collect())
    }
}

// adb discovers local emulators on IPv4 localhost. An IPv6-only listener
// does not prove ownership of a port on 127.0.0.1.
#[cfg(any(test, target_os = "macos"))]
fn owns_pair(sockets: &[SocketAddr], console: u16) -> bool {
    [console, console + 1]
        .into_iter()
        .all(|port| sockets.contains(&SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
}
