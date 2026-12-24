use crate::{adb, launch};
use leansim_host::cancel;
use serde::Serialize;
use std::{
    io,
    time::{Duration, Instant},
};

pub(super) trait Clock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) -> io::Result<()> {
        cancel::pause(duration)
    }
}

#[derive(Debug, Serialize)]
pub struct Settle {
    pub dexopt: &'static str,
    pub dexopt_seconds: f64,
    pub quiet_seconds: f64,
    pub outcome: &'static str,
}

fn outcome(output: &[u8]) -> adb::Result<&'static str> {
    let text = std::str::from_utf8(output).map_err(|_| "invalid dexopt output")?;
    match text.lines().next_back() {
        Some("Job finished. See logs for details") => Ok("ART finished"),
        Some("Success") => Ok("legacy success"),
        Some(line) if line.starts_with("Job cancelled") => Err("dexopt cancelled"),
        Some("Job encountered a fatal error") => Err("dexopt fatal error"),
        Some("Failure") => Err("dexopt failure"),
        _ => Err("unexpected or truncated dexopt output"),
    }
}

pub(super) fn settle(
    clock: &impl Clock,
    budget: Duration,
    dexopt: impl FnOnce(Instant) -> adb::Result<Vec<u8>>,
    mut sample: impl FnMut() -> io::Result<(u64, f64)>,
) -> io::Result<Settle> {
    let start = clock.now();
    let end = launch::deadline(start, budget)?;
    let output = dexopt(end);
    cancel::check_cancelled()?;
    let now = clock.now();
    let seconds = now.duration_since(start).as_secs_f64();
    let result = if now >= end {
        Err("dexopt deadline exceeded")
    } else {
        output.and_then(|bytes| outcome(&bytes))
    };
    let failure = |e: &str| io::Error::other(format!("dexopt after {seconds:.2}s: {e}"));
    let dexopt = result.map_err(failure)?;
    let (identity, mut cpu) = sample()?;
    let mut last = clock.now();
    let mut quiet = Duration::ZERO;
    let outcome = loop {
        let left = end.saturating_duration_since(last);
        if left.is_zero() {
            break "deadline";
        }
        clock.sleep(left.min(Duration::from_secs(1)))?;
        if clock.now() >= end {
            break "deadline";
        }
        let (current, next) = sample()?;
        if current != identity || next < cpu {
            return Err(io::Error::other("qemu changed while settling"));
        }
        let now = clock.now();
        if now >= end {
            break "deadline";
        }
        let elapsed = now.duration_since(last);
        let cores = (next - cpu) / elapsed.as_secs_f64();
        if elapsed <= Duration::from_secs(3) && cores < 0.15 {
            quiet += elapsed;
            if quiet >= Duration::from_secs(30) {
                break "quiet";
            }
        } else {
            quiet = Duration::ZERO;
        }
        cpu = next;
        last = now;
    };
    Ok(Settle {
        dexopt,
        dexopt_seconds: seconds,
        quiet_seconds: quiet.as_secs_f64(),
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Time(Cell<Instant>);

    impl Clock for Time {
        fn now(&self) -> Instant {
            self.0.get()
        }

        fn sleep(&self, duration: Duration) -> io::Result<()> {
            self.0.set(self.now() + duration);
            Ok(())
        }
    }

    #[test]
    fn dexopt_requires_a_known_final_line() {
        assert!(outcome(b"begin\r\nJob finished. See logs for details\r\n").is_ok());
        assert!(outcome(b"Success\n").is_ok());
        for text in [
            "Job cancelled by user",
            "Job encountered a fatal error",
            "Failure",
            "unknown",
            "",
            "Job finished. See logs for detail",
            "Success\nother",
            "Success\n\n",
        ] {
            assert!(outcome(text.as_bytes()).is_err());
        }
    }

    #[test]
    fn dexopt_timeout_and_transport_failure_abort_before_sampling() {
        let time = Time(Cell::new(Instant::now()));
        for timeout in [false, true] {
            let result = settle(
                &time,
                Duration::from_secs(5),
                |_| {
                    if timeout {
                        time.sleep(Duration::from_secs(5)).unwrap();
                        Ok(b"Success".to_vec())
                    } else {
                        Err("lost transport")
                    }
                },
                || panic!("sampled after failed dexopt"),
            );
            assert!(result.is_err());
        }
    }

    #[test]
    fn quiet_window_restarts_on_violation_or_gap() {
        let cases = [(false, false, 30), (true, false, 40), (false, true, 43)];
        for (busy, gap, expected) in cases {
            let start = Instant::now();
            let time = Time(Cell::new(start));
            let mut n = 0;
            let report = settle(
                &time,
                Duration::from_secs(60),
                |_| Ok(b"Success".to_vec()),
                || {
                    if gap && n == 10 {
                        time.sleep(Duration::from_secs(3))?;
                    }
                    let cpu = if busy && n >= 10 { 0.15 } else { 0.0 };
                    n += 1;
                    Ok((1, cpu))
                },
            )
            .unwrap();
            assert_eq!(time.now() - start, Duration::from_secs(expected));
            assert_eq!(report.outcome, "quiet");
            assert_eq!(report.quiet_seconds, 30.0);
        }
    }

    #[test]
    fn changed_process_fails_but_quiet_deadline_is_usable() {
        let start = Instant::now();
        let time = Time(Cell::new(start));
        let result = settle(
            &time,
            Duration::from_secs(40),
            |_| Ok(b"Success".to_vec()),
            || Ok(((time.now() - start).as_secs(), 0.0)),
        );
        assert!(result.is_err());
        let result = settle(
            &time,
            Duration::from_secs(40),
            |_| {
                time.sleep(Duration::from_secs(15)).unwrap();
                Ok(b"Success".to_vec())
            },
            || Ok((1, 0.0)),
        )
        .unwrap();
        assert_eq!(result.outcome, "deadline");
        assert_eq!(result.dexopt_seconds, 15.0);
        assert_eq!(time.now() - start, Duration::from_secs(41));
    }
}
