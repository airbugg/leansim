//! One fleet-wide libproc snapshot. Match ps's per-process decaying CPU
//! percentage and top's per-process MEM rounding before sorting or summing.

pub(crate) mod dyld;
pub(crate) mod proc;

use crate::{Device, DeviceSets, Error, Result, Simctl};
pub use dyld::{dyld_cache_update_command, missing_dyld_cache, runtime_display_name};
use proc::{Info, Pid, Usage};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::{io, path::Path};

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measurement {
    pub processes: usize,
    pub bytes: u64,
    pub cpu: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shared_cache_unshared: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dyld_cache_missing: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub runtime_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Process {
    pub pid: Pid,
    pub command: String,
    pub bytes: u64,
    pub cpu: f64,
}

// top's MEM column reserves four digits, a unit and a NUL for humanize_number.
// Round half up before deciding if the result fits. Go parses only B/K/M/G.
fn top_bytes(bytes: u64) -> u64 {
    let mut unit = 1;
    loop {
        let rounded = bytes.saturating_add(unit / 2) / unit;
        if rounded < 10_000 {
            // The Go regexp stops before an unrecognized unit (T or larger).
            return if unit > 1 << 30 {
                rounded
            } else {
                rounded * unit
            };
        }
        unit *= 1024;
    }
}

pub fn total(procs: &[Process]) -> Measurement {
    Measurement {
        processes: procs.len(),
        bytes: procs.iter().map(|p| p.bytes).sum(),
        cpu: procs.iter().map(|p| p.cpu).sum(),
        ..Measurement::default()
    }
}

pub fn measure(sets: &DeviceSets, simctl: &Simctl, udid: &str) -> Result<Measurement> {
    simctl.ensure_available()?;
    let mut sampler = Sampler::default();
    let procs = sampler.one(sets, simctl, udid)?;
    let mut m = total(&procs);
    m.shared_cache_unshared = dyld::unshared(&procs, |pid| {
        let start = *sampler.sharingd_starts.get(&pid)?;
        if proc::usage(pid).ok()?.start != start {
            return None;
        }
        let out = crate::simctl::footprint(pid)?;
        (proc::usage(pid).ok()?.start == start).then_some(out)
    });
    if let Ok(d) = sets.find(simctl, udid) {
        m.dyld_cache_missing =
            missing_dyld_cache(simctl, d.set_token(), &d.runtime_id).unwrap_or(false);
        m.runtime_id = d.runtime_id;
    }
    Ok(m)
}

pub fn measure_processes(sets: &DeviceSets, simctl: &Simctl, udid: &str) -> Result<Vec<Process>> {
    simctl.ensure_available()?;
    Sampler::default().one(sets, simctl, udid)
}

/// For list --json, retain per-device errors without running the cache probes.
pub fn measure_many(
    sets: &DeviceSets,
    simctl: &Simctl,
    udids: &[&str],
) -> HashMap<String, Result<Measurement>> {
    Sampler::default()
        .sample(sets, simctl, udids)
        .into_iter()
        .map(|(id, rows)| (id, rows.map(|p| total(&p))))
        .collect()
}

pub type Snapshot = HashMap<String, Result<Vec<Process>>>;

#[derive(Default)]
pub struct Sampler {
    sharingd_starts: HashMap<Pid, u64>,
}

impl Sampler {
    fn one(&mut self, sets: &DeviceSets, simctl: &Simctl, udid: &str) -> Result<Vec<Process>> {
        self.sample(sets, simctl, &[udid]).remove(udid).unwrap()
    }

    pub fn sample(&mut self, sets: &DeviceSets, simctl: &Simctl, udids: &[&str]) -> Snapshot {
        self.sharingd_starts.clear();
        if udids.is_empty() {
            return Snapshot::new();
        }
        let mut buf = vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let (table, roots) = match Table::capture() {
            Ok(table) => {
                let roots = table.launchd_roots();
                (table, roots)
            }
            Err(e) => (
                Table::default(),
                Roots {
                    failure: Some(e.to_string()),
                    ..Roots::default()
                },
            ),
        };
        let mut snapshot = Snapshot::new();
        for &id in udids {
            let pid = roots.pid(id);
            let root = sets
                .check_measurement(id, pid.is_err(), |token| simctl.list_devices(token))
                .and(pid);
            let rows = root.and_then(|root| {
                measure_tree(id, &table.tree(root), |pid| {
                    let (row, usage) = read_process(pid, table.nodes[&pid], &mut buf)?;
                    if row.command == "sharingd" {
                        self.sharingd_starts.insert(pid, usage.start);
                    }
                    Ok(row)
                })
            });
            snapshot.insert(id.to_owned(), rows);
        }
        snapshot
    }
}

fn read_error(pid: Pid, err: io::Error) -> Error {
    Error::Other(format!("read process {pid}: {err}"))
}

fn measure_tree(
    id: &str,
    pids: &[Pid],
    mut read: impl FnMut(Pid) -> io::Result<Process>,
) -> Result<Vec<Process>> {
    let mut rows = Vec::with_capacity(pids.len());
    for &pid in pids {
        crate::simctl::check_cancelled()?;
        match read(pid) {
            Ok(row) => rows.push(row),
            Err(e) if exited(&e) && pid == pids[0] => return Err(not_booted(id)),
            Err(e) if exited(&e) => continue,
            Err(e) => return Err(read_error(pid, e)),
        }
    }
    sort_processes(&mut rows);
    Ok(rows)
}

fn sort_processes(rows: &mut [Process]) {
    rows.sort_by_key(|p| (std::cmp::Reverse(p.bytes), p.pid));
}

use proc::exited;

pub(crate) fn not_booted(udid: &str) -> Error {
    Error::Other(format!("simulator {udid} does not appear to be booted"))
}

#[derive(Default)]
struct Table {
    nodes: HashMap<Pid, Info>,
    children: HashMap<Pid, Vec<Pid>>,
}

#[derive(Default)]
pub(crate) struct Roots {
    ids: HashMap<String, Pid>,
    bridges: HashSet<Pid>,
    starts: HashMap<Pid, (u64, u64)>,
    failure: Option<String>,
    /// The failure can pass: a launchd_sim could not be identified yet.
    unsettled: bool,
}

impl Roots {
    pub(crate) fn capture() -> io::Result<Self> {
        Ok(Table::capture()?.launchd_roots())
    }

    pub(crate) fn boot_id(&self, id: &str) -> Option<(Pid, u64, u64)> {
        let pid = self.pid(id).ok()?;
        let &(sec, usec) = self.starts.get(&pid)?;
        Some((pid, sec, usec))
    }

    pub(crate) fn evidence(&self, path: &Path) -> Option<(bool, bool)> {
        let id = path.parent()?.file_name()?.to_str()?.to_ascii_uppercase();
        let bridge = self
            .ids
            .get(&id)
            .is_some_and(|pid| self.bridges.contains(pid));
        Some((self.alive_udid(&id)?, bridge))
    }

    pub(crate) fn alive_udid(&self, id: &str) -> Option<bool> {
        self.failure
            .is_none()
            .then(|| self.ids.contains_key(&id.to_ascii_uppercase()))
    }

    fn pid(&self, id: &str) -> Result<Pid> {
        if let Some(error) = &self.failure {
            return Err(Error::Other(error.clone()));
        }
        self.ids
            .get(&id.to_ascii_uppercase())
            .copied()
            .ok_or_else(|| not_booted(id))
    }
}

pub(crate) fn still_alive(pid: Pid, original: Info) -> io::Result<bool> {
    match proc::info(pid) {
        Ok(current) => same_process(original, current),
        Err(e) if exited(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// A live process can get another parent or, by exec, another role.
fn same_process(original: Info, current: Info) -> io::Result<bool> {
    if original.start.is_none() || current.start.is_none() {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    Ok(original.start == current.start)
}

/// Fails with `WouldBlock` while some simulator is starting or exiting, as this
/// one can't be told apart from it yet.
pub(crate) fn audit_tree(id: &str) -> Result<Option<Vec<(Pid, Info)>>> {
    let table = Table::capture()?;
    let roots = table.launchd_roots();
    if let (Some(why), true) = (&roots.failure, roots.unsettled) {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, why.clone()).into());
    }
    if roots.alive_udid(id) == Some(false) {
        return Ok(None);
    }
    let pid = roots.pid(id)?;
    Ok(Some(
        table
            .tree(pid)
            .into_iter()
            .map(|p| (p, table.nodes[&p]))
            .collect(),
    ))
}

impl Table {
    fn capture() -> io::Result<Self> {
        let mut table = Table::default();
        for pid in proc::pids()? {
            crate::simctl::check_cancelled()?;
            if pid <= 0 {
                continue;
            }
            match proc::info(pid) {
                Ok(info) if info.uid == proc::uid() => table.insert(pid, info),
                Ok(_) => continue,
                Err(e) if exited(&e) => continue,
                Err(e) => return Err(io::Error::new(e.kind(), format!("read process {pid}: {e}"))),
            }
        }
        Ok(table)
    }

    fn launchd_roots(&self) -> Roots {
        self.roots(|pid| {
            let expected = self.nodes[&pid];
            check_identity(pid, expected)?;
            let id = proc::launchd_id(pid);
            check_identity(pid, expected)?;
            id
        })
    }

    fn insert(&mut self, pid: Pid, info: Info) {
        self.nodes.insert(pid, info);
        self.children.entry(info.parent).or_default().push(pid);
    }

    fn roots(&self, read: impl Fn(Pid) -> io::Result<String>) -> Roots {
        let uid = proc::uid();
        let mut roots = Roots::default();
        let mut ambiguous = false;
        for (&pid, info) in &self.nodes {
            if !info.launchd || info.uid != uid {
                continue;
            }
            match read(pid) {
                Ok(id) => {
                    if let Some(start) = info.start {
                        roots.starts.insert(pid, start);
                    }
                    if roots.ids.insert(id, pid).is_some() {
                        ambiguous = true;
                    }
                    if self.children.get(&pid).into_iter().flatten().any(|child| {
                        let c=self.nodes[child];
                        c.bridge && c.uid==uid && matches!((info.start,c.start),(Some(parent),Some(start)) if start>=parent)
                    }) {roots.bridges.insert(pid);}
                }
                // One process with the logs of two simulators.
                Err(e) if e.kind() == io::ErrorKind::InvalidData => ambiguous = true,
                Err(e) => roots.failure = Some(format!("identify launchd_sim {pid}: {e}")),
            }
        }
        roots.unsettled = roots.failure.is_some() && !ambiguous;
        if ambiguous {
            roots.failure = Some("ambiguous launchd_sim identity".into());
        }
        roots
    }

    fn tree(&self, root: Pid) -> Vec<Pid> {
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(pid) = stack.pop() {
            if !seen.insert(pid) {
                continue;
            }
            ids.push(pid);
            if let Some(children) = self.children.get(&pid) {
                for &child in children {
                    // An older child cannot belong to a reused parent PID.
                    if let (Some(p), Some(c)) = (self.nodes[&pid].start, self.nodes[&child].start)
                        && c < p
                    {
                        continue;
                    }
                    stack.push(child);
                }
            }
        }
        ids
    }
}

fn check_identity(pid: Pid, original: Info) -> io::Result<()> {
    let current = proc::info(pid)?;
    if original.start.is_none() || current.start.is_none() {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    if current != original {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    Ok(())
}

fn read_process(pid: Pid, original: Info, buf: &mut [u8]) -> io::Result<(Process, Usage)> {
    check_identity(pid, original)?;
    let command = proc::path(pid, buf).map(comm_name);
    let cpu = proc::cpu(pid);
    let last = proc::usage(pid);
    // Check identity even on errors: a dying process can also return EINVAL.
    check_identity(pid, original)?;
    let command = command?;
    let cpu = cpu?;
    let last = last?;
    Ok((
        Process {
            pid,
            command,
            bytes: top_bytes(last.bytes),
            cpu,
        },
        last,
    ))
}

fn comm_name(path: &[u8]) -> String {
    let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
    String::from_utf8_lossy(name)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Allocated blocks for the listed device directory, like du -sk. Never
/// construct a path from an argument or descend through a symbolic link.
pub fn disk_bytes(device: &Device) -> Option<u64> {
    crate::disk::device_disk_usage(device).ok().map(|m| m.bytes)
}

/// Bytes of each booted simulator, by the start time of its launchd.
pub(crate) fn simulators() -> io::Result<HashMap<(u64, u64), u64>> {
    let table = Table::capture()?;
    let mut all = HashMap::new();
    let mut seen = HashSet::new();
    for (&root, info) in &table.nodes {
        if info.launchd {
            let mut bytes = 0;
            for pid in table.tree(root) {
                if seen.insert(pid) {
                    let usage = proc::usage(pid)
                        .and_then(|u| check_identity(pid, table.nodes[&pid]).map(|()| u));
                    match usage {
                        Ok(usage) => bytes += usage.bytes,
                        // It ended meanwhile.
                        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => (),
                        // Without it the sum would be too small.
                        Err(e) => return Err(e),
                    }
                }
            }
            if let Some(start) = info.start {
                all.insert(start, bytes);
            }
        }
    }
    Ok(all)
}

/// Bytes of the processes of each root that still runs, without the ones to leave out. Roots and
/// the others are given by PID and start time.
pub(crate) fn trees(
    roots: &[(Pid, (u64, u64))],
    without: &HashSet<(u64, u64)>,
) -> io::Result<Vec<Option<u64>>> {
    let table = Table::capture()?;
    let start = |pid| table.nodes.get(&pid).and_then(|i: &Info| i.start);
    let sum = |&(root, since): &(Pid, _)| {
        (start(root) == Some(since)).then(|| {
            let tree = table.tree(root).into_iter();
            let counted = tree.filter(|&p| start(p).is_some_and(|s| !without.contains(&s)));
            // One that has just ended, or that can't be read, only makes the sum smaller.
            counted
                .filter_map(|p| {
                    let bytes = proc::usage(p).ok()?.bytes;
                    // Another process may have this PID by now.
                    (proc::start_time(p).ok() == start(p)).then_some(bytes)
                })
                .sum()
        })
    };
    Ok(roots.iter().map(sum).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_counts_its_processes_and_leaves_out_others() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "/bin/sleep 30 & wait"])
            .spawn()
            .unwrap();
        let root = child.id() as Pid;
        let start = proc::start_time(root).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let all = trees(&[(root, start), (root, (1, 0))], &HashSet::new()).unwrap();
        let rest = trees(&[(root, start)], &[start].into()).unwrap();
        for pid in Table::capture().unwrap().tree(root).into_iter().rev() {
            // SAFETY: processes that this test started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        child.wait().unwrap();
        assert_eq!(all[1], None, "another process with this PID");
        assert!(rest[0] > Some(0) && all[0] > rest[0], "{all:?} {rest:?}");
    }

    fn node(parent: Pid, start: u64) -> Info {
        Info {
            parent,
            uid: proc::uid(),
            start: Some((start, 0)),
            launchd: false,
            bridge: false,
        }
    }

    #[test]
    fn fleet_requires_unique_identified_same_user_launchd() {
        let mut t = Table::default();
        for pid in [10, 20, 30, 40] {
            t.insert(
                pid,
                Info {
                    launchd: pid != 30,
                    uid: if pid == 40 {
                        proc::uid().wrapping_add(1)
                    } else {
                        proc::uid()
                    },
                    ..node(1, 1)
                },
            );
        }
        t.insert(
            11,
            Info {
                bridge: true,
                ..node(10, 2)
            },
        );
        t.insert(
            21,
            Info {
                bridge: true,
                ..node(20, 0)
            },
        );
        t.insert(22, node(20, 2));
        t.insert(
            23,
            Info {
                bridge: true,
                ..node(22, 3)
            },
        );
        let roots = t.roots(|pid| match pid {
            10 => Ok("ABC".into()),
            20 => Ok("DEF".into()),
            _ => panic!("unrelated process"),
        });
        assert_eq!(roots.pid("ABC").unwrap(), 10);
        assert_eq!(roots.pid("DEF").unwrap(), 20);
        assert_eq!(
            roots.evidence(Path::new("/set/ABC/data")),
            Some((true, true))
        );
        assert_eq!(
            roots.evidence(Path::new("/set/DEF/data")),
            Some((true, false))
        );
        assert_eq!(roots.alive_udid("AB"), Some(false));
        for unknown in [
            t.roots(|_| Err(io::ErrorKind::PermissionDenied.into())),
            t.roots(|_| Err(io::Error::from_raw_os_error(libc::ESRCH))),
            t.roots(|_| Ok("ABC".into())),
            t.roots(|_| Err(io::Error::other("missing descriptor"))),
        ] {
            assert_eq!(unknown.alive_udid("ABC"), None);
            assert_eq!(unknown.alive_udid("other"), None);
            assert!(unknown.pid("ABC").is_err());
        }
    }

    #[test]
    fn a_simulator_that_is_starting_only_unsettles_the_others() {
        let mut t = Table::default();
        for pid in [10, 20, 30] {
            let launchd = true;
            t.insert(
                pid,
                Info {
                    launchd,
                    ..node(1, 1)
                },
            );
        }
        let starting = || Err(io::Error::other("no launchd_sim log yet"));
        let roots = t.roots(|pid| match pid {
            10 => Ok("ABC".into()),
            20 => Ok("DEF".into()),
            _ => starting(),
        });
        assert!(roots.unsettled && roots.failure.is_some());
        // Two with the same identity stay a failure, whatever else is starting.
        let roots = t.roots(|pid| match pid {
            30 => starting(),
            _ => Ok("ABC".into()),
        });
        assert!(!roots.unsettled);
        assert!(roots.failure.unwrap().contains("ambiguous"));
        let roots = t.roots(|pid| match pid {
            30 => starting(),
            _ => Err(io::ErrorKind::InvalidData.into()),
        });
        assert!(!roots.unsettled);
        assert!(roots.failure.unwrap().contains("ambiguous"));
    }

    #[test]
    fn a_process_with_a_new_parent_or_role_is_still_the_same() {
        let bridge = Info {
            bridge: true,
            ..node(1, 5)
        };
        assert!(same_process(node(10, 5), bridge).unwrap());
        assert!(!same_process(node(10, 5), node(10, 6)).unwrap());
        let unknown = Info {
            start: None,
            ..node(10, 5)
        };
        assert!(same_process(node(10, 5), unknown).is_err());
    }

    #[test]
    fn measure_tree_counts_each_pid_once() {
        let mut t = Table::default();
        for (pid, parent) in [(10, 13), (11, 10), (12, 10), (13, 11), (99, 1)] {
            t.insert(pid, node(parent, 1));
        }
        let rows: Vec<_> = t
            .tree(10)
            .into_iter()
            .map(|pid| {
                let (bytes, cpu) = [(100, 1.5), (20, 0.5), (30, 2.), (4, 0.)][pid as usize - 10];
                Process {
                    pid,
                    command: String::new(),
                    bytes,
                    cpu,
                }
            })
            .collect();
        let m = total(&rows);
        assert_eq!((m.processes, m.bytes, m.cpu), (4, 154, 4.0));
    }

    #[test]
    fn reused_parent_and_unrelated_processes_excluded() {
        let mut t = Table::default();
        t.insert(10, node(1, 20));
        t.insert(11, node(10, 10));
        t.insert(12, node(10, 30));
        t.insert(13, node(1, 40));
        assert_eq!(t.tree(10), [10, 12]);
    }

    #[test]
    fn commands_are_full_basenames() {
        for (raw, name) in [
            ("launchd_sim", "launchd_sim"),
            ("/usr/libexec/assistantd", "assistantd"),
            (
                "/System/Library/CoreServices/SpringBoard.app/SpringBoard",
                "SpringBoard",
            ),
            (
                "/dir with spaces/A   long daemon   name",
                "A long daemon name",
            ),
        ] {
            assert_eq!(comm_name(raw.as_bytes()), name);
        }
    }

    #[test]
    fn top_rounding_cutovers() {
        assert_eq!(top_bytes(0), 0);
        assert_eq!(top_bytes(9999), 9999);
        assert_eq!(top_bytes(10000), 10 << 10);
        for unit in [1 << 10, 1 << 20, 1 << 30] {
            let half = unit / 2;
            assert_eq!(top_bytes(10 * unit + half - 1), 10 * unit);
            assert_eq!(top_bytes(10 * unit + half), 11 * unit);
            assert_eq!(top_bytes(9999 * unit + half - 1), 9999 * unit);
            assert_eq!(
                top_bytes(9999 * unit + half),
                if unit == 1 << 30 {
                    10
                } else {
                    10 * unit * 1024
                }
            );
        }
    }

    #[test]
    fn rounded_memory_controls_pid_ties_and_totals() {
        let rows = measure_tree("A", &[8, 2], |pid| {
            Ok(Process {
                pid,
                command: String::new(),
                bytes: top_bytes((12 << 20) + (pid as u64 * 50000)),
                cpu: 0.,
            })
        })
        .unwrap();
        assert_eq!(rows[0].pid, 2);
        assert_eq!(total(&rows).bytes, 24 << 20);
    }

    #[test]
    fn permission_failures_are_not_exits() {
        let sample = |code| {
            measure_tree("A", &[10, 11, 12], |pid| {
                if pid == 11 {
                    return Err(io::Error::from_raw_os_error(code));
                }
                Ok(Process {
                    pid,
                    command: "daemon".into(),
                    bytes: 50,
                    cpu: 0.,
                })
            })
        };
        for code in [libc::EPERM, libc::EACCES] {
            assert!(
                sample(code)
                    .unwrap_err()
                    .to_string()
                    .contains("read process 11")
            );
        }
        let m = total(&sample(libc::ESRCH).unwrap());
        assert_eq!((m.processes, m.bytes), (2, 100));
        let root_exit = measure_tree("A", &[10], |_| {
            Err(io::Error::from_raw_os_error(libc::ESRCH))
        });
        assert_eq!(
            root_exit.unwrap_err().to_string(),
            "simulator A does not appear to be booted"
        );
    }

    #[test]
    fn processes_sort_largest_first_then_by_pid() {
        let mut rows = [(3, 12), (2, 12), (4, 13)].map(|(pid, bytes)| Process {
            pid,
            bytes,
            cpu: 0.,
            command: String::new(),
        });
        sort_processes(&mut rows);
        assert_eq!(rows.map(|p| p.pid), [4, 2, 3]);
    }

    #[test]
    fn identity_changed_during_collection() {
        let pid = std::process::id() as Pid;
        let mut old = proc::info(pid).unwrap();
        old.start = Some((0, 0));
        let result = read_process(
            pid,
            old,
            &mut vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize],
        );
        assert!(exited(&result.unwrap_err()));
    }

    #[test]
    #[ignore = "requires permission to run macOS ps and top"]
    fn compare_with_ps_and_top() -> io::Result<()> {
        use crate::simctl::accounting_reference;
        use std::sync::atomic::{AtomicBool, Ordering};
        let pid = std::process::id() as Pid;
        let ps = accounting_reference(false);
        let top = accounting_reference(true);
        eprintln!("ps: {ps:?}, top: {top:?}");
        ps?;
        top?;
        for busy in [false, true] {
            let run = AtomicBool::new(true);
            std::thread::scope(|scope| {
                if busy {
                    scope.spawn(|| {
                        while run.load(Ordering::Relaxed) {
                            std::hint::spin_loop();
                        }
                    });
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
                let comparisons = (0..5)
                    .map(|_| {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        let a = proc::cpu(pid)?;
                        let reference = accounting_reference(false)?
                            .parse::<f64>()
                            .map_err(io::Error::other)?;
                        let b = proc::cpu(pid)?;
                        Ok((a, reference, b))
                    })
                    .collect::<io::Result<Vec<_>>>();
                run.store(false, Ordering::Relaxed);
                for (a, reference, b) in comparisons? {
                    eprintln!("busy={busy}: libproc {a}, ps {reference}, libproc {b}");
                    assert!((a - reference).abs().min((b - reference).abs()) < 5.0);
                }
                Ok::<_, io::Error>(())
            })?;
        }
        for size in [0, 23 << 20] {
            let pages = vec![1u8; size];
            let before = proc::usage(pid)?.bytes;
            let output = accounting_reference(true)?;
            let after = proc::usage(pid)?.bytes;
            let id = pid.to_string();
            let text = output
                .lines()
                .find_map(|line| {
                    let mut fields = line.split_whitespace();
                    if fields.next()? == id {
                        fields.next()
                    } else {
                        None
                    }
                })
                .expect("missing top row");
            let reference = dyld::parse_bytes(text);
            eprintln!(
                "footprint {before}..{after}, top {text}, rounded {}..{}",
                top_bytes(before),
                top_bytes(after)
            );
            assert!(
                (top_bytes(before).min(top_bytes(after))..=top_bytes(before).max(top_bytes(after)))
                    .contains(&reference)
            );
            std::hint::black_box(pages);
        }
        Ok(())
    }

    #[test]
    fn self_command_matches_executable() {
        let pid = std::process::id() as Pid;
        let (row, _) = read_process(
            pid,
            proc::info(pid).unwrap(),
            &mut vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize],
        )
        .unwrap();
        assert_eq!(
            row.command,
            std::env::current_exe()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        );
    }
}
