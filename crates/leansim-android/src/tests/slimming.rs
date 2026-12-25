use super::*;
use std::collections::BTreeMap;

const A: &str = "com.android.bips";
const B: &str = "com.android.music";
const USER: &str = "com.android.stk";

#[derive(PartialEq)]
enum Fault {
    None,
    Interrupt,
    RejectFirst,
    BadChangeOutput,
    MidLineMarker,
    BadDump,
    ForgedMarker,
    ConcurrentChange,
    IgnoreFirst,
    LosePut,
    LoseDelete,
    RejectMarkerDelete,
    LoseMarkerDelete,
    BadFlush,
    BadSync,
}

pub(crate) struct Device {
    packages: BTreeMap<&'static str, u8>,
    journal: String,
    disk: String,
    pub(crate) marker: String,
    fault: Fault,
    flushes: usize,
    requests: Vec<String>,
}

impl Device {
    pub(crate) fn new() -> Self {
        Self {
            packages: BTreeMap::from([(A, 0), (B, 1), (USER, 3)]),
            journal: "null".into(),
            disk: "null".into(),
            marker: "null".into(),
            fault: Fault::None,
            flushes: 0,
            requests: Vec::new(),
        }
    }

    // Use the same version, transport selection and second lookup as measure.
    // Each service needs fresh connections, but all see the same guest state.
    fn run(&mut self, f: &Fixture, action: SlimAction) -> io::Result<SlimReport> {
        thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel::<UnixStream>();
            scope.spawn(move || {
                while let Ok(stream) = rx.recv() {
                    let mut first = Some(stream);
                    let accept = || {
                        first
                            .take()
                            .unwrap_or_else(|| rx.recv_timeout(Duration::from_secs(3)).unwrap())
                    };
                    let mut stream = handshake(accept, Scenario::Good).unwrap();
                    let mut size = [0; 4];
                    stream.read_exact(&mut size).unwrap();
                    let len = usize::from_str_radix(std::str::from_utf8(&size).unwrap(), 16);
                    let mut bytes = vec![0; len.unwrap()];
                    stream.read_exact(&mut bytes).unwrap();
                    let service = std::str::from_utf8(&bytes).unwrap();
                    let body = service.strip_prefix("shell:").unwrap();
                    if let Some(out) = self.reply(body) {
                        stream.write_all(b"OKAY").unwrap();
                        if self.fault == Fault::BadChangeOutput && out.starts_with("Package ") {
                            stream.write_all(&[0xff]).unwrap();
                        }
                        stream.write_all(out.as_bytes()).unwrap();
                    }
                }
            });
            let addr = SocketAddr::from(([127, 0, 0, 1], 55555));
            f.paths.slim("two", &action, addr, |_, _| {
                let (client, server) = UnixStream::pair()?;
                server.set_read_timeout(Some(Duration::from_secs(3)))?;
                tx.send(server).unwrap();
                Ok(client)
            })
        })
    }

    pub(crate) fn prepared(&mut self) {
        self.packages.insert(A, 3);
        self.packages.insert(B, 3);
        self.journal = format!("v2:applied:{A}=0,{B}=1");
        self.marker = "v1:2".into();
    }

    pub(crate) fn reject_first_change(&mut self) {
        self.fault = Fault::RejectFirst;
    }

    pub(crate) fn reply(&mut self, body: &str) -> Option<String> {
        self.requests.push(body.to_owned());
        let mut out = String::new();
        let mut parts = body.split("; ");
        while let Some(command) = parts.next() {
            assert_eq!(parts.next(), Some("s=$?"));
            assert_eq!(parts.next(), Some("echo"));
            let echo = parts.next().unwrap().strip_prefix("echo ").unwrap();
            let marker = echo.strip_suffix("$s").unwrap();
            let mut code = 0;
            let fields: Vec<_> = command.split_ascii_whitespace().collect();
            match fields.as_slice() {
                ["settings", "get", "global", "leansim_prepared"] => {
                    out.push_str(&format!("{}\n", self.marker));
                }
                ["settings", "put", "global", "leansim_prepared", value] => {
                    self.marker = (*value).into();
                }
                ["settings", "delete", "global", "leansim_prepared"] => {
                    let rows = usize::from(self.marker != "null");
                    if self.fault != Fault::LoseMarkerDelete {
                        self.marker = "null".into();
                    }
                    if self.fault == Fault::RejectMarkerDelete {
                        code = 1;
                    }
                    out.push_str(&format!("Deleted {rows} rows\n"));
                }
                ["settings", "get", "global", "leansim_slim"] => {
                    out.push_str(&format!("{}\n", self.journal));
                }
                ["settings", "put", "global", "leansim_slim", value] => {
                    if self.fault != Fault::LosePut {
                        self.journal = (*value).into();
                    }
                }
                ["settings", "delete", "global", "leansim_slim"] => {
                    if self.fault != Fault::LoseDelete {
                        self.journal = "null".into();
                    }
                    out.push_str("Deleted 1 rows\n");
                }
                ["pm", "list", "packages", "-s", flag, "--user", "0"] => {
                    for (name, &value) in &self.packages {
                        if (value <= 1) == (*flag == "-e") {
                            out.push_str(&format!("package:{name}\n"));
                        }
                    }
                }
                ["dumpsys", "package", name] => {
                    let n = self.packages[*name];
                    if self.fault == Fault::BadDump && *name == B {
                        code = 1;
                    }
                    out.push_str(&format!("Packages:\n  Package [{name}] (abc):\n"));
                    if self.fault == Fault::ForgedMarker && *name == A {
                        out.push_str("    versionName=1.0\n__LS_P0:0\n");
                    }
                    out.push_str(&format!("    User 0: installed=true enabled={n}\n"));
                }
                ["pm", verb, "--user", "0", name] => {
                    assert_ne!(*name, USER);
                    assert!(self.journal.contains(&format!("{name}=")));
                    let (value, label) = match *verb {
                        "disable-user" => (3, "disabled-user"),
                        "default-state" => (0, "default"),
                        "enable" => (1, "enabled"),
                        _ => panic!("unexpected change {command}"),
                    };
                    let phase = if value == 3 { "applying" } else { "restoring" };
                    assert!(self.journal.starts_with(&format!("v2:{phase}:")));
                    if self.fault == Fault::MidLineMarker && *name == B {
                        out.push_str(&format!("Failure{marker}1\n"));
                        continue;
                    }
                    if self.fault == Fault::RejectFirst && *name == A {
                        code = 1;
                    } else {
                        if self.fault != Fault::IgnoreFirst || *name != A {
                            *self.packages.get_mut(*name).unwrap() = value;
                        }
                        if self.fault == Fault::Interrupt {
                            return None;
                        }
                        out.push_str(&format!("Package {name} new state: {label}\n"));
                    }
                }
                ["sleep", "3" | "11"] => {}
                ["sync"] if self.fault == Fault::BadSync => code = 1,
                ["sync"] => self.disk = self.journal.clone(),
                ["pm", "wait-for-background-handler", "--timeout", "30000"] => {
                    self.flushes += 1;
                    if self.fault == Fault::ConcurrentChange {
                        // Same parsed journal, different bytes.
                        let (head, entries) = self.journal.rsplit_once(':').unwrap();
                        let (a, b) = entries.split_once(',').unwrap();
                        self.journal = format!("{head}:{b},{a}");
                    }
                    if self.fault != Fault::BadFlush {
                        out.push_str("Success\n");
                    }
                }
                _ => panic!("unexpected request {command}"),
            }
            out.push_str(&format!("\n{marker}{code}\n"));
        }
        Some(out.replace('\n', "\r\n"))
    }
}

fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.launch_fake("two", 5556);
    f
}

fn on() -> SlimAction {
    SlimAction::On(SlimOptions::default())
}

#[test]
fn on_and_off_leave_the_final_journal_on_disk() {
    let f = fixture();
    let mut d = Device::new();
    d.run(&f, on()).unwrap();
    assert_eq!(d.disk, format!("v2:applied:{A}=0,{B}=1"));
    d.run(&f, SlimAction::Off).unwrap();
    assert_eq!(d.disk, "null");
}

#[test]
fn a_second_run_saves_a_journal_the_first_could_not() {
    let f = fixture();
    let mut d = Device::new();
    let applied = format!("v2:applied:{A}=0,{B}=1");
    for (action, old, new) in [
        (on as fn() -> _, "null", applied.as_str()),
        (|| SlimAction::Off, applied.as_str(), "null"),
    ] {
        d.fault = Fault::BadSync;
        let error = d.run(&f, action()).unwrap_err().to_string();
        assert!(error.contains("may not be on disk yet"), "{error}");
        assert!(error.contains("shell marker"), "{error}");
        assert!(error.contains("two on emulator-5556 with pid "), "{error}");
        assert_eq!((d.journal.as_str(), d.disk.as_str()), (new, old));
        d.fault = Fault::None;
        assert!(d.run(&f, action()).unwrap().changed.is_empty());
        assert_eq!(d.disk, new);
    }
}

