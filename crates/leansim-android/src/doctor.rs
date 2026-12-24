use crate::{
    Avd, Instance,
    discovery::{HARDWARE, Paths},
    ini::{self, Ini},
    profiles, select,
};
use serde::Serialize;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Serialize)]
pub struct Doctor {
    pub sdk: Option<PathBuf>,
    pub platform_tools_version: Option<String>,
    pub emulator_version: Option<String>,
    pub native_abi: Option<&'static str>,
    pub devices: Vec<Diagnosis>,
}

#[derive(Serialize)]
pub struct Diagnosis {
    pub name: String,
    pub serial: Option<String>,
    pub emulator_version: Option<String>,
    pub engine: Option<String>,
    pub api: Option<u32>,
    pub abi: Option<String>,
    pub native: Option<bool>,
    pub atd: bool,
    pub configured_gpu: Option<String>,
    pub recorded_gpu: Option<String>,
    pub software_fallback: Option<bool>,
    pub configured_ram_mib: Option<u32>,
    pub actual_ram_mib: Option<u32>,
    pub floor_mib: Option<u32>,
    pub below_floor: Option<bool>,
    pub below_floor_source: Option<&'static str>,
    pub snapshots: Vec<Snapshot>,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub name: String,
    pub metadata_unreadable: bool,
    pub compared_to: &'static str,
    pub mismatches: Vec<&'static str>,
    pub fingerprint_mismatch: Option<bool>,
}

pub(crate) fn ram(ini: &Ini) -> Option<u32> {
    let raw = ini.get("hw.ramSize")?;
    let i = raw
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(raw.len());
    let (n, unit) = raw.split_at(i);
    let scale: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "m" | "mb" | "mib" => 1,
        "g" | "gb" | "gib" => 1024,
        _ => return None,
    };
    let (whole, fraction) = n.split_once('.').map_or((n, None), |(w, f)| (w, Some(f)));
    let mut value = whole.parse::<u64>().ok()?.checked_mul(scale)?;
    if let Some(f) = fraction {
        let denominator = 10u64.checked_pow(f.len().try_into().ok()?)?;
        let part = f.parse::<u64>().ok()?.checked_mul(scale)?;
        if part % denominator != 0 {
            return None;
        }
        value = value.checked_add(part / denominator)?;
    }
    u32::try_from(value).ok().filter(|n| *n != 0)
}

fn phone(config: &Ini) -> bool {
    // An image tag such as google_apis is shared by phones and tablets.
    let name = config
        .get("hw.device.name")
        .map(|s| s.to_ascii_lowercase().replace([' ', '-'], "_"))
        .unwrap_or_default();
    let excluded = [
        "wear",
        "watch",
        "tv",
        "automotive",
        "android_auto",
        "tablet",
        "fold",
        "desktop",
        "_xr",
        "android-xr",
        "chromebook",
        "resizable",
    ];
    if ini::image_fields(config)
        .chain(config.get("hw.device.name"))
        .any(|v| {
            let lower = v.to_ascii_lowercase();
            excluded.iter().any(|bad| lower.contains(bad))
        })
    {
        return false;
    }
    if let Some(kind) = config
        .get("hw.formFactor")
        .or_else(|| config.get("hw.device.type"))
    {
        return kind.eq_ignore_ascii_case("phone");
    }
    matches!(
        name.as_str(),
        "pixel"
            | "pixel_xl"
            | "nexus_4"
            | "nexus_5"
            | "nexus_5x"
            | "nexus_6"
            | "nexus_6p"
            | "phone"
    ) || name.ends_with("_phone")
        || name
            .strip_prefix("pixel_")
            .is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_digit()))
}

pub(crate) fn gpu(ini: &Ini) -> Option<String> {
    if ini.contains_key("hw.gpu.enabled") && normalized(ini, "hw.gpu.enabled")? == "false" {
        return Some("disabled".into());
    }
    if !ini.contains_key("hw.gpu.mode") {
        return Some("auto".into());
    }
    ini::text(ini, "hw.gpu.mode").map(|s| s.to_ascii_lowercase())
}

fn software(mode: &str) -> bool {
    matches!(
        mode,
        "software"
            | "swiftshader"
            | "swiftshader_indirect"
            | "lavapipe"
            | "llvmpipe"
            | "swangle"
            | "swangle_indirect"
            | "mesa"
            | "guest"
    )
}

