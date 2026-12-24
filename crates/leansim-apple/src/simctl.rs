//! Apple command construction and error reporting. The host runner owns child lifetimes.

use crate::{Error, Result, fs_writes};
#[cfg(test)]
use std::io::{self, Read};
#[cfg(test)]
use std::os::unix::process::CommandExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Stdio;
use std::process::{Command, ExitStatus, Output};
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod cache;
use leansim_host::runner::{self, Budget};
#[cfg(test)]
use runner::{WAIT_DELAY, has_exited};

use cache::{Cache, Selection};

/// The version of the selected Xcode, read from its bundle without starting a tool.
pub fn selected_xcode_version() -> Option<String> {
    Selection::current()?.version()
}

pub use leansim_host::cancel::*;

#[cfg(test)]
type Fake = Arc<dyn Fn(&str, &[&str]) -> Result<Vec<u8>> + Send + Sync>;

#[derive(Clone)]
#[cfg_attr(not(test), derive(Debug))]
pub struct Simctl {
    #[cfg(test)]
    fake: Option<(PathBuf, Fake)>,
    program: Arc<Mutex<Option<Cache>>>,
    deadline: Instant,
    spawn: Duration,
    cancel: Option<Arc<AtomicBool>>,
}

fn resolve_program(budget: &Budget, selection: Option<&Selection>) -> Result<PathBuf> {
    if let Some(path) = selection
        .as_ref()
        .and_then(|s| s.cached(&fs_writes::simctl_cache()?))
    {
        return Ok(path);
    }
    let mut cmd = Command::new("/usr/bin/xcrun");
    cmd.args(["-f", "simctl"]);
    let out = capture(cmd, false, budget)?;
    let result = list_stdout(out)?;
    let program = PathBuf::from(String::from_utf8_lossy(&result).trim());
    if !Selection::accepts(selection, &program) {
        return Err(Error::Other(
            "simctl list: invalid path returned by xcrun".into(),
        ));
    }
    if let Some(selection) = selection
        && let Ok(contents) = serde_json::to_vec(&Cache {
            selection: selection.clone(),
            program: program.clone(),
        })
    {
        let _ = fs_writes::cache_simctl(&contents);
    }
    Ok(program)
}

fn command(program: &Path, token: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    if !token.is_empty() {
        cmd.args(["--set", token]);
    }
    cmd.args(args);
    cmd
}

impl Default for Simctl {
    fn default() -> Self {
        Self::lazy(Duration::from_secs(600), Duration::from_secs(120))
    }
}

impl Simctl {
    pub fn lazy(boot: Duration, spawn: Duration) -> Self {
        Self {
            #[cfg(test)]
            fake: None,
            program: Arc::default(),
            cancel: None,
            deadline: Instant::now() + boot,
            spawn,
        }
    }

