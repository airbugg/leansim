//! Fail closed until the Linux process and listener verification backend exists.
use std::io;

pub fn uid() -> u32 {
    // SAFETY: getuid takes no arguments.
    unsafe { libc::getuid() }
}

pub fn exited(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

fn unsupported<T>() -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn pids() -> io::Result<Vec<i32>> {
    unsupported()
}

pub fn pid_listed(_: i32) -> io::Result<bool> {
    unsupported()
}

pub fn start_time(_: i32) -> io::Result<(u64, u64)> {
    unsupported()
}

pub fn path(_: i32, _: &mut [u8]) -> io::Result<&[u8]> {
    unsupported()
}

pub fn cpu(_: i32) -> io::Result<f64> {
    unsupported()
}

pub struct Usage {
    pub start: u64,
    pub bytes: u64,
}

impl Usage {
    pub fn times(&self) -> io::Result<(f64, f64)> {
        unsupported()
    }
}

pub fn usage(_: i32) -> io::Result<Usage> {
    unsupported()
}