#[test]
fn full_catalog_batches_reads_and_changes() {
    let f = fixture();
    let mut d = Device::new();
    for category in CATEGORIES {
        for &name in category.packages {
            d.packages.entry(name).or_insert(0);
        }
    }
    let action = SlimAction::On(SlimOptions {
        aggressive: true,
        ..SlimOptions::default()
    });
    let report = d.run(&f, action).unwrap();
    assert!(report.failed.is_empty());
    assert_eq!(report.changed.len(), d.packages.len() - 1);
    let sizes = |command: &str| {
        d.requests
            .iter()
            .map(|body| body.matches(command).count())
            .filter(|&n| n > 0)
            .collect::<Vec<_>>()
    };
    assert_eq!(sizes("dumpsys package "), [16, 16, 16, 16, 3].repeat(2));
    assert_eq!(sizes("pm disable-user "), [64, 2]);
}

#[test]
fn forged_marker_in_version_name_blocks_writes() {
    let f = fixture();
    let mut d = Device::new();
    d.fault = Fault::ForgedMarker;
    let error = d.run(&f, on()).unwrap_err();
    assert!(error.to_string().contains("marker"));
    assert_eq!(d.journal, "null");
    assert_eq!(d.packages, Device::new().packages);
}

#[test]
fn mid_line_marker_fails_whole_batch_but_verifies_actual_changes() {
    const C: &str = "com.android.printspooler";
    let f = fixture();
    let mut d = Device::new();
    d.packages.insert(C, 0);
    d.fault = Fault::MidLineMarker;
    let report = d.run(&f, on()).unwrap();
    assert_eq!(report.failed, [A, B, C]);
    assert_eq!(report.changed, [A, C]);
    assert_eq!(report.still_enabled, [B]);
    assert_eq!(d.journal, format!("v2:applied:{A}=0,{C}=0"));
}

#[test]
fn failed_dump_blocks_writes_but_bad_change_output_is_local() {
    let f = fixture();
    let mut d = Device::new();
    d.fault = Fault::BadDump;
    assert!(d.run(&f, on()).is_err());
    assert_eq!(d.journal, "null");
    assert_eq!(d.packages, Device::new().packages);
    d.fault = Fault::BadChangeOutput;
    let report = d.run(&f, on()).unwrap();
    assert_eq!(report.failed, [A]);
    assert_eq!(report.changed, [A, B]);
    assert_eq!(d.journal, format!("v2:applied:{A}=0,{B}=1"));
}

#[test]
fn round_trip_preserves_manifest_default_explicit_enable_and_user_disable() {
    let f = fixture();
    let mut d = Device::new();
    let before = d.packages.clone();
    assert_eq!(d.run(&f, on()).unwrap().changed, [A, B]);
    let status = d.run(&f, SlimAction::Status).unwrap();
    let j = status.journal.unwrap();
    assert_eq!(j.state, Phase::Applied);
    assert_eq!(j.originals, BTreeMap::from([(A, 0), (B, 1)]));
    assert!(status.still_enabled.is_empty());
    let installed = status.installed.unwrap();
    assert_eq!(installed[A].user_override, 3);
    assert!(!installed[B].enabled);
    assert_eq!(d.run(&f, SlimAction::Off).unwrap().changed, [A, B]);
    assert_eq!(d.packages, before);
    assert_eq!(d.journal, "null");
    assert_eq!(d.flushes, 2);
}

