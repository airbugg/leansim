#![cfg(debug_assertions)]
#![allow(clippy::disallowed_methods)]
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_leansim");
struct Test(PathBuf);
impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Test {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "queue-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let t = Self(path.canonicalize().unwrap());
        t.write(
            "queue.json",
            json!({"maxSims":1,"settleSeconds":0,"calmSeconds":0}),
        );
        t.write(
            "host.json",
            json!({"pressure":1,"freeDiskMb":90000,"booted":[]}),
        );
        t
    }
    fn write(&self, file: &str, v: Value) {
        fs::write(self.0.join(file), v.to_string()).unwrap()
    }
    fn cmd(&self, words: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.current_dir(&self.0)
            .env_remove("LEANSIM_QUEUE_ID")
            .env("LEANSIM_QUEUE_TEST_DIR", &self.0)
            .arg("queue")
            .args(words);
        c
    }
    fn check(&self, args: &[&str], code: i32) -> Output {
        let out = self.cmd(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn acquire(&self, ttl: &str) -> String {
        String::from_utf8(
            self.check(
                &["acquire", "--project", "a", "--ttl", ttl, "--wait", "2s"],
                0,
            )
            .stdout,
        )
        .unwrap()
        .trim()
        .into()
    }
    fn run(&self, name: &str, script: &str) -> Child {
        self.cmd(&[
            "run",
            "--project",
            name,
            "--wait",
            "12s",
            "--max-time",
            "15s",
            "--",
            "/bin/sh",
            "-c",
            script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.0.join("state.json")).unwrap_or_default())
            .unwrap_or(Value::Null)
    }
    fn status(&self) -> Value {
        serde_json::from_slice(&self.check(&["status", "--json"], 0).stdout).unwrap()
    }
    fn entry(&self, project: &str, state: &str) -> String {
        let mut id = None;
        until(|| {
            id = self.state()["entries"]
                .as_array()
                .and_then(|v| {
                    v.iter()
                        .find(|e| e["project"] == project && e["state"][state].is_object())
                })
                .map(|e| e["id"].as_str().unwrap().to_string());
            id.is_some()
        });
        id.unwrap()
    }
}

#[track_caller]
fn until(mut yes: impl FnMut() -> bool) {
    let start = Instant::now();
    while !yes() {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "condition timed out"
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}
fn signal(c: &Child, sig: i32) {
    // SAFETY: this test owns the unreaped child.
    assert_eq!(unsafe { libc::kill(c.id() as i32, sig) }, 0);
}
fn finish(mut c: Child, code: i32) {
    drop(c.stdin.take());
    until(|| c.try_wait().unwrap().is_some());
    assert_eq!(c.wait().unwrap().code(), Some(code));
}

#[test]
fn closed_standard_descriptors() {
    let t = Test::new();
    for redirect in ["<&-", ">&-", "2>&-"] {
        let status = Command::new("/bin/sh")
            .args([
                "-c",
                &format!(r#"exec "$1" queue run --project a -- /usr/bin/true {redirect}"#),
                "sh",
                BIN,
            ])
            .env_remove("LEANSIM_QUEUE_ID")
            .env("LEANSIM_QUEUE_TEST_DIR", &t.0)
            .status()
            .unwrap();
        assert!(status.success(), "{redirect}");
    }
}

#[test]
fn results_and_privacy() {
    let t = Test::new();
    for (cmd, code) in [
        ("exit 42", 42),
        ("kill -TERM $$", 143),
        ("kill -PIPE $$", 141),
    ] {
        t.check(&["run", "--project", "a", "--", "/bin/sh", "-c", cmd], code);
    }
    for (cmd, code) in [("/nonexistent/tool", 127), ("/", 126)] {
        let o = t.check(&["run", "--project", "a", "--", cmd], code);
        assert!(!String::from_utf8_lossy(&o.stderr).contains("/nonexistent"));
    }
    assert_eq!(t.status()["finished"][0]["exitCode"], 42);
    for file in ["state.json", "events.jsonl"] {
        let data = fs::read_to_string(t.0.join(file)).unwrap();
        assert!(!data.contains("exit 42") && !data.contains("/bin/sh"));
    }
}

#[test]
fn status_names_what_a_finished_job_leaves_running() {
    let t = Test::new();
    let job = |script| t.check(&["run", "--project", "a", "--", "/bin/sh", "-c", script], 0);
    job("/bin/sleep 0.2");
    assert_eq!(t.status()["left"], json!([]));
    // Its parent is gone at once.
    job("(/bin/sleep 60 >/dev/null 2>&1 & echo $! > pid); /bin/sleep 0.3");
    let pid: i32 = fs::read_to_string(t.0.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let left = t.status()["left"].clone();
    // SAFETY: the process that this test's job started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert_eq!(left[0]["project"], "a");
    assert_eq!(left[0]["processes"][0]["name"], "sleep");
    assert_eq!(left[0]["processes"][0]["pid"], pid);
    until(|| t.status()["left"] == json!([]));
    let events = fs::read_to_string(t.0.join("events.jsonl")).unwrap();
    assert_eq!(events.matches("\"event\":\"left\"").count(), 1);
}

#[test]
fn limits_and_timeouts() {
    let t = Test::new();
    t.check(
        &[
            "run",
            "--project",
            "a",
            "--max-time",
            "100ms",
            "--",
            "/bin/sleep",
            "20",
        ],
        124,
    );
    let o = t.check(
        &[
            "run",
            "--project",
            "a",
            "--sims",
            "2",
            "--wait",
            "1ns",
            "--",
            "/usr/bin/true",
        ],
        65,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("maxSims"));
    let id = t.acquire("1m");
    t.check(
        &[
            "run",
            "--project",
            "b",
            "--wait",
            "80ms",
            "--",
            "/usr/bin/true",
        ],
        75,
    );
    t.check(&["release", &id], 0);
    t.check(&["release", &id], 1);
}

#[test]
fn renew_can_give_back_simulators_but_not_take_more() {
    let t = Test::new();
    t.write("queue.json", json!({"maxSims":3,"settleSeconds":0}));
    let args = ["acquire", "--project", "a", "--sims", "3", "--ttl", "1m"];
    let id = String::from_utf8(t.check(&args, 0).stdout).unwrap();
    let id = id.trim();
    let two = [
        "run",
        "--project",
        "b",
        "--sims",
        "2",
        "--wait",
        "60ms",
        "--",
        "/usr/bin/true",
    ];
    let out = t.check(&two, 75);
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "leansim: waiting: simulator limit\nleansim: gave up waiting: simulator limit\n"
    );
    t.check(&["renew", id, "--sims", "1"], 0);
    t.check(&two, 0);
    t.check(&["renew", id, "--sims", "3"], 0);
    assert_eq!(t.status()["grants"][0]["needs"]["sims"], 1);
}

#[test]
fn expiry() {
    let t = Test::new();
    let id = t.acquire("500ms");
    t.check(&["renew", &id], 0);
    until(|| t.status()["grants"] == json!([]));
    t.check(&["renew", &id], 1);
    assert!(
        fs::read_to_string(t.0.join("events.jsonl"))
            .unwrap()
            .contains("expired")
    );
}

#[test]
fn fifo_and_cancel() {
    let t = Test::new();
    let id = t.acquire("1m");
    let first = t.run("first", "echo first >> order; read x; exit 0");
    let running = t.entry("first", "waiting");
    let second = t.run("second", "echo second >> order");
    t.entry("second", "waiting");
    let third = t.run("third", "echo third >> order");
    let waiting = t.entry("third", "waiting");
    t.check(&["cancel", &waiting], 0);
    finish(third, 130);
    assert_eq!(t.state()["finished"][0]["exitCode"], 130);
    t.check(&["release", &id], 0);
    until(|| t.0.join("order").exists());
    assert_eq!(t.status()["grants"][0]["id"], running);
    t.check(&["cancel", &running], 0);
    let mut first = first;
    until(|| first.try_wait().unwrap().is_some());
    finish(first, 130);
    finish(second, 0);
    assert_eq!(
        fs::read_to_string(t.0.join("order")).unwrap(),
        "first\nsecond\n"
    );
}

#[test]
fn supervisor_killed_waiting() {
    let t = Test::new();
    let id = t.acquire("1m");
    let mut c = t.run("b", "echo ran");
    t.entry("b", "waiting");
    c.kill().unwrap();
    let mut out = String::new();
    c.wait().unwrap();
    c.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert!(out.is_empty());
    t.check(&["release", &id], 0);
    assert_eq!(t.state()["entries"], json!([]));
}

#[test]
fn supervisor_killed_after_grant_and_during_job() {
    for phase in 0..3 {
        let t = Test::new();
        let mut c = t.run("a", "echo started; echo ready > ready; read x; exit 0");
        let input = c.stdin.take().unwrap();
        let id = t.entry("a", "granted");
        if phase == 1 {
            c.stdout.as_mut().unwrap().read_exact(&mut [0; 1]).unwrap();
        }
        if phase == 2 {
            until(|| t.0.join("ready").exists())
        }
        c.kill().unwrap();
        c.wait().unwrap();
        // The rename is visible before the supervisor writes the byte.
        until(|| t.0.join("ready").exists() || t.status()["grants"] == json!([]));
        if !t.0.join("ready").exists() {
            assert_eq!(phase, 0);
            t.acquire("1m");
            continue;
        }
        let pid = t.status()["grants"][0]["pid"].as_i64().unwrap();
        let out = t.check(&["cancel", &id], 1);
        assert!(String::from_utf8_lossy(&out.stderr).contains(&pid.to_string()));
        t.check(
            &[
                "acquire",
                "--project",
                "b",
                "--ttl",
                "1m",
                "--wait",
                "100ms",
            ],
            75,
        );
        drop(input);
        t.acquire("1m");
    }
}

#[test]
fn racing() {
    let t = Test::new();
    let jobs: Vec<_> = (0..20)
        .map(|i| {
            t.run(
                &format!("p{i}"),
                "mkdir busy || exit 9; echo ran >> count; rmdir busy",
            )
        })
        .collect();
    for job in jobs {
        finish(job, 0)
    }
    assert_eq!(
        fs::read_to_string(t.0.join("count"))
            .unwrap()
            .lines()
            .count(),
        20
    );
    assert_eq!(t.state()["counters"]["grants"], 20);
}

#[test]
fn cancelled_stopped_child_is_reaped() {
    let t = Test::new();
    t.acquire("1m");
    let mut c = t.run("b", "exit 1");
    t.entry("b", "waiting");
    signal(&c, libc::SIGSTOP);
    let pid = t.state()["entries"][1]["state"]["waiting"]["child"]["pid"]
        .as_i64()
        .unwrap() as i32;
    // SAFETY: the held child belongs to this test's waiting job.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    signal(&c, libc::SIGTERM);
    signal(&c, libc::SIGCONT);
    let start = Instant::now();
    while c.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(2) {
            // SAFETY: resume the stopped child for cleanup on failure.
            unsafe { libc::kill(pid, libc::SIGCONT) };
            c.wait().unwrap();
            panic!("stopped child blocked cancellation");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    finish(c, 130);
}

#[test]
fn stopped_waiter() {
    let t = Test::new();
    let id = t.acquire("1m");
    let c = t.run("b", "exit 3");
    t.entry("b", "waiting");
    let lock = fs::File::open(&t.0).unwrap();
    lock.lock().unwrap();
    signal(&c, libc::SIGSTOP);
    let mut state = t.state();
    state["entries"][1]["heartbeatAt"] = 0.into();
    t.write("state.json", state);
    drop(lock);
    t.check(&["release", &id], 0);
    let next = t.acquire("1m");
    signal(&c, libc::SIGCONT);
    t.check(&["release", &next], 0);
    finish(c, 3);
}

#[test]
fn nested_and_environment() {
    let t = Test::new();
    for (args, code) in [
        (
            vec!["run", "--project", "b", "--", "/bin/sh", "-c", "exit 6"],
            6,
        ),
        (
            vec!["run", "--project", "b", "--sims", "2", "--", "/bin/sh"],
            1,
        ),
        (vec!["acquire", "--project", "b", "--ttl", "1m"], 1),
        (
            vec!["run", "--project", "b", "--max-time", "1s", "--", "/bin/sh"],
            1,
        ),
    ] {
        let mut outer = vec![
            "run",
            "--project",
            "a",
            "--max-time",
            "2s",
            "--",
            BIN,
            "queue",
        ];
        outer.extend(args);
        t.check(&outer, code);
    }
    let out = t
        .cmd(&[
            "run",
            "--project",
            "a",
            "--",
            "/bin/sh",
            "-c",
            "printf %s \"$TZ\"",
        ])
        .env("TZ", "UTC0")
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"UTC0");
    assert_eq!(t.state()["counters"]["grants"], 5);
}

#[test]
fn signals() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let t = Test::new();
        let mut c = t.run("a", "echo ready > ready; exec /bin/sleep 20");
        until(|| t.0.join("ready").exists());
        signal(&c, sig);
        until(|| c.try_wait().unwrap().is_some());
        finish(c, 128 + sig);
        assert_eq!(t.state()["entries"], json!([]));
    }
}

#[test]
fn an_interrupted_wait_is_a_cancellation_and_nohup_still_works() {
    use std::os::unix::process::CommandExt;
    let t = Test::new();
    let id = t.acquire("1m");
    let c = t.run("b", "exit 0");
    t.entry("b", "waiting");
    signal(&c, libc::SIGTERM);
    finish(c, 130);
    assert_eq!(t.state()["counters"]["refusals"], json!({"cancelled":1}));
    let mut cmd = t.cmd(&[
        "run",
        "--project",
        "c",
        "--",
        "/bin/sh",
        "-c",
        "kill -HUP $$; exit 4",
    ]);
    // SAFETY: signal is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let c = cmd.spawn().unwrap();
    t.entry("c", "waiting");
    signal(&c, libc::SIGHUP);
    t.check(&["release", &id], 0);
    finish(c, 4);
}

#[test]
fn bad_state_and_policy() {
    let t = Test::new();
    t.acquire("1m");
    let mut future = t.state();
    future["version"] = 2.into();
    for data in [future.to_string(), "{".to_owned()] {
        fs::write(t.0.join("state.json"), &data).unwrap();
        let out = t.check(
            &["run", "--project", "b", "--", "/bin/sh", "-c", "echo ran"],
            1,
        );
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("state.json") && error.contains("Delete only"));
        assert_eq!(fs::read_to_string(t.0.join("state.json")).unwrap(), data);
    }
    let t = Test::new();
    fs::remove_file(t.0.join("queue.json")).unwrap();
    fs::create_dir(t.0.join("queue.json")).unwrap();
    t.check(&["acquire", "--project", "a", "--ttl", "1s"], 1);
}

