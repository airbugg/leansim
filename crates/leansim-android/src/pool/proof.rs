use super::{Member, Runtime, profile};
use crate::{Avd, Instance, Journal, Paths, Phase, SlimReport, launch};
use std::io;

pub(super) fn classic(paths: &Paths, inst: &Instance) -> bool {
    let (Some(sdk), Ok(host)) = (&paths.sdk, launch::qemu_host()) else {
        return false;
    };
    let dir = sdk.join("emulator/qemu").join(host);
    !inst.non_classic
        && inst.exe.parent() == Some(dir.as_path())
        && inst
            .exe
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("qemu-system-"))
            .is_some_and(crate::ini::valid_name)
}

pub(super) fn member(
    host: &impl Runtime,
    avd: &Avd,
    inst: &Instance,
) -> Option<(&'static str, u16)> {
    let port = inst.serial.strip_prefix("emulator-")?.parse::<u16>().ok()?;
    if !(5554..=5584).contains(&port)
        || !port.is_multiple_of(2)
        || !classic(host.paths(), inst)
        || !host.paths().current(avd, inst)
    {
        return None;
    }
    for name in ["ci", "ci-lowram"] {
        let Ok(p) = profile(avd, name, true) else {
            continue;
        };
        let (expected, _) = launch::arguments(avd, p, port, true).ok()?;
        if host.matches(inst, &expected) && host.paths().current(avd, inst) {
            return Some((name, port));
        }
    }
    None
}

// A previous stop may have timed out while a writer was saving default_boot.
// Include registrations under other pointer names for the same directory.
pub(super) fn require_read_only(host: &impl Runtime, avds: &[Avd], avd: &Avd) -> io::Result<()> {
    for entry in avds.iter().filter(|a| a.path == avd.path) {
        for inst in &entry.running {
            if member(host, entry, inst).is_none() {
                return Err(io::Error::other(format!(
                    "{} pid {} may be saving default_boot, read-only membership unverified",
                    inst.serial, inst.pid
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn members(host: &impl Runtime, avd: &Avd) -> io::Result<Vec<Member>> {
    let mut members = Vec::new();
    for inst in &avd.running {
        let Some((profile, _)) = member(host, avd, inst) else {
            continue;
        };
        let (uptime_seconds, phys_footprint, cpu_percent) = host.measure(inst)?;
        if !host.paths().current(avd, inst) {
            return Err(io::Error::other("pool member changed during measurement"));
        }
        members.push(Member {
            serial: inst.serial.clone(),
            pid: inst.pid,
            profile,
            uptime_seconds,
            phys_footprint,
            cpu_percent,
        });
    }
    Ok(members)
}

pub(super) fn is_applied(journal: &Journal) -> bool {
    journal.state == Phase::Applied && !journal.originals.is_empty()
}

pub(super) fn disabled(
    report: &SlimReport,
    expected: Option<&Journal>,
) -> io::Result<Vec<&'static str>> {
    let journal = report
        .journal
        .as_ref()
        .filter(|j| is_applied(j))
        .ok_or_else(|| io::Error::other("missing applied slimming journal"))?;
    if expected.is_some_and(|j| j.originals != journal.originals) {
        return Err(io::Error::other("prepared slimming journal changed"));
    }
    let installed = report
        .installed
        .as_ref()
        .ok_or_else(|| io::Error::other("missing live package overrides"))?;
    for &name in journal.originals.keys() {
        if installed
            .get(name)
            .is_none_or(|p| p.enabled || p.user_override != 3)
        {
            return Err(io::Error::other(format!("slimming drift for {name}")));
        }
    }
    Ok(journal.originals.keys().copied().collect())
}
