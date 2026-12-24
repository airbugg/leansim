use std::{
    io,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
static STOP_WORKERS: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

static SUPERVISING: AtomicBool = AtomicBool::new(false);
static SIGNALS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn supervise() -> io::Result<()> {
    SUPERVISING.store(true, Ordering::Relaxed);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let mut old = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: reads the current disposition into old, which is read only on success.
        let ignored = unsafe {
            if libc::sigaction(signal, std::ptr::null(), old.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            old.assume_init().sa_sigaction == libc::SIG_IGN
        };
        // Keep what nohup and a shell's `&` set up.
        if !ignored {
            install(&[signal])?;
        }
    }
    // An inherited SIG_IGN would let the kernel reap the leader behind us.
    // SAFETY: install the default disposition and an empty signal mask.
    unsafe {
        if libc::signal(libc::SIGCHLD, libc::SIG_DFL) == libc::SIG_ERR
            || libc::sigprocmask(libc::SIG_SETMASK, &0, std::ptr::null_mut()) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn take_signals() -> u32 {
    SIGNALS.swap(0, Ordering::Relaxed)
}

// A single atomic snapshot prevents mixing a previous serial with a new PID.
static EMULATOR: AtomicU64 = AtomicU64::new(0);

pub fn preparing(port: u16, pid: u32) {
    EMULATOR.store(u64::from(port) << 32 | u64::from(pid), Ordering::Relaxed);
}

fn report_emulator() {
    let value = EMULATOR.load(Ordering::Relaxed);
    if value == 0 {
        return;
    }
    // Build backwards in fixed storage. No formatting, allocation or stdio
    // locks in the signal handler. At most 10 digits per number.
    let mut buf = [b'\n'; 48];
    let mut pos = buf.len() - 1;
    for (mut n, prefix) in [
        (value as u32, b" pid ".as_slice()),
        ((value >> 32) as u32, b"emulator-".as_slice()),
    ] {
        loop {
            pos -= 1;
            buf[pos] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        for &byte in prefix.iter().rev() {
            pos -= 1;
            buf[pos] = byte;
        }
    }
    let message = &buf[pos..];
    // SAFETY: write is async-signal-safe and the stack slice spans the byte count.
    unsafe {
        libc::write(libc::STDERR_FILENO, message.as_ptr().cast(), message.len());
    }
}

extern "C" fn cancel(signal: libc::c_int) {
    if SUPERVISING.load(Ordering::Relaxed) {
        SIGNALS.fetch_or(1 << signal, Ordering::Relaxed);
        INTERRUPTED.store(true, Ordering::Relaxed);
        return;
    }
    if INTERRUPTED.swap(true, Ordering::Relaxed) {
        report_emulator();
        // SAFETY: _exit is async-signal-safe. A second interrupt forces immediate exit.
        unsafe { libc::_exit(128 + signal) }
    }
}

pub fn install_signal_handlers() -> io::Result<()> {
    install(&[libc::SIGINT, libc::SIGTERM])
}
pub fn handle_hangup() -> io::Result<()> {
    install(&[libc::SIGHUP])
}
fn install(signals: &[libc::c_int]) -> io::Result<()> {
    for &signal in signals {
        // SAFETY: cancel has the C signal-handler ABI and only uses lock-free
        // atomics, stack storage, write and _exit. Its address is valid for the process lifetime.
        if unsafe { libc::signal(signal, cancel as *const () as libc::sighandler_t) }
            == libc::SIG_ERR
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Stop a pending refresh when leaving interactive top, including a normal quit.
pub fn stop_workers() {
    STOP_WORKERS.store(true, Ordering::Relaxed);
}

pub fn check_interrupted() -> io::Result<()> {
    check(INTERRUPTED.load(Ordering::Relaxed))
}

thread_local! {
    static CLEANUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Only the synchronous rollback/restore caller may outlive the first interrupt.
// Keep the signal latched for other workers, the exit status and a second interrupt.
pub fn cleanup<T>(run: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            CLEANUP.set(self.0);
        }
    }
    let _reset = Reset(CLEANUP.replace(true));
    run()
}

pub fn check_cancelled() -> io::Result<()> {
    if !CLEANUP.get() {
        check_interrupted()?;
    }
    check(STOP_WORKERS.load(Ordering::Relaxed))
}

fn check(stopped: bool) -> io::Result<()> {
    if stopped {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "context canceled",
        ));
    }
    Ok(())
}

pub fn check_operation(cancel: Option<&AtomicBool>) -> io::Result<()> {
    check_cancelled()?;
    check(cancel.is_some_and(|c| c.load(Ordering::Acquire)))
}
pub fn pause(duration: Duration) -> io::Result<()> {
    pause_operation(duration, None)
}
pub fn pause_operation(duration: Duration, cancel: Option<&AtomicBool>) -> io::Result<()> {
    let end = Instant::now() + duration;
    loop {
        check_operation(cancel)?;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_interrupt_prints_active_serial_and_pid() {
        const CHILD: &str = "LEANSIM_TEST_PREPARE_SECOND_INTERRUPT";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cancel::tests::second_interrupt_prints_active_serial_and_pid",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(128 + libc::SIGINT));
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("emulator-5556 pid 7890"));
            return;
        }
        install_signal_handlers().unwrap();
        preparing(5556, 7890);
        // SAFETY: the isolated subprocess sends both interrupts to itself.
        unsafe {
            libc::raise(libc::SIGINT);
            libc::raise(libc::SIGINT);
        }
        panic!("second interrupt returned");
    }
}