    #[cfg(test)]
    pub(crate) fn fake(
        root: &Path,
        run: impl Fn(&str, &[&str]) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            fake: Some((root.to_owned(), Arc::new(run))),
            ..Self::default()
        }
    }

    pub(crate) fn store_root(&self) -> &Path {
        #[cfg(test)]
        if let Some((root, _)) = &self.fake {
            return root;
        }
        Path::new("/private/var/tmp")
    }

    fn discovery_limit(&self) -> Duration {
        self.spawn
            .min(self.deadline.saturating_duration_since(Instant::now()))
    }

    pub fn ensure_available(&self) -> Result<()> {
        #[cfg(test)]
        if self.fake.is_some() {
            return Ok(());
        }
        self.program(&self.budget("-f simctl", self.discovery_limit()))
            .map(drop)
    }

    fn program(&self, budget: &Budget) -> Result<PathBuf> {
        self.selected_program(budget, Selection::current(), resolve_program)
    }

    pub fn bounded(&self, limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit,
            ..self.clone()
        }
    }

    pub(crate) fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }
    pub(crate) fn cancel_flag(&self) -> Option<&AtomicBool> {
        self.cancel.as_deref()
    }
    fn budget<'a>(&'a self, args: &'a str, limit: Duration) -> Budget<'a> {
        Budget {
            cancel: self.cancel_flag(),
            ..Budget::new(args, Some(limit))
        }
    }

    pub(crate) fn list_devices(&self, token: &str) -> Result<Vec<u8>> {
        #[cfg(test)]
        if let Some((_, run)) = &self.fake {
            return run(token, &["list", "devices", "-j"]);
        }
        let budget = self.budget("list devices -j", self.discovery_limit());
        let cmd = command(&self.program(&budget)?, token, &["list", "devices", "-j"]);
        list_stdout(capture(cmd, false, &budget)?)
    }

    /// Returns stdout alone on success. Failures include both streams.
    pub fn run(&self, token: &str, args: &[&str], timeout: Option<Duration>) -> Result<Vec<u8>> {
        self.execute(token, args, timeout, false)
    }

    /// Like Go's CombinedOutput: stderr and stdout share one pipe, in write order.
    /// On nonzero exit Error::Simctl carries the status and trimmed combined text.
    pub fn run_combined(
        &self,
        token: &str,
        args: &[&str],
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>> {
        self.execute(token, args, timeout, true)
    }

    fn execute(
        &self,
        token: &str,
        args: &[&str],
        timeout: Option<Duration>,
        combined: bool,
    ) -> Result<Vec<u8>> {
        #[cfg(test)]
        if let Some((_, run)) = &self.fake {
            return run(token, args);
        }
        let text = args.join(" ");
        let budget = self.budget(&text, timeout.unwrap_or_else(|| self.discovery_limit()));
        let cmd = command(&self.program(&budget)?, token, args);
        checked_output(cmd, combined, &budget)
    }
}

fn checked_output(cmd: Command, combined: bool, budget: &Budget) -> Result<Vec<u8>> {
    let mut out = capture(cmd, combined, budget)?;
    if !out.status.success() {
        out.stdout.extend(out.stderr);
        return Err(Error::Simctl {
            args: budget.args.into(),
            status: status_text(out.status),
            output: String::from_utf8_lossy(&out.stdout).trim().into(),
        });
    }
    Ok(out.stdout)
}

fn status_text(status: ExitStatus) -> String {
    match status.code() {
        Some(n) => format!("exit status {n}"),
        None if status.signal() == Some(libc::SIGKILL) => "signal: killed".into(),
        None => status.to_string(),
    }
}

fn list_stdout(out: Output) -> Result<Vec<u8>> {
    if out.status.success() {
        return Ok(out.stdout);
    }
    let mut message = format!("simctl list: {}", status_text(out.status));
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.trim().is_empty() {
        message.push_str(": ");
        message.push_str(stderr.trim());
    }
    if stderr.contains(r#"unable to find utility "simctl""#) {
        message.push_str(" (simctl ships with full Xcode, not the Command Line Tools; select one with `sudo xcode-select -s /Applications/Xcode.app`)");
    }
    Err(Error::Other(message))
}

fn captured<T>(result: runner::Result<T>, args: &str) -> Result<T> {
    match result {
        Ok(output) => Ok(output),
        Err(runner::Error::Io(e)) => Err(e.into()),
        Err(runner::Error::Timeout { seconds }) => Err(Error::Timeout {
            args: args.into(),
            seconds,
        }),
        Err(runner::Error::WaitDelay) => Err(Error::Other(
            "exec: WaitDelay expired before I/O complete".into(),
        )),
        Err(runner::Error::Cancelled(output)) => {
            if matches!(args, "-f simctl" | "list devices -j") {
                let detail = String::from_utf8_lossy(&output[1]);
                let suffix = if detail.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", detail.trim())
                };
                return Err(Error::Other(format!("simctl list: signal: killed{suffix}")));
            }
            let [mut stdout, stderr] = output;
            stdout.extend(stderr);
            Err(Error::Simctl {
                args: args.into(),
                status: "signal: killed".into(),
                output: String::from_utf8_lossy(&stdout).trim().into(),
            })
        }
    }
}

fn capture(cmd: Command, combined: bool, budget: &Budget) -> Result<Output> {
    captured(runner::capture(cmd, combined, budget), budget.args)
}

#[cfg(test)]
fn collect(
    child: &mut std::process::Child,
    pipes: [Option<io::PipeReader>; 2],
    budget: &Budget,
    delay: Duration,
) -> Result<Output> {
    captured(runner::collect(child, pipes, budget, delay), budget.args)
}