fn fallback(configured: Option<&str>, recorded: Option<&str>) -> Option<bool> {
    // No startup mode proves that a host driver stayed active after startup.
    match recorded? {
        "auto" | "host" | "angle" | "angle_indirect" | "metal" | "off" | "disabled" => None,
        mode if software(mode) => match configured? {
            "auto" | "host" => Some(true),
            requested if software(requested) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn image(ini: &Ini, sdk: Option<&Path>) -> Option<PathBuf> {
    let path = if let Some(dir) = ini.get("image.sysdir.1").filter(|s| !s.is_empty()) {
        Path::new(dir).join("system.img")
    } else {
        PathBuf::from(
            ini.get("disk.systemPartition.initPath")
                .filter(|s| !s.is_empty())?,
        )
    };
    let absolute = if path.is_absolute() {
        path
    } else {
        sdk?.join(path)
    };
    let mut result = PathBuf::new();
    // Lexical normalization only. Do not open images named by untrusted INI data.
    for c in absolute.components() {
        match c {
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(c),
        }
    }
    Some(result)
}

fn normalized(ini: &Ini, key: &str) -> Option<String> {
    let s = ini.get(key)?;
    match key {
        "hw.ramSize" => ram(ini).map(|n| n.to_string()),
        "hw.gpu.enabled" => match s.to_ascii_lowercase().as_str() {
            "yes" | "true" | "1" => Some("true".into()),
            "no" | "false" | "0" => Some("false".into()),
            _ => None,
        },
        "hw.gpu.mode" if s == "auto" => None,
        _ => ini::text(ini, key),
    }
}

fn snapshots(avd: &Avd, live: Option<&Ini>, sdk: Option<&Path>) -> Vec<Snapshot> {
    let root = avd.path.join("snapshots");
    let mut result = vec![];
    if root.is_symlink() {
        return result;
    }
    let Ok(dirs) = fs::read_dir(root) else {
        return result;
    };
    for entry in dirs.flatten() {
        let Some(name) = entry
            .file_name()
            .into_string()
            .ok()
            .filter(|n| ini::valid_name(n))
        else {
            continue;
        };
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let mut mismatches = vec![];
        let saved = ini::read(&entry.path().join("hardware.ini"), HARDWARE, false)
            .map(|(ini, _)| ini)
            .filter(|ini| {
                ini.iter().any(|(key, value)| match key.as_str() {
                    "disk.systemPartition.initPath" => !value.is_empty(),
                    "hw.gpu.mode" => ini::text(ini, key).is_some(),
                    _ => normalized(ini, key).is_some(),
                })
            });
        if let Some(saved) = saved.as_ref() {
            for key in HARDWARE {
                if *key == "disk.systemPartition.initPath" {
                    if let (Some(old), Some(new)) =
                        (image(saved, sdk), image(live.unwrap_or(&avd.config), sdk))
                        && old != new
                    {
                        mismatches.push(*key);
                    }
                    continue;
                }
                if let (Some(old), Some(new)) = (
                    normalized(saved, key),
                    normalized(live.unwrap_or(&avd.config), key),
                ) && old != new
                {
                    mismatches.push(*key);
                }
            }
        }
        result.push(Snapshot {
            name,
            metadata_unreadable: saved.is_none(),
            compared_to: if live.is_some() {
                "hardware-qemu.ini"
            } else {
                "config.ini"
            },
            // Matching hardware alone cannot prove identical emulator/image builds.
            fingerprint_mismatch: (!mismatches.is_empty()).then_some(true),
            mismatches,
        });
    }
    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

impl Paths {
    fn hardware(&self, avd: &Avd, inst: &Instance) -> Option<Ini> {
        // A read-only launch can leave the previous writable run's file intact.
        if avd.running.len() != 1 {
            return None;
        }
        let (hardware, meta) = ini::read(&avd.path.join("hardware-qemu.ini"), HARDWARE, false)?;
        let time = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        if (time.as_secs(), time.subsec_micros() as u64) < inst.start || !self.current(avd, inst) {
            return None;
        }
        Some(hardware)
    }

    fn diagnose(
        &self,
        a: &Avd,
        instance: Option<&Instance>,
        native_abi: Option<&str>,
    ) -> Diagnosis {
        let live = instance.and_then(|i| self.hardware(a, i));
        let recorded_gpu = live.as_ref().and_then(gpu);
        let configured_gpu = gpu(&a.config);
        let software_fallback = fallback(configured_gpu.as_deref(), recorded_gpu.as_deref());
        let actual_ram_mib = live.as_ref().and_then(ram);
        let configured_ram_mib = ram(&a.config);
        let floor_mib = a.api.filter(|_| phone(&a.config)).and_then(profiles::floor);
        let checked = actual_ram_mib
            .map(|n| (n, "hardware-qemu.ini"))
            .or_else(|| configured_ram_mib.map(|n| (n, "config.ini")))
            .zip(floor_mib);
        Diagnosis {
            name: a.name.clone(),
            serial: instance.map(|i| i.serial.clone()),
            emulator_version: instance.and_then(|i| i.version.clone()),
            engine: instance.and_then(|i| i.engine.clone()),
            api: a.api,
            abi: a.abi.clone(),
            native: a.abi.as_deref().zip(native_abi).map(|(a, b)| a == b),
            atd: ini::is_atd(&a.config),
            configured_gpu,
            recorded_gpu,
            software_fallback,
            configured_ram_mib,
            actual_ram_mib,
            floor_mib,
            below_floor: checked.map(|((n, _), floor)| n < floor),
            below_floor_source: checked.map(|((_, source), _)| source),
            snapshots: snapshots(a, live.as_ref(), self.sdk.as_deref()),
        }
    }

    pub(crate) fn doctor(&self, target: Option<&str>) -> io::Result<Doctor> {
        let revision = |package: &str| {
            self.sdk
                .as_ref()
                .and_then(|s| {
                    ini::read(
                        &s.join(package).join("source.properties"),
                        &["Pkg.Revision"],
                        false,
                    )
                })
                .and_then(|(props, _)| ini::version(&props, "Pkg.Revision"))
        };
        let native_abi = profiles::host_arch().and_then(profiles::native_abi);
        let avds = self.discover()?;
        let selected = target.map(|s| select(&avds, s)).transpose()?;
        let mut devices = vec![];
        for (i, avd) in avds.iter().enumerate() {
            if selected.is_some_and(|(n, _)| n != i) {
                continue;
            }
            if avd.running.is_empty() {
                devices.push(self.diagnose(avd, None, native_abi));
            }
            for (j, instance) in avd.running.iter().enumerate() {
                if selected.and_then(|(_, k)| k).is_some_and(|k| j != k) {
                    continue;
                }
                devices.push(self.diagnose(avd, Some(instance), native_abi));
            }
        }
        Ok(Doctor {
            sdk: self.sdk.clone(),
            emulator_version: revision("emulator"),
            platform_tools_version: revision("platform-tools"),
            native_abi,
            devices,
        })
    }
}
