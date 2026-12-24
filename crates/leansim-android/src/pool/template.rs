use super::{Directory, profile};
use crate::{Avd, Paths, Profile, discovery::HARDWARE, doctor, ini, ini::Ini, launch};
use serde::Serialize;
use std::{
    ffi::CStr,
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::SystemTime,
};

#[derive(Debug, Serialize)]
pub struct Check {
    pub avd: String,
    pub profile: String,
    pub status: &'static str,
    pub mismatches: Vec<&'static str>,
    pub unknown: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stamp {
    inode: u64,
    modified: SystemTime,
}

fn stamp(file: &File) -> io::Result<Stamp> {
    let meta = file.metadata()?;
    Ok(Stamp {
        inode: meta.ino(),
        modified: meta.modified()?,
    })
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn metadata(dir: &Directory, name: &CStr) -> io::Result<Option<Stamp>> {
    let file = optional(dir.regular(name))?;
    file.as_ref().map(stamp).transpose()
}

type Save = [Option<Stamp>; 2];

pub(super) fn saved(dir: &Directory) -> io::Result<Save> {
    let Some(boot) = optional(dir.default_boot())? else {
        return Ok([None; 2]);
    };
    Ok([
        metadata(&boot, c"snapshot.pb")?,
        metadata(&boot, c"ram.bin")?,
    ])
}

pub(super) fn require_save(dir: &Directory, before: Save) -> io::Result<()> {
    for (old, new) in before.into_iter().zip(saved(dir)?) {
        if new.is_none() || old == new {
            return Err(io::Error::other(
                "no new default_boot snapshot and RAM save",
            ));
        }
    }
    Ok(())
}

pub(super) fn trace(dir: &Directory) -> io::Result<Option<Stamp>> {
    metadata(dir, c"snapshot.trace")
}

pub(super) fn loaded(dir: &Directory, before: Option<Stamp>, start: SystemTime) -> bool {
    let Ok(file) = dir.regular(c"snapshot.trace") else {
        return false;
    };
    let Ok(now) = stamp(&file) else {
        return false;
    };
    let same = before.is_some_and(|old| old.inode == now.inode);
    if before == Some(now) || (same && now.modified <= start) {
        return false;
    }
    let mut bytes = Vec::new();
    file.metadata().is_ok_and(|m| m.len() <= 4096)
        && (&file).take(4096).read_to_end(&mut bytes).is_ok()
        && matches!(bytes.as_slice(), b"load_succeeded" | b"load_succeeded\n")
        && trace(dir).is_ok_and(|after| after == Some(now))
}

fn positive(ini: &Ini, key: &str) -> Option<u32> {
    ini.get(key)?.parse().ok().filter(|n| *n > 0)
}

impl Check {
    fn compare<T: PartialEq>(&mut self, key: &'static str, actual: Option<T>, expected: Option<T>) {
        match (actual, expected) {
            (Some(a), Some(b)) if a != b => self.mismatches.push(key),
            (Some(_), Some(_)) => {}
            _ => self.unknown.push(key),
        }
    }

    fn hardware(&mut self, avd: &Avd, p: &Profile, hw: &Ini, sdk: Option<&Path>) {
        self.compare("hw.ramSize", doctor::ram(hw), Some(p.ram_mib));
        let cores = positive(hw, "hw.cpu.ncore");
        self.compare("hw.cpu.ncore", cores, Some(p.cores));
        let gpu = hw.get("hw.gpu.mode").and_then(|_| doctor::gpu(hw));
        self.compare("hw.gpu.mode", gpu.as_deref(), Some(p.gpu));
        let fallback = launch::display_reason(avd, p).is_some();
        for (key, dimension) in [("hw.lcd.width", p.width), ("hw.lcd.height", p.height)] {
            let expected = if fallback {
                positive(&avd.config, key)
            } else {
                Some(dimension)
            };
            self.compare(key, positive(hw, key), expected);
        }
        // -skin sets dimensions only. Slice 2 never passes a density override.
        let density = "hw.lcd.density";
        let expected = positive(&avd.config, density);
        self.compare(density, positive(hw, density), expected);
        self.compare(
            "disk.systemPartition.initPath",
            doctor::image(hw, sdk),
            doctor::image(&avd.config, sdk),
        );
        let arch = ini::text(hw, "hw.cpu.arch");
        let abi = match arch.as_deref() {
            Some("arm64" | "aarch64") => Some("arm64-v8a"),
            other => other,
        };
        self.compare("hw.cpu.arch", abi, Some(p.abi));
        self.status = if !self.mismatches.is_empty() {
            "stale"
        } else if !self.unknown.is_empty() {
            "unknown"
        } else {
            "compatible"
        };
    }
}

fn hardware(dir: &Directory) -> io::Result<File> {
    let dir = dir.default_boot()?;
    dir.regular(c"snapshot.pb")?;
    dir.regular(c"ram.bin")?;
    dir.regular(c"hardware.ini")
}

fn unknown(avd: &Avd, name: &str) -> Check {
    Check {
        avd: avd.name.clone(),
        profile: name.into(),
        status: "unknown",
        mismatches: Vec::new(),
        unknown: Vec::new(),
    }
}

pub(super) fn inspect(dir: &Directory, avd: &Avd, p: &Profile, sdk: Option<&Path>) -> Check {
    let mut check = unknown(avd, p.name);
    match optional(hardware(dir)) {
        Ok(None) => check.status = "missing",
        Ok(Some(file)) => match ini::parse(file, HARDWARE, false) {
            Some((hw, _)) => check.hardware(avd, p, &hw, sdk),
            None => check.unknown.push("hardware.ini"),
        },
        Err(_) => check.unknown.push("default_boot"),
    }
    check
}

pub fn check(name: &str, requested: &str) -> io::Result<Check> {
    let paths = Paths::local()?;
    let avds = paths.discover()?;
    let avd = launch::named(&avds, name)?;
    let dir = Directory::open(avd)?;
    let incomplete = avd.api.is_none() || avd.abi.is_none();
    if incomplete && matches!(requested, "ci" | "ci-lowram") {
        let mut check = unknown(avd, requested);
        if matches!(optional(hardware(&dir)), Ok(None)) {
            check.status = "missing";
        } else {
            if avd.api.is_none() {
                check.unknown.push("API");
            }
            if avd.abi.is_none() {
                check.unknown.push("abi.type");
            }
        }
        return Ok(check);
    }
    let p = profile(avd, requested, true)?;
    Ok(inspect(&dir, avd, &p, paths.sdk.as_deref()))
}
