use super::{Labels, ManagedLabel, Report, Session, command_error};
use crate::{Error, Result};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const RETRIES: [u64; 8] = [100, 200, 400, 800, 1600, 3200, 6400, 8000];

fn transient(e: &Error) -> bool {
    match e {
        Error::Timeout { .. } => true,
        Error::Simctl { status, output, .. } => {
            status == "exit status 124"
                || output.contains("Domain is tearing down")
                || output.contains("code=124")
        }
        _ => false,
    }
}
fn parse_disabled(output: &str) -> Labels {
    output
        .lines()
        .filter_map(|line| {
            let (label, rest) = line.split_once('"')?.1.split_once('"')?;
            let val = rest.split_once("=>")?.1.trim();
            (val.starts_with("disabled") || val.starts_with("true")).then(|| label.into())
        })
        .collect()
}
fn parse_list(output: &str) -> Labels {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let label = fields.nth(2)?;
            (label != "Label" && fields.next().is_none()).then(|| label.into())
        })
        .collect()
}
impl Session<'_> {
    pub(super) fn spawn(&self, args: &[&str]) -> Result<Vec<u8>> {
        if !matches!(args.first(), Some(&"print-disabled" | &"list")) {
            self.check_pin()?;
        }
        let mut cmd = vec!["spawn", &self.device.udid, "launchctl"];
        cmd.extend_from_slice(args);
        self.run(&cmd, self.timeouts.spawn)
    }
    fn read(&self, args: &[&str]) -> Result<String> {
        let mut delays = RETRIES.into_iter();
        loop {
            match self.spawn(args) {
                Ok(out) => return Ok(String::from_utf8_lossy(&out).into_owned()),
                Err(e) => {
                    if transient(&e)
                        && let Some(ms) = delays.next()
                    {
                        let wait = Duration::from_millis(ms);
                        if self.pause(wait).is_ok() && !self.limit(self.timeouts.spawn).is_zero() {
                            continue;
                        }
                    }
                    return Err(command_error(&format!("launchctl {}", args[0]), e));
                }
            }
        }
    }
    pub(crate) fn disabled(&self) -> Result<Labels> {
        Ok(parse_disabled(&self.read(&["print-disabled", "system"])?))
    }
    pub(super) fn loaded(&self) -> Result<Labels> {
        Ok(parse_list(&self.read(&["list"])?))
    }
    pub(super) fn state(&self) -> Result<(Labels, Labels)> {
        thread::scope(|s| {
            let loaded = s.spawn(|| self.loaded());
            let disabled = self.disabled()?;
            Ok((disabled, loaded.join().unwrap()?))
        })
    }
    fn transition(&self, verb: &str, label: &ManagedLabel, live: bool) -> Result<()> {
        let target = format!("system/{label}");
        self.spawn(&[verb, &target])
            .map_err(|e| command_error(&format!("{verb} {label}"), e))?;
        if live && verb == "disable" {
            match self.spawn(&["bootout", &target]) {
                Ok(_) => {}
                Err(Error::Simctl { status, .. }) if status == "exit status 3" => {}
                Err(e) => return Err(command_error(&format!("bootout {label}"), e)),
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        &self,
        disable: &[ManagedLabel],
        enable: &[ManagedLabel],
        live: bool,
        report: Report,
    ) -> Result<()> {
        let mut pending: Vec<_> = disable
            .iter()
            .map(|l| ("disable", l))
            .chain(enable.iter().map(|l| ("enable", l)))
            .collect();
        let total = pending.len();
        let mut done = 0;
        let mut failures = vec![];
        // Go retries failed transitions for three passes. The settling filter applies to reads.
        for pass in 1..=3 {
            if pending.is_empty() {
                return Ok(());
            }
            if pass > 1 {
                report(&format!(
                    "  retrying {} failed services (pass {pass}/3)...",
                    pending.len()
                ));
                self.pause(Duration::from_millis(RETRIES[pass - 2]))?;
            }
            self.require_state("Booted")?;
            failures.clear();
            let mut failed = vec![];
            let next = AtomicUsize::new(0);
            thread::scope(|s| {
                let (tx, rx) = mpsc::channel();
                for _ in 0..8.min(pending.len()) {
                    let (tx, next, jobs) = (tx.clone(), &next, &pending);
                    s.spawn(move || {
                        while let Some(&(verb, label)) =
                            jobs.get(next.fetch_add(1, Ordering::Relaxed))
                        {
                            if self.check_cancelled().is_err()
                                || self.limit(self.timeouts.spawn).is_zero()
                            {
                                break;
                            }
                            let result = self.transition(verb, label, live);
                            tx.send(((verb, label), result)).unwrap();
                        }
                    });
                }
                drop(tx);
                for (job, result) in rx {
                    if let Err(e) = result {
                        failed.push(job);
                        failures.push(e.to_string());
                    } else {
                        done += 1;
                        if done == total || done % 20 == 0 {
                            report(&format!("  {done}/{total} services updated"))
                        }
                    }
                }
            });
            if let Err(e) = self.check_cancelled() {
                return Err(Error::Other(format!(
                    "{}/{total} launchctl transitions incomplete: {e}",
                    total - done
                )));
            }
            if self.limit(self.timeouts.spawn).is_zero() {
                return Err(Error::Other(format!(
                    "{}/{total} launchctl transitions incomplete: context deadline exceeded",
                    total - done
                )));
            }
            pending = failed;
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Other(format!(
                "{}/{total} launchctl transitions failed after 3 passes: {}",
                pending.len(),
                failures.join("; ")
            )))
        }
    }
}

#[test]
fn launchd_formats() {
    assert_eq!(
        parse_disabled(
            r#"
    "a" => true
    "b" => disabled;
    "c" => false
    "d" => enabled
    "broken => true
    "#
        ),
        Labels::from(["a".into(), "b".into()])
    );
    assert_eq!(
        parse_list("PID\tStatus\tLabel\n123 0 a\n- 0 b\ngarbage\n- 0 x y"),
        Labels::from(["a".into(), "b".into()])
    );
}

#[test]
fn read_backoff_covers_go_window() {
    assert_eq!(RETRIES[0], 100);
    assert!(RETRIES.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(RETRIES.iter().sum::<u64>() >= 15000);
}