#[test]
fn reboot_and_pid_reuse() {
    let t = Test::new();
    let id = t.acquire("1m");
    let mut state = t.state();
    state["bootSession"] = "other".into();
    t.write("state.json", state);
    t.check(&["renew", &id], 1);
    assert_eq!(t.state()["counters"]["grants"], 1);
    let mut state = t.state();
    let pid = std::process::id();
    let o = json!({"pid":pid,"start":[0,0]});
    state["entries"] = json!([{"id":"old","project":"a","seq":0,"needs":{"sims":1,"memoryMb":1,"diskGb":0,"background":false,"alone":false},"queuedAt":0,"heartbeatAt":0,"waited":{},"state":{"granted":{"owner":o,"child":o,"at":0,"wallAt":[0,0],"cancelled":false}}}]);
    t.write("state.json", state);
    t.acquire("1m");
    assert_eq!(t.state()["counters"]["grants"], 2);
    assert!(
        fs::read_to_string(t.0.join("events.jsonl"))
            .unwrap()
            .contains("lost")
    );
}

#[test]
fn second_signal_keeps_supervising() {
    let t = Test::new();
    let mut c=t.run("a","trap 'echo int > int' INT; trap 'exit 7' TERM; echo ready > ready; while :; do read x; done");
    until(|| t.0.join("ready").exists());
    signal(&c, libc::SIGINT);
    until(|| t.0.join("int").exists());
    signal(&c, libc::SIGTERM);
    until(|| c.try_wait().unwrap().is_some());
    finish(c, 7);
    assert_eq!(t.status()["finished"][0]["exitCode"], 7);
}