/// Read-only dirty-region breakdown for a simulator's sharingd.
pub(crate) fn footprint(pid: libc::pid_t) -> Option<String> {
    let mut cmd = Command::new("/usr/bin/footprint");
    cmd.arg("-p").arg(pid.to_string());
    // Bounded so a wedged footprint can't hang `measure`; a timeout reads as unknown.
    let budget = Budget::new("footprint", Some(Duration::from_secs(30)));
    let out = capture(cmd, false, &budget).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Compare only the test process with the host's tools. Neither runs in production.
#[cfg(test)]
pub(crate) fn accounting_reference(memory: bool) -> std::io::Result<String> {
    let id = std::process::id().to_string();
    let mut cmd = if memory {
        Command::new("/usr/bin/top")
    } else {
        Command::new("/bin/ps")
    };
    if memory {
        cmd.args(["-l", "1", "-stats", "pid,mem", "-pid", &id]);
    } else {
        cmd.args(["-p", &id, "-o", "%cpu="]);
    }
    let out = capture(cmd, false, &Budget::new("accounting", None)).map_err(io::Error::other)?;
    if !out.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[cfg(test)]
pub(crate) fn du_reference(path: &Path) -> Output {
    let mut cmd = Command::new("/usr/bin/du");
    cmd.arg("-sk").arg(path);
    capture(
        cmd,
        false,
        &Budget::new("du", Some(Duration::from_secs(30))),
    )
    .unwrap()
}

#[cfg(test)]
pub(crate) fn isolated(test: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", test, "--nocapture"]);
    cmd
}

#[cfg(test)]
pub(crate) fn run_isolated(cmd: Command) -> Result<()> {
    let out = checked_output(
        cmd,
        false,
        &Budget::new("test", Some(Duration::from_secs(10))),
    )?;
    assert!(String::from_utf8_lossy(&out).contains("1 passed"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_requires_a_working_tool_even_for_file_reads() {
        const MISSING: &str = "/nonexistent/leansim-test-missing-developer";
        if std::env::var("DEVELOPER_DIR").as_deref() != Ok(MISSING) {
            let mut cmd =
                isolated("simctl::tests::discovery_requires_a_working_tool_even_for_file_reads");
            cmd.env("DEVELOPER_DIR", MISSING);
            run_isolated(cmd).unwrap();
            return;
        }
        let e = crate::DeviceSets::default()
            .list(&Simctl::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains("simctl list:") && e.contains("xcrun"), "{e}");
    }

    #[test]
    fn set_precedes_subcommand() {
        for (token, want) in [
            ("", vec!["boot", "UDID"]),
            ("testing", vec!["--set", "testing", "boot", "UDID"]),
            ("/custom/set", vec!["--set", "/custom/set", "boot", "UDID"]),
        ] {
            let cmd = command(Path::new("simctl"), token, &["boot", "UDID"]);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), want);
        }
    }

    #[test]
    fn list_error_preserves_stderr_and_hints_only_for_missing_simctl() {
        for stderr in [
            "",
            " \n",
            "An error was encountered processing the command\n",
            r#"xcrun: error: unable to find utility "simctl", not a developer tool or in PATH"#,
        ] {
            let out = Output {
                status: ExitStatus::from_raw(72 << 8),
                stdout: b"ignored".to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            };
            let error = list_stdout(out).unwrap_err().to_string();
            assert!(error.starts_with("simctl list: exit status 72"));
            assert!(!error.contains("ignored"));
            assert!(error.contains(stderr.trim()));
            assert_eq!(
                error.contains("sudo xcode-select -s"),
                stderr.contains("unable to find")
            );
            if stderr.trim().is_empty() {
                assert_eq!(error, "simctl list: exit status 72");
            }
        }
    }

    // Reuse the test executable. No helper files, shell or simulator needed.
    fn helper(mode: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "simctl::tests::child", "--nocapture"])
            .env("LEANSIM_CHILD_TEST", mode);
        cmd
    }

    #[test]
    fn child() {
        use std::io::Write;
        match std::env::var("LEANSIM_CHILD_TEST").as_deref() {
            Ok("exit") => {
                io::stdout().write_all(b"one").unwrap();
                io::stdout().flush().unwrap();
                io::stderr().write_all(b"two").unwrap();
                io::stdout().write_all(b"three").unwrap();
                std::process::exit(124);
            }
            Ok("flood") => {
                io::stderr().write_all(&vec![b'x'; 1 << 20]).unwrap();
                io::stdout().write_all(b"done").unwrap();
            }
            Ok("orphan") => {
                let mut child = helper("sleep").spawn().unwrap();
                println!("grandchild={}", child.id());
                io::stdout().flush().unwrap();
                if child.try_wait().unwrap().is_none() {
                    std::process::exit(0)
                }
            }
            Ok("parent") => {
                let mut child = helper("sleep").spawn().unwrap();
                child.wait().unwrap();
            }
            Ok("sleep") => std::thread::sleep(Duration::from_secs(10)),
            _ => (),
        }
    }

    #[test]
    fn superseding_one_pass_reaps_only_its_child() {
        let cancel = Arc::new(AtomicBool::new(false));
        let tool = Simctl::default();
        let pass = tool
            .clone()
            .with_cancel(cancel.clone())
            .bounded(Duration::from_secs(5));
        let mut child = helper("sleep")
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = io::PipeReader::from(std::os::fd::OwnedFd::from(child.stdout.take().unwrap()));
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Release);
        });
        let start = Instant::now();
        let err = collect(
            &mut child,
            [Some(reader), None],
            &pass.budget("spawn", Duration::from_secs(5)),
            WAIT_DELAY,
        )
        .unwrap_err();
        sender.join().unwrap();
        assert!(matches!(err,Error::Simctl{status,..} if status=="signal: killed"));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(child.try_wait().unwrap().is_some());
        check_cancelled().unwrap();
        assert!(
            checked_output(
                helper("ok"),
                false,
                &tool.budget("spawn", Duration::from_secs(3))
            )
            .is_ok()
        );
    }

    #[test]
    fn combined_failure_in_write_order() {
        let out = capture(helper("exit"), true, &Budget::new("", None)).unwrap();
        assert_eq!(out.status.code(), Some(124));
        assert!(out.stdout.ends_with(b"onetwothree"));
    }

    #[test]
    fn drains_stderr_concurrently_without_corrupting_stdout() {
        let out = capture(
            helper("flood"),
            false,
            &Budget::new("", Some(Duration::from_secs(3))),
        )
        .unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout).unwrap().contains("done"));
        assert_eq!(out.stderr.len(), 1 << 20);
    }

    #[test]
    fn writer_kept_open_after_success_does_not_hang() {
        let (reader, _inherited) = io::pipe().unwrap();
        let mut child = helper("ok")
            .process_group(0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let budget = Budget::new("spawn", Some(Duration::from_secs(3)));
        let err = collect(
            &mut child,
            [Some(reader), None],
            &budget,
            Duration::from_millis(30),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "exec: WaitDelay expired before I/O complete"
        );
    }

    #[test]
    fn zero_timeout_does_not_start_a_command() {
        let time = Budget::new("spawn", Some(Duration::ZERO));
        assert!(matches!(
            capture(Command::new("/nonexistent"), false, &time),
            Err(Error::Timeout { .. })
        ));
    }

    #[test]
    fn timeout_bounds_inherited_writers() {
        let start = Instant::now();
        let err = capture(
            helper("parent"),
            true,
            &Budget::new("spawn", Some(Duration::from_millis(150))),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Timeout { .. }));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn cancellation_after_parent_exit_closes_descendant_pipe() {
        let (mut reader, writer) = io::pipe().unwrap();
        let mut child = helper("orphan")
            .process_group(0)
            .stdout(writer)
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !has_exited(&child).unwrap() {
            assert!(start.elapsed() < Duration::from_secs(4));
            std::thread::sleep(Duration::from_millis(5));
        }
        let cancelled = AtomicBool::new(true);
        let budget = Budget {
            cancel: Some(&cancelled),
            ..Budget::new("spawn", None)
        };
        assert!(collect(&mut child, [None, None], &budget, WAIT_DELAY).is_err());
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        assert!(text.contains("grandchild="));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn held_pipe_cannot_block_past_deadline() {
        for combined in [false, true] {
            let (reader, _held) = io::pipe().unwrap();
            let (other, writer) = io::pipe().unwrap();
            drop(writer);
            let mut child = helper("ok")
                .process_group(0)
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let budget = Budget::new("spawn", Some(Duration::from_millis(50)));
            let err = collect(
                &mut child,
                [Some(reader), (!combined).then_some(other)],
                &budget,
                WAIT_DELAY,
            )
            .unwrap_err();
            assert!(matches!(err, Error::Timeout { .. }));
        }
    }
    #[test]
    fn discovery_timeouts_cover_resolution_and_list() {
        let tool = Simctl::lazy(Duration::ZERO, Duration::from_secs(1));
        assert!(
            matches!(tool.program(&Budget::new("test",None)),Err(Error::Timeout{args,..}) if args=="-f simctl")
        );
        let tool = Simctl::default();
        assert!(
            matches!(tool.run("",&["list","devices","-j"],Some(Duration::ZERO)),Err(Error::Timeout{args,..}) if args=="list devices -j")
        );
    }

    #[test]
    fn child_environment_is_filtered() {
        if std::env::var_os("LEANSIM_TEST_FILTER").is_some() {
            assert!(std::env::var_os("SIMCTL_CHILD_TEST").is_none());
            assert!(std::env::var_os("DYLD_TEST").is_none());
            assert_eq!(std::env::var("DEVELOPER_DIR").unwrap(), "/fake/test");
            return;
        }
        let mut cmd = isolated("simctl::tests::child_environment_is_filtered");
        cmd.env("LEANSIM_TEST_FILTER", "1")
            .env("SIMCTL_CHILD_TEST", "test")
            .env("DYLD_TEST", "test")
            .env("DEVELOPER_DIR", "/fake/test");
        run_isolated(cmd).unwrap();
    }

    #[test]
    fn signals_cancel_and_reap() {
        const MODE: &str = "LEANSIM_TEST_SIGNAL";
        let child = || isolated("simctl::tests::signals_cancel_and_reap");
        let Ok(mode) = std::env::var(MODE) else {
            let run = |mode: &str| {
                let mut cmd = child();
                cmd.env(MODE, mode);
                run_isolated(cmd)
            };
            for mode in ["int", "term", "list", "quit", "inherited"] {
                run(mode).unwrap();
            }
            let err = run("double").unwrap_err();
            assert!(matches!(err,Error::Simctl{status,..} if status=="exit status 130"));
            return;
        };
        if mode == "hold" {
            std::thread::sleep(Duration::from_secs(5));
            return;
        }
        install_signal_handlers().unwrap();
        let signal = if mode == "term" {
            libc::SIGTERM
        } else {
            libc::SIGINT
        };
        let raise = move || {
            // SAFETY: signal is SIGINT or SIGTERM, sent only to this isolated test.
            assert_eq!(unsafe { libc::raise(signal) }, 0);
        };
        if mode == "double" {
            raise();
            raise();
            panic!("second interrupt did not exit");
        }
        let quit = mode == "quit";
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            if quit { stop_workers() } else { raise() }
        });
        let combined = mode == "int";
        let args = if combined { "spawn" } else { "list devices -j" };
        let budget = Budget::new(args, Some(Duration::from_secs(3)));
        let err = if mode == "inherited" {
            let (reader, _held) = io::pipe().unwrap();
            let mut done = helper("ok")
                .process_group(0)
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            collect(&mut done, [Some(reader), None], &budget, WAIT_DELAY).unwrap_err()
        } else {
            let mut cmd = child();
            cmd.env(MODE, "hold");
            checked_output(cmd, combined, &budget).unwrap_err()
        };
        sender.join().unwrap();
        assert_eq!(check_interrupted().is_ok(), quit);
        assert!(check_cancelled().is_err());
        if mode == "int" {
            assert!(matches!(err,Error::Simctl{status,..} if status=="signal: killed"));
        } else {
            assert_eq!(err.to_string(), "simctl list: signal: killed");
        }
        // SAFETY: this isolated test starts exactly one child and discards its status.
        assert_eq!(
            unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        let temp = crate::fs_writes::fixtures::Temp::new();
        assert!(crate::fs_writes::save_profile(&temp.0.join("profile"), b"{}").is_err());
        assert_eq!(std::fs::read_dir(temp.0.as_path()).unwrap().count(), 0);
    }
}
