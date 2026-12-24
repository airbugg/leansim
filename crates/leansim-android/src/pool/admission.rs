use super::{Member, Runtime};
use leansim_host::resources::Volume;
use serde::Serialize;
use std::{io, path::Path};

const GIB: u64 = 1 << 30;

#[derive(Clone, Copy)]
pub enum Pressure {
    Normal,
    Warn,
}

/// Whether admission also requires the byte estimate. `Pressure` relies on
/// kernel pressure and disk alone, for shared hosts where the estimate is low.
#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Memory {
    #[default]
    Estimate,
    Pressure,
}

#[derive(Clone, Copy)]
pub enum Count {
    Auto,
    Fixed(usize),
}

impl Count {
    pub(super) fn reached(self, running: usize, added: usize) -> bool {
        match self {
            Self::Auto => running >= 4 || added >= 4,
            Self::Fixed(n) => added >= n,
        }
    }
}

type Admission = Result<(), &'static str>;

pub(super) fn pressure(value: io::Result<u32>, mode: Pressure) -> Admission {
    match value {
        Ok(1) => Ok(()),
        Ok(2) if matches!(mode, Pressure::Warn) => Ok(()),
        Ok(2) => Err("memory pressure warning"),
        Ok(4) => Err("critical memory pressure"),
        Ok(_) => Err("unknown memory pressure"),
        Err(_) => Err("memory pressure unavailable"),
    }
}

fn cost(profile: &str, members: &[Member]) -> u64 {
    if members.iter().any(|m| m.uptime_seconds >= 60.0) {
        let peak = members.iter().map(|m| m.phys_footprint).max();
        return peak.unwrap_or(0);
    }
    let tenths = if profile == "ci-lowram" { 38 } else { 48 };
    tenths * GIB / 10
}

fn memory(available: u64, cost: u64) -> Admission {
    if cost.checked_add(2 * GIB).is_some_and(|n| available > n) {
        Ok(())
    } else {
        Err("insufficient memory for member and 2 GiB reserve")
    }
}

fn disk(avd: Volume, tmp: Volume, running: usize) -> Admission {
    // One additional member, plus 5 GiB left free on each distinct volume.
    let need = (running as u64)
        .checked_add(6)
        .and_then(|n| n.checked_mul(GIB))
        .ok_or("disk allowance overflow")?;
    if avd.available < need {
        return Err("insufficient disk space on AVD volume");
    }
    if tmp.device != avd.device && tmp.available < need {
        return Err("insufficient disk space on temporary volume");
    }
    Ok(())
}

pub(super) fn admit(
    host: &impl Runtime,
    path: &Path,
    mode: Pressure,
    memory_mode: Memory,
    profile: &str,
    members: &[Member],
) -> Admission {
    decide(
        host.pressure(),
        mode,
        memory_mode,
        || Ok((host.available()?, cost(profile, members))),
        || host.volumes(path),
        members.len(),
    )
}

fn decide(
    level: io::Result<u32>,
    mode: Pressure,
    memory_mode: Memory,
    estimate: impl FnOnce() -> io::Result<(u64, u64)>,
    volumes: impl FnOnce() -> io::Result<(Volume, Volume)>,
    running: usize,
) -> Admission {
    pressure(level, mode)?;
    if matches!(memory_mode, Memory::Estimate) {
        let (available, cost) = estimate().map_err(|_| "memory estimate unavailable")?;
        memory(available, cost)?;
    }
    let (avd, tmp) = volumes().map_err(|_| "disk space unavailable")?;
    disk(avd, tmp, running)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_modes_fail_closed() {
        for mode in [Pressure::Normal, Pressure::Warn] {
            assert!(pressure(Ok(1), mode).is_ok());
            let warn = matches!(mode, Pressure::Warn);
            assert_eq!(pressure(Ok(2), mode).is_ok(), warn);
            for level in [0, 3, 4, 8] {
                assert!(pressure(Ok(level), mode).is_err());
            }
            let denied = Err(io::ErrorKind::PermissionDenied.into());
            assert!(pressure(denied, mode).is_err());
        }
    }

    #[test]
    fn reserve_and_observed_peak_after_one_minute() {
        let mut members = [
            Member {
                uptime_seconds: 59.99,
                phys_footprint: 2 * GIB,
                ..Member::default()
            },
            Member {
                uptime_seconds: 10.0,
                phys_footprint: 3 * GIB,
                ..Member::default()
            },
        ];
        assert_eq!(cost("ci", &members), 48 * GIB / 10);
        assert_eq!(cost("ci-lowram", &members), 38 * GIB / 10);
        members[0].uptime_seconds = 60.0;
        assert_eq!(cost("ci", &members), 3 * GIB);
        assert!(memory(5 * GIB, 3 * GIB).is_err());
        assert!(memory(5 * GIB + 1, 3 * GIB).is_ok());
        assert!(memory(u64::MAX, u64::MAX).is_err());
    }

    #[test]
    fn disk_counts_next_member_on_each_distinct_volume() {
        let avd = Volume {
            device: 1,
            available: 7 * GIB,
        };
        let mut tmp = Volume {
            device: 2,
            available: 7 * GIB - 1,
        };
        assert!(disk(avd, tmp, 0).is_ok());
        assert!(disk(avd, tmp, 1).unwrap_err().contains("temporary"));
        tmp.device = 1;
        assert!(disk(avd, tmp, 1).is_ok());
        assert!(disk(avd, tmp, 2).unwrap_err().contains("AVD"));
    }

    #[test]
    fn pressure_memory_mode_skips_only_the_estimate() {
        let roomy = Volume {
            device: 1,
            available: 100 * GIB,
        };
        let full = Volume {
            device: 1,
            available: GIB,
        };
        let low = || Ok((3 * GIB, 48 * GIB / 10));
        let unavailable = || Err(io::ErrorKind::Unsupported.into());
        let normal = Pressure::Normal;
        let run = |level, memory, estimate: fn() -> io::Result<(u64, u64)>, volume| {
            decide(level, normal, memory, estimate, || Ok((volume, volume)), 0)
        };
        let estimate = Memory::Estimate;
        assert!(
            run(Ok(1), estimate, low, roomy)
                .unwrap_err()
                .contains("memory")
        );
        let err = run(Ok(1), estimate, unavailable, roomy).unwrap_err();
        assert!(err.contains("estimate"));
        let memory = Memory::Pressure;
        assert!(run(Ok(1), memory, low, roomy).is_ok());
        assert!(run(Ok(1), memory, unavailable, roomy).is_ok());
        let err = run(Ok(4), memory, low, roomy).unwrap_err();
        assert!(err.contains("critical"));
        assert!(run(Ok(2), memory, low, roomy).is_err());
        assert!(run(Ok(1), memory, low, full).unwrap_err().contains("disk"));
        let gone = decide(
            Ok(1),
            normal,
            memory,
            low,
            || Err(io::ErrorKind::NotFound.into()),
            0,
        );
        assert!(gone.is_err());
    }

    #[test]
    fn auto_cap_includes_existing_members() {
        assert!(!Count::Auto.reached(3, 1));
        assert!(Count::Auto.reached(4, 1));
        assert!(Count::Auto.reached(5, 0));
        assert!(!Count::Fixed(2).reached(4, 1));
    }
}
