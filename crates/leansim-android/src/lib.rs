//! Android emulator inventory, diagnostics, measurement, launches and guest slimming.
// clippy.toml bans file writes; test fixtures may write freely.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
mod adb;
mod discovery;
mod doctor;
mod ini;
mod launch;
pub mod pool;
mod profiles;
mod slim;

pub use adb::Guest;
pub use discovery::{Avd, Instance};
pub use doctor::{Diagnosis, Doctor, Snapshot};
pub use launch::{StartOptions, Started, Stopped, start, stop};
pub use profiles::{Profile, host_arch, profiles};
pub use slim::{
    CATEGORIES, Category, Journal, Package, Phase, SlimAction, SlimOptions, SlimReport, slim,
};

use discovery::Paths;
use leansim_host::proc;
use serde::Serialize;
use std::{io, net::SocketAddr, time::Duration};

pub fn list() -> io::Result<Vec<Avd>> {
    Paths::local()?.discover()
}

fn select(avds: &[Avd], target: &str) -> io::Result<(usize, Option<usize>)> {
    let mut matches = vec![];
    for (i, avd) in avds.iter().enumerate() {
        if avd.name == target {
            matches.push((i, None));
        }
        for (j, instance) in avd.running.iter().enumerate() {
            if instance.serial == target {
                matches.push((i, Some(j)));
            }
        }
    }
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(io::Error::other(
            "no matching Android AVD or verified running emulator",
        )),
        _ => Err(io::Error::other("ambiguous Android target")),
    }
}

fn running<'a>(avds: &'a [Avd], target: &str) -> io::Result<(&'a Avd, &'a Instance)> {
    let (i, j) = select(avds, target)?;
    let avd = &avds[i];
    match (j, avd.running.as_slice()) {
        (Some(j), all) => Ok((avd, &all[j])),
        (_, [one]) => Ok((avd, one)),
        (_, []) => Err(io::Error::other(
            "no verified running emulator for this AVD",
        )),
        _ => Err(io::Error::other(
            "multiple running instances, specify a serial",
        )),
    }
}

#[derive(Serialize)]
pub struct Measurement {
    pub avd: String,
    pub serial: String,
    pub pid: i32,
    pub phys_footprint: u64,
    pub cpu_percent: f64,
    pub cpu_seconds: f64,
    pub elapsed_seconds: f64,
    pub adb_server_version: Option<u16>,
    pub guest: Option<Guest>,
    pub adb_skipped: Option<&'static str>,
}

pub fn measure(target: &str) -> io::Result<Measurement> {
    Paths::local()?.measure(target, adb::configured(), |addr, left| {
        std::net::TcpStream::connect_timeout(&addr, left)
    })
}

impl Paths {
    fn measure<S: adb::Stream>(
        &self,
        target: &str,
        addr: Result<SocketAddr, &'static str>,
        connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    ) -> io::Result<Measurement> {
        let avds = self.discover()?;
        let (avd, inst) = running(&avds, target)?;
        let pid = inst.pid;
        let before = proc::usage(pid)?;
        let cpu_percent = proc::cpu(pid)?;
        let usage = proc::usage(pid)?;
        if before.start != usage.start || !self.current(avd, inst) {
            return Err(io::Error::other("emulator changed during measurement"));
        }
        let (cpu_seconds, elapsed_seconds) = usage.times()?;
        let mut adb_server_version = None;
        let guest = addr.and_then(|addr| {
            adb::guest(addr, &inst.serial, &mut adb_server_version, connect, || {
                self.current(avd, inst)
                    && proc::usage(pid).is_ok_and(|now| now.start == usage.start)
            })
        });
        leansim_host::cancel::check_cancelled()?;
        let (guest, adb_skipped) = match guest {
            Ok(g) => (Some(g), None),
            Err(reason) => (None, Some(reason)),
        };
        Ok(Measurement {
            avd: avd.name.clone(),
            serial: inst.serial.clone(),
            pid,
            phys_footprint: usage.bytes,
            cpu_percent,
            cpu_seconds,
            elapsed_seconds,
            guest,
            adb_server_version,
            adb_skipped,
        })
    }
}

pub fn doctor(target: Option<&str>) -> io::Result<Doctor> {
    Paths::local()?.doctor(target)
}

#[cfg(test)]
mod tests;
