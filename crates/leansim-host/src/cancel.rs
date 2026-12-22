use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
static STOP_WORKERS: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn cancel(signal: libc::c_int) {
    if INTERRUPTED.swap(true, Ordering::Relaxed) {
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
        // atomics and _exit. Its address is valid for the process lifetime.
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