#[test]
fn status_and_policy_change() {
    let t = Test::new();
    t.write(
        "host.json",
        json!({"pressure":1,"freeDiskMb":80000,"booted":[{"kind":"emulator","memoryMb":1500}]}),
    );
    let c = t.run("b", "exit 2");
    t.entry("b", "waiting");
    let before = fs::read(t.0.join("state.json")).unwrap();
    let status = t.status();
    assert_eq!(status["waiting"][0]["reason"], "simulator limit");
    assert_eq!(status["outside"], 1);
    assert_eq!(status["measuredMb"], 1500);
    assert_eq!(fs::read(t.0.join("state.json")).unwrap(), before);
    t.write("next", json!({"memoryBudgetMb":500}));
    fs::rename(t.0.join("next"), t.0.join("queue.json")).unwrap();
    finish(c, 65);
    assert_eq!(t.state()["finished"][0]["exitCode"], 65);
}

#[test]
fn stop_kills_remaining_group_after_leader_exit() {
    let t = Test::new();
    let mut c = t.run(
        "a",
        "(trap '' TERM; echo ready > ready; exec /bin/sleep 20) & wait",
    );
    let id = t.entry("a", "granted");
    until(|| t.0.join("ready").exists());
    let start = Instant::now();
    t.check(&["cancel", &id], 0);
    while c.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(16));
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(c.wait().unwrap().code(), Some(130));
    assert!(start.elapsed() >= Duration::from_secs(10));
    // Only the descendant could still hold this writer.
    let mut out = String::new();
    c.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert!(start.elapsed() < Duration::from_secs(17));
}