#[test]
fn off_clears_prepared_marker_before_restoring_packages() {
    let f = fixture();
    let mut d = Device::new();
    for fault in [Fault::RejectMarkerDelete, Fault::LoseMarkerDelete] {
        d.prepared();
        d.fault = fault;
        assert!(d.run(&f, SlimAction::Off).is_err());
        assert_eq!(d.journal, format!("v2:applied:{A}=0,{B}=1"));
        assert_eq!((d.packages[A], d.packages[B]), (3, 3));
    }
    d.fault = Fault::None;
    d.requests.clear();
    assert_eq!(d.run(&f, SlimAction::Off).unwrap().changed, [A, B]);
    assert_eq!(d.marker, "null");
    let index = |prefix: &str| {
        d.requests
            .iter()
            .position(|s| s.starts_with(prefix))
            .unwrap()
    };
    let delete = index("settings delete global leansim_prepared");
    let read = index("settings get global leansim_prepared");
    assert!(delete < read && read < index("pm default-state"));
}

#[test]
fn repeated_on_without_changes_writes_nothing() {
    let f = fixture();
    let mut d = Device::new();
    d.run(&f, on()).unwrap();
    d.requests.clear();
    let report = d.run(&f, on()).unwrap();
    assert!(report.changed.is_empty());
    assert!(report.still_enabled.is_empty());
    let journal = report.journal.unwrap();
    assert_eq!(journal.state, Phase::Applied);
    assert_eq!(journal.originals, BTreeMap::from([(A, 0), (B, 1)]));
    assert_eq!(d.journal, format!("v2:applied:{A}=0,{B}=1"));
    assert_eq!(d.flushes, 1);
    assert_eq!(d.requests.len(), 4); // journal, lists, one dump batch and sync
}

#[test]
fn repeated_on_without_changes_prunes_then_deletes_stale_entries() {
    let f = fixture();
    let mut d = Device::new();
    d.run(&f, on()).unwrap();
    d.packages.insert(A, 1);
    let keep = SlimAction::On(SlimOptions {
        keep: vec![A.into()],
        ..SlimOptions::default()
    });
    let report = d.run(&f, keep).unwrap();
    assert!(report.changed.is_empty());
    assert_eq!(report.journal.unwrap().originals, BTreeMap::from([(B, 1)]));
    assert_eq!(d.journal, format!("v2:applied:{B}=1"));
    assert_eq!(d.packages[A], 1);

    d.packages.insert(A, 2);
    d.packages.remove(B);
    let report = d.run(&f, on()).unwrap();
    assert!(report.changed.is_empty());
    assert!(report.journal.is_none());
    assert_eq!(d.journal, "null");
    assert_eq!(d.flushes, 1);
}

#[test]
fn concurrent_change_blocks_final_put_and_delete() {
    let f = fixture();
    let mut d = Device::new();
    d.fault = Fault::ConcurrentChange;
    for (action, state) in [(on(), "applying"), (SlimAction::Off, "restoring")] {
        let error = d.run(&f, action).unwrap_err().to_string();
        assert_eq!(error, "another leansim run changed leansim_slim");
        assert_eq!(d.journal, format!("v2:{state}:{B}=1,{A}=0"));
    }
}

#[test]
fn repeated_on_preserves_original_and_off_releases_user_changes() {
    let f = fixture();
    let mut d = Device::new();
    d.run(&f, on()).unwrap();
    d.packages.insert(A, 1);
    let status = d.run(&f, SlimAction::Status).unwrap();
    assert_eq!(status.re_enabled, [A]);
    assert_eq!(status.still_enabled, [A]);
    assert_eq!(d.run(&f, on()).unwrap().journal.unwrap().originals[A], 0);
    d.packages.insert(B, 0);
    assert_eq!(d.run(&f, SlimAction::Off).unwrap().changed, [A]);
    assert_eq!(d.packages[B], 0);
    assert_eq!(d.journal, "null");
}

