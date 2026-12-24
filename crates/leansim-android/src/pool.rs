//! Prepared Quick Boot snapshots and serialized read-only pool operations.
mod admission;
mod orchestration;
mod proof;
mod settle;
mod template;

pub use admission::{Count, Memory, Pressure};
pub use settle::Settle;
pub use template::{Check, check};

use crate::{
    Avd, Instance, Paths, Profile, SlimOptions, StartOptions, Stopped, adb,
    launch::{self, Directory},
};
use leansim_host::{argv, proc, resources, resources::Volume};
use serde::Serialize;
use settle::Clock;
use std::{
    io,
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::Child,
    time::{Duration, Instant},
};

const STOP: Duration = Duration::from_secs(30);
const WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Serialize)]
pub struct Verified {
    pub serial: String,
    pub pid: i32,
    pub ready_seconds: f64,
    pub guest_ready: bool,
    pub guest_uptime_seconds: Option<f64>,
    pub load_proof: &'static str,
    pub disabled: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Prepared {
    pub settle: Settle,
    pub verification: Verified,
    pub check: Check,
}

#[derive(Debug, Default, Serialize)]
pub struct Member {
    pub serial: String,
    pub pid: i32,
    pub profile: &'static str,
    pub uptime_seconds: f64,
    pub phys_footprint: u64,
    pub cpu_percent: f64,
}

#[derive(Debug, Default, Serialize)]
pub struct Up {
    pub memory: Memory,
    pub started: Vec<Verified>,
    pub refused: Option<&'static str>,
    pub failed: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Reset {
    pub member: Verified,
    pub reset_seconds: f64,
}

#[derive(Debug, Default, Serialize)]
pub struct Down {
    pub stopped: Vec<Stopped>,
    pub skipped: Vec<Instance>,
    pub failed: Vec<StopFailure>,
    /// Ctrl-C stopped the loop. Later instances were left running.
    pub interrupted: bool,
}

#[derive(Debug, Serialize)]
pub struct StopFailure {
    pub serial: String,
    pub pid: i32,
    pub reason: String,
}

pub fn prepare(
    name: &str,
    requested: &str,
    experimental: bool,
    options: SlimOptions,
    settle: Duration,
) -> io::Result<Prepared> {
    let mut host = Paths::local()?;
    orchestration::prepare(&mut host, name, requested, experimental, options, settle)
}

pub fn up(
    name: &str,
    requested: &str,
    experimental: bool,
    count: Count,
    pressure: Pressure,
    memory: Memory,
) -> io::Result<Up> {
    let mut host = Paths::local()?;
    orchestration::up(
        &mut host,
        name,
        requested,
        experimental,
        count,
        pressure,
        memory,
    )
}

pub fn status(name: &str) -> io::Result<Vec<Member>> {
    let host = Paths::local()?;
    let avds = host.discover()?;
    proof::members(&host, launch::named(&avds, name)?)
}

pub fn reset(serial: &str) -> io::Result<Reset> {
    orchestration::reset(&mut Paths::local()?, serial)
}

pub fn down(name: &str, timeout: Duration) -> io::Result<Down> {
    orchestration::down(&Paths::local()?, name, timeout)
}

fn profile(avd: &Avd, name: &str, experimental: bool) -> io::Result<Profile> {
    if !matches!(name, "ci" | "ci-lowram") {
        return Err(io::Error::other("pool profile must be ci or ci-lowram"));
    }
    let options = StartOptions {
        profile: name,
        read_only: true,
        port: None,
        wait: Some(WAIT),
        experimental,
    };
    launch::native_profile(avd, &options)
}

// Only system boundaries vary in tests. Discovery, launch arguments, transport
// verification, guest requests and the stop identity checks stay in the loop.
trait Runtime: Clock {
    type Stream: adb::Stream;
    type Listener;

    // Socket polls and registration waits use the system monotonic clock,
    // independent of simulated sleeps during settling and port release.
    fn io_deadline(&self, budget: Duration) -> Instant {
        Instant::now() + budget
    }

    fn paths(&self) -> &Paths;
    fn bind(&self, port: u16) -> Option<Self::Listener>;
    fn connect(&self, addr: SocketAddr, left: Duration) -> io::Result<Self::Stream>;
    fn addr(&self) -> io::Result<SocketAddr>;
    fn spawn(&mut self, avd: &Avd, port: u16, args: &[String]) -> io::Result<Child>;
    fn detach(&mut self, child: Child);
    fn reaped(&self, child: &mut Child) -> io::Result<bool> {
        Ok(child.try_wait()?.is_some())
    }
    fn exited(&self, inst: &Instance) -> io::Result<bool>;
    fn matches(&self, inst: &Instance, args: &[String]) -> bool;
    fn sample(&self, inst: &Instance) -> io::Result<(u64, f64)>;
    fn measure(&self, inst: &Instance) -> io::Result<(f64, u64, f64)>;
    fn pressure(&self) -> io::Result<u32>;
    fn available(&self) -> io::Result<u64>;
    fn volumes(&self, avd: &Path) -> io::Result<(Volume, Volume)>;
}

impl Clock for Paths {}

impl Runtime for Paths {
    type Stream = TcpStream;
    type Listener = TcpListener;

    fn paths(&self) -> &Paths {
        self
    }

    fn bind(&self, port: u16) -> Option<TcpListener> {
        launch::bind_port(port)
    }

    fn connect(&self, addr: SocketAddr, left: Duration) -> io::Result<TcpStream> {
        TcpStream::connect_timeout(&addr, left)
    }

    fn addr(&self) -> io::Result<SocketAddr> {
        adb::configured().map_err(io::Error::other)
    }

    fn spawn(&mut self, _: &Avd, _: u16, args: &[String]) -> io::Result<Child> {
        let sdk = self
            .sdk
            .as_deref()
            .ok_or_else(|| io::Error::other("Android SDK not found"))?;
        launch::spawn(sdk, args, std::env::vars_os())
    }

    fn detach(&mut self, _: Child) {}

    fn exited(&self, inst: &Instance) -> io::Result<bool> {
        launch::exited(inst)
    }

    fn matches(&self, inst: &Instance, args: &[String]) -> bool {
        let proof = argv::matches(inst.pid, inst.start, &inst.exe, args);
        proof.unwrap_or(false)
    }

    fn sample(&self, inst: &Instance) -> io::Result<(u64, f64)> {
        let usage = proc::usage(inst.pid)?;
        Ok((usage.start, usage.times()?.0))
    }

    fn measure(&self, inst: &Instance) -> io::Result<(f64, u64, f64)> {
        let usage = proc::usage(inst.pid)?;
        Ok((usage.times()?.1, usage.bytes, proc::cpu(inst.pid)?))
    }

    fn pressure(&self) -> io::Result<u32> {
        resources::pressure()
    }

    fn available(&self) -> io::Result<u64> {
        resources::available()
    }

    fn volumes(&self, avd: &Path) -> io::Result<(Volume, Volume)> {
        let tmp = std::env::temp_dir();
        Ok((resources::volume(avd)?, resources::volume(&tmp)?))
    }
}

#[cfg(test)]
mod tests;