impl Test {
    fn submit(&self, script: &str) -> Value {
        let out = self.check(
            &[
                "submit",
                "--json",
                "--project",
                "b",
                "--wait",
                "5s",
                "--max-time",
                "12s",
                "--",
                "/bin/sh",
                "-c",
                script,
            ],
            0,
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn finished(&self, id: &str, code: i32) {
        until(|| {
            self.status()["finished"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["id"] == id && e["exitCode"] == code)
        });
    }
}

#[test]
fn submit_detaches_while_waiting() {
    use std::os::unix::{fs::MetadataExt, process::CommandExt};
    let t = Test::new();
    let lease = t.acquire("1m");
    let mut shell = Command::new("/bin/sh").current_dir(&t.0)
        .env_remove("LEANSIM_QUEUE_ID").env("LEANSIM_QUEUE_TEST_DIR",&t.0)
        .args(["-c",r#"
        "$1" queue submit --project b --wait 10s -- /bin/sh -c 'echo out; echo err >&2; exit 37' 9>&1 || exit 1
        exec 1>&-
        trap ':' HUP INT
        echo ready > ready
        while :; do read x; done
        "#,"sh",BIN])
        .process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut pipe = shell.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).unwrap();
        text
    });
    until(|| t.0.join("ready").exists() && reader.is_finished());
    let id = t.entry("b", "waiting");
    let log = t.0.join(format!("logs/{id}.log"));
    assert_eq!(reader.join().unwrap(), format!("{id} {}\n", log.display()));
    assert_eq!(log.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        log.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    for sig in [libc::SIGHUP, libc::SIGINT] {
        // SAFETY: the shell leads a new process group owned by this test.
        assert_eq!(unsafe { libc::kill(-(shell.id() as i32), sig) }, 0);
    }
    shell.kill().unwrap();
    shell.wait().unwrap();
    t.check(&["release", &lease], 0);
    t.finished(&id, 37);
    assert_eq!(
        fs::read_to_string(log).unwrap(),
        "leansim: waiting: simulator limit\nout\nerr\n"
    );
}

#[test]
fn submit_refusal_fast_exit_and_cancel() {
    let t = Test::new();
    t.check(
        &[
            "submit",
            "--project",
            "b",
            "--sims",
            "2",
            "--",
            "/usr/bin/true",
        ],
        65,
    );
    t.check(
        &[
            "run",
            "--worker-id",
            "../bad",
            "--project",
            "a",
            "--",
            "/usr/bin/true",
        ],
        1,
    );
    assert!(!t.0.join("logs").exists());
    assert_eq!(t.state()["counters"]["refusals"]["too_big"], 1);
    let events = fs::read_to_string(t.0.join("events.jsonl")).unwrap();
    let event: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(event["event"], "refused");
    assert_eq!(event["exitCode"], 65);
    t.check(
        &[
            "run",
            "--project",
            "a",
            "--",
            BIN,
            "queue",
            "submit",
            "--project",
            "b",
            "--",
            "/usr/bin/true",
        ],
        1,
    );
    assert!(!t.0.join("logs").exists());
    let fast = t.submit("exit 9");
    t.finished(fast["id"].as_str().unwrap(), 9);
    let running = t.submit("exec /bin/sleep 15");
    let id = running["id"].as_str().unwrap();
    assert_eq!(t.entry("b", "granted"), id);
    t.check(&["cancel", id], 0);
    t.finished(id, 130);
}

#[test]
fn submit_prunes_only_old_job_logs() {
    use std::os::unix::fs::symlink;
    let t = Test::new();
    let active = t.submit("exec /bin/sleep 15");
    let logs = t.0.join("logs");
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86400);
    for name in [
        "a-b-c.log",
        "foreign.log",
        "a-b-c.log.old",
        active["log"].as_str().unwrap(),
    ] {
        fs::File::options()
            .create(true)
            .append(true)
            .open(logs.join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    symlink("foreign.log", logs.join("a-b-d.log")).unwrap();
    fs::create_dir(logs.join("a-b-e.log")).unwrap();
    fs::File::open(logs.join("a-b-e.log"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    let next = t.submit("exit 0");
    let id = active["id"].as_str().unwrap();
    t.check(&["cancel", id], 0);
    t.finished(id, 130);
    t.finished(next["id"].as_str().unwrap(), 0);
    assert!(!logs.join("a-b-c.log").exists());
    assert!(logs.join("a-b-d.log").is_symlink());
    assert!(logs.join("a-b-e.log").is_dir());
    for name in [
        "foreign.log",
        "a-b-c.log.old",
        active["log"].as_str().unwrap(),
    ] {
        assert!(logs.join(name).is_file());
    }
}

#[test]
fn metrics_follow_grants_and_release() {
    use std::os::unix::fs::MetadataExt;
    let t = Test::new();
    let path = t.0.join("queue.prom");
    t.write("queue.json", json!({"metricsFile":path,"settleSeconds":0}));
    let id = t.acquire("1m");
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o644);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("mac_sim_leases{project=\"a\"} 1\n")
    );
    t.check(&["release", &id], 0);
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains("project=\"a\""));
    assert!(text.contains("mac_sim_leases{project=\"other\"} 0\n"));
    assert!(text.contains("mac_sim_grants_total 1\n"));
    assert!(t.status()["metricsError"].is_null());
}

#[test]
fn metrics_failures_are_visible_and_do_not_block_jobs() {
    let t = Test::new();
    let foreign = t.0.join("foreign.prom");
    fs::write(&foreign, "other\n").unwrap();
    let link = t.0.join("link.prom");
    std::os::unix::fs::symlink(&foreign, &link).unwrap();
    for path in [
        &foreign,
        &link,
        &t.0.join("bad.txt"),
        &t.0.join("missing/a.prom"),
        &PathBuf::from("relative.prom"),
    ] {
        t.write("queue.json", json!({"metricsFile":path,"settleSeconds":0}));
        t.check(&["run", "--project", "a", "--", "/usr/bin/true"], 0);
        assert!(t.status()["metricsError"].is_string());
        assert_eq!(t.state()["entries"], json!([]));
    }
    assert_eq!(fs::read_to_string(foreign).unwrap(), "other\n");
    assert!(link.is_symlink());
    assert!(!t.0.join("bad.txt").exists() && !t.0.join("relative.prom").exists());
}

#[test]
fn metrics_refresh_on_waiter_heartbeat() {
    let t = Test::new();
    let path = t.0.join("jobs.prom");
    t.write(
        "queue.json",
        json!({"metricsFile":path,"maxSims":1,"settleSeconds":0}),
    );
    let lease = t.acquire("1m");
    let job = t.submit("exit 4");
    let lock = fs::File::open(&t.0).unwrap();
    lock.lock().unwrap();
    let mut state = t.state();
    let heartbeat = &mut state["entries"][1]["heartbeatAt"];
    *heartbeat = heartbeat.as_u64().unwrap().saturating_sub(16).into();
    t.write("state.json", state);
    fs::remove_file(&path).unwrap();
    drop(lock);
    until(|| {
        fs::read_to_string(&path).is_ok_and(|s| s.contains("sim_jobs_waiting{reason=\"full\"} 1"))
    });
    t.check(&["release", &lease], 0);
    t.finished(job["id"].as_str().unwrap(), 4);
}

#[test]
fn submit_timeout_while_waiting() {
    let t = Test::new();
    t.acquire("1m");
    let out = t.check(
        &[
            "submit",
            "--project",
            "b",
            "--wait",
            "400ms",
            "--",
            "/usr/bin/true",
        ],
        0,
    );
    let id = String::from_utf8(out.stdout).unwrap();
    until(|| t.state()["entries"].as_array().unwrap().len() == 1);
    assert_eq!(
        t.state()["finished"][0]["id"],
        id.split_whitespace().next().unwrap()
    );
    assert_eq!(t.state()["finished"][0]["exitCode"], 75);
}

#[test]
fn submit_reports_worker_timeout_before_enrollment() {
    let t = Test::new();
    let out = t.check(
        &[
            "submit",
            "--project",
            "a",
            "--wait",
            "1ns",
            "--",
            "/usr/bin/true",
        ],
        75,
    );
    assert!(out.stdout.is_empty());
    assert_eq!(t.status()["grants"], json!([]));
    check_log_path(&t, &out);
}

fn check_log_path(t: &Test, out: &Output) {
    let log = fs::read_dir(t.0.join("logs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "the job ended before it was queued, see {}\n",
            log.display()
        )
    );
}

#[test]
fn submit_reports_worker_error_without_reading_log() {
    let t = Test::new();
    let lease = t.acquire("1m");
    t.check(&["release", &lease], 0);
    let mut state = t.state();
    state["nextSeq"] = u64::MAX.into();
    t.write("state.json", state);
    let out = t.check(&["submit", "--project", "a", "--", "/usr/bin/true"], 1);
    assert!(out.stdout.is_empty());
    check_log_path(&t, &out);
}

fn short_queue() -> Test {
    let t = Test::new();
    t.write(
        "queue.json",
        json!({"aloneShortMinutes":1,"drainMinutes":1,"settleSeconds":0}),
    );
    t
}

fn quiet(t: &Test, limit: &str, script: &str) -> Child {
    t.cmd(&[
        "run",
        "--project",
        "quiet",
        "--alone",
        "--hold",
        "--max-time",
        limit,
        "--wait",
        "5s",
        "--",
        "/bin/sh",
        "-c",
        script,
    ])
    .stdin(Stdio::piped())
    .spawn()
    .unwrap()
}

#[test]
fn short_run_without_waiters_records_rest_on_release() {
    let t = short_queue();
    finish(quiet(&t, "1m", ":"), 0);
    let state = t.state();
    assert_eq!(state["entries"], json!([]));
    assert_eq!(
        state["shortRestUntil"],
        state["tickAt"].as_u64().unwrap() + 60
    );
    t.write("queue.json", json!({"settleSeconds":0}));
    t.acquire("1m");
    assert!(t.state().get("shortRestUntil").is_none());
}

#[test]
fn alone_requires_a_limit_and_longer_runs_need_hours() {
    let t = short_queue();
    let out = t.check(
        &["run", "--project", "a", "--alone", "--", "/usr/bin/true"],
        1,
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("--max-time"));
    finish(quiet(&t, "61s", ":"), 65);
}

#[test]
fn short_run_waits_for_existing_work_and_holds_back_new_work() {
    let t = short_queue();
    let first = t.run("first", "read line || :");
    t.entry("first", "granted");
    let alone = quiet(&t, "1m", "read line || :");
    t.entry("quiet", "waiting");
    let last = t.run("last", "touch started");
    t.entry("last", "waiting");
    let s = t.status();
    assert_eq!(s["grants"][0]["project"], "first");
    assert_eq!(s["waiting"][0]["verdict"], "alone");
    assert_eq!(s["waiting"][1]["verdict"], "alone");
    finish(first, 0);
    t.entry("quiet", "granted");
    assert_eq!(t.status()["waiting"][0]["verdict"], "alone");
    assert!(!t.0.join("started").exists());
    finish(alone, 0);
    finish(last, 0);
    assert!(t.0.join("started").exists());
}

#[test]
fn short_timeout_and_command_death_free_the_grant() {
    for (limit, script, code) in [
        ("100ms", "exec /bin/sleep 20", 124),
        ("1m", "kill -TERM $$", 143),
    ] {
        let t = short_queue();
        finish(quiet(&t, limit, script), code);
        assert_eq!(t.state()["entries"], json!([]));
        assert!(t.state()["shortRestUntil"].is_u64());
        t.acquire("1m");
    }
}

#[test]
fn short_cancel_and_supervisor_loss_rest_after_the_child_exits() {
    for lost in [false, true] {
        let t = short_queue();
        let mut c = quiet(&t, "1m", "echo ready > ready; read line || :");
        let input = c.stdin.take().unwrap();
        let id = t.entry("quiet", "granted");
        until(|| t.0.join("ready").exists());
        if lost {
            c.kill().unwrap();
            c.wait().unwrap();
            assert_eq!(t.status()["grants"][0]["id"], id);
            assert!(t.state().get("shortRestUntil").is_none());
        } else {
            t.check(&["cancel", &id], 0);
            finish(c, 130);
        }
        drop(input);
        t.acquire("1m");
        assert_eq!(t.status()["grants"].as_array().unwrap().len(), 1);
        assert!(t.state()["shortRestUntil"].is_u64());
    }
}

impl Test {
    fn grow(&self, id: &str, wait: &str) -> Child {
        self.cmd(&["grow", id, "--sims", "1", "--wait", wait])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn two_places(&self) {
        self.write(
            "queue.json",
            json!({"maxSims":2,"settleSeconds":0,"calmSeconds":0}),
        );
    }
}

fn grown(c: Child, id: &str) {
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, format!("{id}\n").as_bytes());
}

#[test]
fn grow_keeps_position_and_adds_to_the_renewed_grant_atomically() {
    let t = Test::new();
    t.two_places();
    let id = t.acquire("1m");
    let other = t.acquire("1m");
    let later = t.run("later", "read line || :");
    t.entry("later", "waiting");
    let grow = t.grow(&id, "5s");
    until(|| t.state()["entries"][0]["grow"].is_object());
    let status = t.status();
    assert_eq!(status["waiting"][0]["id"], id);
    assert_eq!(status["waiting"][0]["grow"], true);
    assert_eq!(status["grants"][0]["needs"]["sims"], 1);
    t.check(&["renew", &id], 0);
    let before = t.state()["entries"][0].clone();
    t.check(&["release", &other], 0);
    grown(grow, &id);
    let mut after = t.state()["entries"][0].clone();
    let grant = after["state"]["granted"].as_object_mut().unwrap();
    assert_eq!(grant.remove("grown").unwrap()[0][2], 1);
    assert_eq!(after["state"], before["state"]);
    assert_eq!(after["seq"], before["seq"]);
    assert!(after.get("grow").is_none());
    assert_eq!(after["needs"]["sims"], 2);
    assert_eq!(after["needs"]["memoryMb"], 1900);
    assert_eq!(after["needs"]["diskGb"], 4);
    assert_eq!(t.status()["waiting"][0]["project"], "later");
    t.check(&["release", &id], 0);
    finish(later, 0);
}

#[test]
fn growth_cannot_claim_an_earlier_outside_boot() {
    let t = Test::new();
    t.write("queue.json", json!({"maxSims":3,"settleSeconds":0}));
    let id = t.acquire("1m");
    let mut state = t.state();
    state["entries"][0]["state"]["granted"]["wallAt"] = json!([100, 0]);
    t.write("state.json", state);
    t.write(
        "host.json",
        json!({"pressure":1,"freeDiskMb":90000,"booted":[
            {"kind":"simulator","started":[102,0],"memoryMb":950},
            {"kind":"emulator","started":[105,0],"memoryMb":2000}
        ]}),
    );
    grown(t.grow(&id, "5s"), &id);
    assert_eq!(t.status()["outside"], 1);
    t.check(&["renew", &id, "--sims", "1"], 0);
    assert_eq!(t.status()["outside"], 1);
    let state = t.state();
    assert!(
        state["entries"][0]["state"]["granted"]
            .get("grown")
            .is_none()
    );
}

#[test]
fn growth_keeps_a_host_only_reservation() {
    let t = Test::new();
    t.check(
        &[
            "acquire",
            "--project",
            "a",
            "--sims",
            "0",
            "--memory",
            "2048",
            "--disk",
            "10",
            "--ttl",
            "1m",
        ],
        0,
    );
    let id = t.entry("a", "granted");
    let before = t.state();
    grown(t.grow(&id, "5s"), &id);
    let after = t.state();
    let entry = &after["entries"][0];
    assert_eq!(entry["needs"]["memoryMb"], 2998);
    assert_eq!(entry["needs"]["diskGb"], 12);
    assert_eq!(
        entry["state"]["granted"]["expiresAt"],
        before["entries"][0]["state"]["granted"]["expiresAt"]
    );
}

#[test]
fn pending_growth_prevents_giving_back_the_last_place() {
    let t = Test::new();
    t.two_places();
    let id = t.acquire("1m");
    let other = t.acquire("1m");
    let grow = t.grow(&id, "5s");
    until(|| t.state()["entries"][0]["grow"].is_object());
    t.check(&["renew", &id, "--sims", "0"], 1);
    assert_eq!(t.state()["entries"][0]["needs"]["sims"], 1);
    t.check(&["release", &other], 0);
    grown(grow, &id);
}

#[test]
fn first_moves_a_waiting_job_ahead_and_refuses_a_running_one() {
    let t = Test::new();
    t.write("queue.json", json!({"maxSims":1,"settleSeconds":0}));
    let now = t.run("now", "read line || :");
    let running = t.entry("now", "granted");
    let early = t.run("early", "echo early >> order");
    t.entry("early", "waiting");
    let urgent = t.run("urgent", "echo urgent >> order");
    let id = t.entry("urgent", "waiting");
    t.check(&["first", &running], 1);
    t.check(&["first", &id], 0);
    finish(now, 0);
    finish(urgent, 0);
    finish(early, 0);
    assert_eq!(
        fs::read_to_string(t.0.join("order")).unwrap(),
        "urgent\nearly\n"
    );
}

#[test]
fn alone_holds_nobody_back_unless_asked() {
    let t = short_queue();
    let first = t.run("first", "read line || :");
    t.entry("first", "granted");
    let alone = t
        .cmd(&[
            "run",
            "--project",
            "quiet",
            "--alone",
            "--max-time",
            "30s",
            "--wait",
            "5s",
            "--",
            "/usr/bin/true",
        ])
        .spawn()
        .unwrap();
    t.entry("quiet", "waiting");
    finish(t.run("later", "touch started"), 0);
    assert!(t.0.join("started").exists());
    t.entry("quiet", "waiting");
    finish(first, 0);
    finish(alone, 0);
    let out = t.check(
        &["run", "--project", "a", "--hold", "--", "/usr/bin/true"],
        1,
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("--alone"));
}

#[test]
fn grow_from_zero_yields_to_alone_and_reuses_the_id() {
    let t = Test::new();
    t.write(
        "queue.json",
        json!({"maxSims":2,"settleSeconds":0,"aloneShortMinutes":1}),
    );
    t.check(
        &["acquire", "--project", "a", "--background", "--ttl", "1m"],
        0,
    );
    let id = t.entry("a", "granted");
    let seq = t.state()["entries"][0]["seq"].clone();
    t.check(&["renew", &id, "--sims", "0"], 0);
    let alone = t
        .cmd(&[
            "run",
            "--project",
            "quiet",
            "--alone",
            "--hold",
            "--max-time",
            "30s",
            "--wait",
            "5s",
            "--",
            "/bin/sh",
            "-c",
            "read line || :",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    t.entry("quiet", "waiting");
    let grow = t.grow(&id, "5s");
    t.entry("quiet", "granted");
    assert_eq!(t.entry("a", "waiting"), id);
    assert_eq!(t.status()["grants"].as_array().unwrap().len(), 1);
    finish(alone, 0);
    grown(grow, &id);
    assert_eq!(t.state()["entries"][0]["seq"], seq);
    t.check(&["renew", &id], 0);
}

#[test]
fn grow_timeout_cancel_and_kill_leave_only_retained_places() {
    for keep in [true, false] {
        for sig in [0, libc::SIGTERM, libc::SIGINT, libc::SIGKILL] {
            let t = Test::new();
            t.two_places();
            let id = t.acquire("1m");
            if !keep {
                t.check(&["renew", &id, "--sims", "0"], 0);
            }
            t.write(
                "host.json",
                json!({"pressure":2,"freeDiskMb":90000,"booted":[]}),
            );
            if sig == 0 {
                let out = t.check(&["grow", &id, "--sims", "1", "--wait", "100ms"], 75);
                assert!(out.stdout.is_empty());
                assert!(String::from_utf8_lossy(&out.stderr).contains("memory pressure"));
            } else {
                let mut c = t.grow(&id, "5s");
                until(|| t.status()["waiting"][0]["id"] == id);
                signal(&c, sig);
                if sig == libc::SIGKILL {
                    c.wait().unwrap();
                } else {
                    finish(c, 130);
                }
            }
            let status = t.status();
            assert_eq!(status["waiting"], json!([]));
            assert_eq!(
                status["grants"].as_array().unwrap().len(),
                usize::from(keep)
            );
            if keep {
                assert_eq!(status["grants"][0]["needs"]["sims"], 1);
                t.check(&["renew", &id], 0);
            }
        }
    }
}

#[test]
fn grow_checks_the_total_and_fails_if_the_grant_ends() {
    let t = Test::new();
    let id = t.acquire("1m");
    let out = t.check(&["grow", &id, "--sims", "1"], 65);
    assert!(String::from_utf8_lossy(&out.stderr).contains("maxSims"));
    t.two_places();
    let expiring = t.acquire("1s");
    let c = t.grow(&expiring, "5s");
    until(|| t.state()["entries"][1]["grow"].is_object());
    finish(c, 1);
    assert_eq!(t.status()["waiting"], json!([]));
    assert_eq!(t.status()["grants"][0]["id"], id);
    assert_eq!(t.status()["grants"][0]["needs"]["sims"], 1);
}

#[test]
fn competing_grows_can_time_out_and_release_independently() {
    let t = Test::new();
    t.two_places();
    let a = t.acquire("1m");
    let b = t.acquire("1m");
    let first = t.grow(&a, "1s");
    let second = t.grow(&b, "5s");
    until(|| t.status()["waiting"].as_array().unwrap().len() == 2);
    finish(first, 75);
    assert_eq!(t.status()["grants"].as_array().unwrap().len(), 2);
    t.check(&["release", &a], 0);
    grown(second, &b);
    assert_eq!(t.status()["grants"][0]["needs"]["sims"], 2);
}

#[test]
fn only_one_grow_can_wait_and_cancel_keeps_the_grant() {
    let t = Test::new();
    t.two_places();
    let id = t.acquire("1m");
    t.acquire("1m");
    let c = t.grow(&id, "5s");
    until(|| t.state()["entries"][0]["grow"].is_object());
    t.check(&["grow", &id, "--sims", "1", "--wait", "1s"], 1);
    t.check(&["cancel", &id], 0);
    finish(c, 130);
    t.check(&["renew", &id], 0);
    let c = t.grow(&id, "5s");
    until(|| t.state()["entries"][0]["grow"].is_object());
    t.check(&["release", &id], 0);
    finish(c, 1);
    assert_eq!(t.status()["waiting"], json!([]));
}

#[test]
fn closed_output_neither_stops_a_waiting_job_nor_keeps_a_place() {
    let t = Test::new();
    let id = t.acquire("1m");
    let mut job = t
        .cmd(&[
            "run",
            "--project",
            "job",
            "--wait",
            "8s",
            "--",
            "/usr/bin/touch",
            "ran",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Closed before the first message about waiting.
    drop(job.stderr.take());
    t.entry("job", "waiting");
    std::thread::sleep(Duration::from_millis(100));
    t.check(&["release", &id], 0);
    finish(job, 0);
    assert!(t.0.join("ran").exists());

    let mut acquire = t
        .cmd(&["acquire", "--project", "b", "--ttl", "1m"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(acquire.stdout.take());
    finish(acquire, 1);
    assert_eq!(t.state()["entries"], json!([]));
}

#[test]
fn status_ends_quietly_when_nobody_reads_on() {
    let t = Test::new();
    t.acquire("1m");
    for words in [&["status"][..], &["status", "--json"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = t.cmd(words).stdout(writer).output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    }
}

#[test]
fn grow_with_closed_output_ends_with_its_grant() {
    let t = Test::new();
    t.two_places();
    let id = t.acquire("2s");
    let mut grow = t.grow(&id, "5s");
    drop(grow.stdout.take());
    finish(grow, 1);
    assert_eq!(t.status()["grants"][0]["needs"]["sims"], 2);
    until(|| t.status()["grants"].as_array().unwrap().is_empty());
}

#[test]
fn a_guarded_service_that_does_not_answer_holds_back_new_jobs() {
    use std::io::Write;
    let t = Test::new();
    let service = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/health", service.local_addr().unwrap());
    t.write(
        "queue.json",
        json!({"maxSims":1,"settleSeconds":0,"calmSeconds":0,"newer":1}),
    );
    t.write(
        "limits.json",
        json!({"guardUrl":url,"guardMs":200,"guardCalmSeconds":0,"newer":1}),
    );
    let mut job = t.run("held", "exit 0"); // it connects, but gets no answer
    let status =
        || -> Value { serde_json::from_slice(&t.check(&["status", "--json"], 0).stdout).unwrap() };
    let end = Instant::now() + Duration::from_secs(10);
    while status()["waiting"][0]["verdict"] != "guard" {
        assert!(Instant::now() < end, "{}", status());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(job.try_wait().unwrap().is_none());
    let state = fs::read_to_string(t.0.join("state.json")).unwrap();
    assert!(!state.contains("guard"), "{state}");
    std::thread::spawn(move || {
        for s in service.incoming() {
            let mut s = s.unwrap();
            let _ = s.read(&mut [0; 200]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
        }
    });
    assert!(job.wait().unwrap().success());
}

#[test]
fn a_guarded_service_that_stays_down_does_not_close_the_queue() {
    let t = Test::new();
    let service = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/health", service.local_addr().unwrap());
    drop(service);
    t.write(
        "limits.json",
        json!({"guardUrl":url,"guardMs":200,"guardMaxSeconds":2}),
    );
    let mut job = t.run("held", "exit 0");
    let start = Instant::now();
    assert!(job.wait().unwrap().success());
    assert!(start.elapsed() >= Duration::from_secs(1));
    let status = t.check(&["status"], 0);
    assert!(String::from_utf8_lossy(&status.stdout).contains("down too long"));
}

#[test]
fn status_takes_a_reading_when_nobody_has() {
    let t = Test::new();
    t.write("limits.json", json!({"maxBusyPercent":98}));
    t.check(&["status"], 0);
    assert!(t.0.join("guard/state.json").exists());
}