#[test]
fn interrupted_apply_recovers_from_verified_write_ahead() {
    let f = fixture();
    let mut d = Device::new();
    d.fault = Fault::Interrupt;
    assert!(d.run(&f, on()).is_err());
    assert_eq!(d.journal, format!("v2:applying:{A}=0,{B}=1"));
    assert_eq!(d.packages[A], 3);
    assert_eq!(d.packages[B], 1);
    d.fault = Fault::None;
    assert!(d.run(&f, on()).unwrap_err().to_string().contains("off"));
    assert_eq!(d.run(&f, SlimAction::Off).unwrap().changed, [A]);
    assert_eq!(d.packages, Device::new().packages);
    assert_eq!(d.journal, "null");
}

#[test]
fn partial_failures_keep_only_unresolved_ownership() {
    let f = fixture();
    let mut d = Device::new();
    d.fault = Fault::RejectFirst;
    let report = d.run(&f, on()).unwrap();
    assert_eq!(report.failed, [A]);
    assert_eq!(report.still_enabled, [A]);
    assert_eq!(report.changed, [B]);
    assert_eq!(d.journal, format!("v2:applied:{B}=1"));
    d.fault = Fault::None;
    d.run(&f, on()).unwrap();
    // This time even a successful pm reply is insufficient. The override
    // stays at 3, so off must leave the entry for a later retry.
    d.fault = Fault::IgnoreFirst;
    let report = d.run(&f, SlimAction::Off).unwrap();
    assert_eq!(report.failed, [A]);
    assert_eq!(report.changed, [B]);
    assert_eq!(d.journal, format!("v2:restoring:{A}=0"));
    assert!(d.run(&f, on()).is_err());
    d.fault = Fault::None;
    d.run(&f, SlimAction::Off).unwrap();
    assert_eq!(d.packages, Device::new().packages);
    assert_eq!(d.journal, "null");
}

#[test]
fn interrupted_restore_resumes_without_rewriting_completed_entries() {
    let f = fixture();
    let mut d = Device::new();
    d.run(&f, on()).unwrap();
    d.fault = Fault::Interrupt;
    assert!(d.run(&f, SlimAction::Off).is_err());
    assert_eq!(d.journal, format!("v2:restoring:{A}=0,{B}=1"));
    assert_eq!(d.packages[A], 0);
    d.fault = Fault::None;
    assert_eq!(d.run(&f, SlimAction::Off).unwrap().changed, [B]);
    assert_eq!(d.packages, Device::new().packages);
    assert_eq!(d.journal, "null");
}

#[test]
fn malformed_journal_readback_and_flush_fail_closed() {
    let f = fixture();
    let mut d = Device::new();
    d.journal = "v2:applied:unknown.package=0".into();
    for action in [on(), SlimAction::Off] {
        let error = d.run(&f, action).unwrap_err();
        assert!(error.to_string().contains("invalid leansim_slim journal"));
    }
    d.journal = "null".into();
    d.fault = Fault::LosePut;
    assert!(d.run(&f, on()).is_err());
    assert_eq!(d.packages, Device::new().packages);
    d.fault = Fault::BadFlush;
    assert!(d.run(&f, on()).is_err());
    assert_eq!(d.journal, format!("v2:applying:{A}=0,{B}=1"));
    d.fault = Fault::LoseDelete;
    assert!(d.run(&f, SlimAction::Off).is_err());
    assert_eq!(d.journal, format!("v2:restoring:{A}=0,{B}=1"));
    assert_eq!(d.packages, Device::new().packages);
    // Recovery still needs the barrier even when the restores already took.
    let flushes = d.flushes;
    d.fault = Fault::None;
    assert!(d.run(&f, SlimAction::Off).unwrap().changed.is_empty());
    assert_eq!(d.flushes, flushes + 1);
    assert_eq!(d.journal, "null");
}
