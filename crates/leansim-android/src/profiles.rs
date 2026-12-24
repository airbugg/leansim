use serde::Serialize;

/// Ordinary phone policy from the design, not an emulator capability probe.
pub(crate) fn floor(api: u32) -> Option<u32> {
    match api {
        34..=36 => Some(2560),
        37 => Some(4096),
        _ => None,
    }
}

pub fn host_arch() -> Option<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        // An Intel binary can be running under Rosetta on Apple Silicon.
        let mut translated = 0i32;
        let mut length = size_of::<i32>();
        // SAFETY: the read-only query has a terminated name and a sized integer buffer.
        let rc = unsafe {
            libc::sysctlbyname(
                c"sysctl.proc_translated".as_ptr(),
                (&mut translated as *mut i32).cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
            return None;
        }
        if translated == 1 {
            return Some("arm64");
        }
    }
    Some(match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    })
}

pub fn native_abi(arch: &str) -> Option<&'static str> {
    match arch {
        "aarch64" | "arm64" => Some("arm64-v8a"),
        "x86_64" => Some("x86_64"),
        _ => None,
    }
}

#[derive(Serialize)]
pub struct Profile {
    pub name: &'static str,
    pub experimental: bool,
    pub api: u32,
    pub host: String,
    pub abi: &'static str,
    pub gpu: &'static str,
    pub ram_mib: u32,
    pub cores: u32,
    pub images: &'static [&'static str],
    pub slimming: &'static str,
    pub width: u32,
    pub height: u32,
    pub density: Option<u32>,
    pub flags: Option<Vec<String>>,
    pub unavailable: Option<&'static str>,
}

pub fn profiles(api: u32, host: &str) -> Result<Vec<Profile>, &'static str> {
    let (os, arch) = host.split_once('-').ok_or("expected host OS-ARCH")?;
    if !matches!(os, "macos" | "linux") {
        return Err("expected macos or linux host");
    }
    let arch = if arch == "aarch64" { "arm64" } else { arch };
    let abi = native_abi(arch).ok_or("expected arm64 or x86_64 host")?;
    let ram = floor(api).ok_or("phone RAM policy is defined for API 34 through 37")?;
    Ok(["dev", "ci", "ci-atd", "ci-lowram"]
        .into_iter()
        .map(|name| {
            let dev = name == "dev";
            let atd = name == "ci-atd";
            let low = name == "ci-lowram";
            let gpu = if dev || os == "macos" {
                "host"
            } else {
                "software"
            };
            let ram_mib = if low { 1536 } else { ram };
            let memory = ram_mib.to_string();
            let cores = if dev { 4 } else { 2 };
            let cpu_count = cores.to_string();
            let mut flags = vec!["-gpu", gpu, "-memory", &memory, "-cores", &cpu_count];
            if low {
                flags.push("-lowram");
            }
            if !dev {
                flags.extend([
                    "-no-audio",
                    "-camera-front",
                    "none",
                    "-camera-back",
                    "none",
                    "-no-boot-anim",
                    "-no-window",
                ]);
            }
            let unavailable =
                (low && api >= 37).then_some("1536 MiB is below the API 37 phone minimum");
            Profile {
                name,
                experimental: low,
                api,
                host: format!("{os}-{arch}"),
                abi,
                gpu,
                ram_mib,
                cores,
                images: if atd {
                    &["aosp_atd", "google_atd"]
                } else {
                    &["google_apis"]
                },
                slimming: if atd { "none" } else { "standard" },
                width: if dev { 1080 } else { 720 },
                height: if dev { 1920 } else { 1280 },
                density: (!dev).then_some(320),
                flags: unavailable
                    .is_none()
                    .then(|| flags.into_iter().map(String::from).collect()),
                unavailable,
            }
        })
        .collect())
}
