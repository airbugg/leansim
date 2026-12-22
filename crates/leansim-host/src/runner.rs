use crate::cancel::check_operation;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Timeout { seconds: u64 },
    Cancelled([Vec<u8>; 2]),
    WaitDelay,
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

pub const WAIT_DELAY: Duration = Duration::from_secs(5);

// One monotonic deadline, including setup and pipe draining.
pub struct Budget<'a> {
    pub args: &'a str,
    pub cap: usize,
    pub start: Instant,
    pub limit: Option<Duration>,
    pub cancel: Option<&'a AtomicBool>,
}

impl<'a> Budget<'a> {
    pub fn new(args: &'a str, limit: Option<Duration>) -> Self {
        Self {
            args,
            cap: usize::MAX,
            limit,
            start: Instant::now(),
            cancel: None,
        }
    }

    pub fn remaining(&self) -> Result<Duration> {
        let Some(limit) = self.limit else {
            return Ok(Duration::MAX);
        };
        let remaining = limit.saturating_sub(self.start.elapsed());
        if remaining.is_zero() {
            return Err(Error::Timeout {
                seconds: limit.as_secs(),
            });
        }
        Ok(remaining)
    }
}

pub fn capture(mut cmd: Command, combined: bool, budget: &Budget) -> Result<Output> {
    budget.remaining()?;
    check_operation(budget.cancel)?;
    let explicit: Vec<_> = cmd.get_envs().map(|(key, _)| key.to_owned()).collect();
    for key in std::env::vars_os().map(|(key, _)| key).chain(explicit) {
        let name = key.as_encoded_bytes();
        if name.starts_with(b"SIMCTL_CHILD_") || name.starts_with(b"DYLD_") {
            cmd.env_remove(key);
        }
    }
    let (stdout, writer) = io::pipe()?;
    let (stderr, err_writer) = if combined {
        (None, writer.try_clone()?)
    } else {
        let (reader, writer) = io::pipe()?;
        (Some(reader), writer)
    };
    budget.remaining()?;
    check_operation(budget.cancel)?;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(err_writer)
        .spawn()?;
    drop(cmd); // Close our copies of both writers before waiting for EOF.
    collect(&mut child, [Some(stdout), stderr], budget, WAIT_DELAY)
}

// Keep the group leader unreaped while a descendant can still hold a pipe.
// Reaping first would allow the process group ID to be reused before cancellation.
pub fn has_exited(child: &std::process::Child) -> io::Result<bool> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // SAFETY: waitid writes one siginfo_t and WNOWAIT preserves our child.
    if unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful waitid and zeroed storage when no event was available.
    Ok(unsafe { info.assume_init() }.si_pid != 0)
}

pub fn collect(
    child: &mut std::process::Child,
    mut pipes: [Option<io::PipeReader>; 2],
    budget: &Budget,
    delay: Duration,
) -> Result<Output> {
    let mut output = [Vec::new(), Vec::new()];
    let mut exited = None;
    let status = loop {
        if check_operation(budget.cancel).is_err() {
            kill_and_reap(child);
            return Err(Error::Cancelled(output));
        }
        if exited.is_none() {
            match has_exited(child) {
                Ok(true) => exited = Some(Instant::now()),
                Ok(false) => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    kill_and_reap(child);
                    return Err(e.into());
                }
            }
        }
        let mut wait = Duration::from_millis(if pipes.iter().all(Option::is_none) {
            1
        } else {
            20
        });
        if let Some(when) = exited {
            if pipes.iter().all(Option::is_none) {
                break child.wait()?;
            }
            wait = delay
                .saturating_sub(when.elapsed())
                .min(Duration::from_millis(50));
            if wait.is_zero() {
                kill_and_reap(child);
                let status = child.wait()?;
                if !status.success() {
                    break status;
                }
                return Err(Error::WaitDelay);
            }
        }
        if budget.cancel.is_some() {
            wait = wait.min(Duration::from_millis(5));
        }
        let result = budget.remaining().and_then(|left| {
            read_ready(&mut pipes, &mut output, wait.min(left)).map_err(Error::from)
        });
        if output[0].len() + output[1].len() > budget.cap {
            kill_and_reap(child);
            return Err(
                io::Error::new(io::ErrorKind::FileTooLarge, "output limit exceeded").into(),
            );
        }
        if let Err(e) = result {
            kill_and_reap(child);
            return Err(e);
        }
    };
    let [stdout, stderr] = output;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn kill_and_reap(child: &mut std::process::Child) {
    // SAFETY: process_group(0) made this unreaped child the leader of its own group.
    if unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) } != 0 {
        let _ = child.kill();
    }
    let _ = child.wait();
}

// Each pipe has a single reader. Read once per readiness event so a descendant
// retaining a writer cannot strand a thread in read_to_end after the child exits.
fn read_ready(
    pipes: &mut [Option<io::PipeReader>; 2],
    output: &mut [Vec<u8>; 2],
    wait: Duration,
) -> io::Result<()> {
    let mut fds = pipes.each_ref().map(|pipe| libc::pollfd {
        fd: pipe.as_ref().map_or(-1, AsRawFd::as_raw_fd),
        events: libc::POLLIN,
        revents: 0,
    });
    // SAFETY: both entries are initialized and their readers live through poll.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, wait.as_millis().max(1) as i32) };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
        return Ok(());
    }
    for (i, fd) in fds.iter().enumerate() {
        if fd.revents == 0 {
            continue;
        }
        let mut buf = [0; 16384];
        if let Some(pipe) = pipes[i].as_mut() {
            match pipe.read(&mut buf) {
                Ok(0) => pipes[i] = None,
                Ok(n) => output[i].extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}
