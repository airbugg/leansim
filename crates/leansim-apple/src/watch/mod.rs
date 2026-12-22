//! Seed shut-down devices and run one cancellable live pass per observed boot.
mod backend;
mod dirs;
#[cfg(test)]
mod tests;

use crate::{Device, Result};
use crate::{device::valid_udid, disk::dir::Dir};
pub use backend::watch;
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, Scope},
    time::{Duration, Instant},
};

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Serialize)]
pub struct WatchEvent<'a> {
    pub event: &'static str,
    pub udid: &'a str,
    pub set: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
}

trait Backend: Sync {
    fn list(&self) -> Result<Vec<Device>>;
    fn current(&self, d: &Device, pass: &Pass) -> Result<Device>;
    fn preslim(&self, d: &Device, pass: &Pass) -> Result<usize>;
    fn slim(&self, d: &Device, pass: &Pass, report: &dyn Fn(&str)) -> Result<()>;
}

#[derive(Default)]
struct State {
    passes: HashMap<String, Arc<Pass>>,
    seeded: HashMap<String, Arc<Pass>>,
    seeding: HashMap<String, Arc<Pass>>,
}

struct Watcher<'a> {
    backend: &'a dyn Backend,
    report: &'a (dyn Fn(&str) + Sync),
    events: &'a (dyn Fn(WatchEvent) + Sync),
    stop: &'a (dyn Fn() -> bool + Sync),
    state: Mutex<State>,
}

type BootId = (i32, u64, u64);

struct Pass {
    started: Instant,
    // Unknown at the start when process discovery was inconclusive; the first
    // identity seen afterwards becomes the pass's boot.
    boot: OnceLock<BootId>,
    pin: Arc<Dir>,
    cancel: Arc<AtomicBool>,
}

impl Pass {
    fn same_boot(&self, now: Option<BootId>) -> bool {
        now.is_none_or(|new| *self.boot.get_or_init(|| new) == new)
    }

    fn matches(&self, d: &Device, expected: &str) -> bool {
        d.state == expected
            && eligible(d).map_or(true, |pin| {
                pin.is_some_and(|pin| pin.identity == self.pin.identity)
            })
    }
}

fn check_plain(d: &Device) -> Result<bool> {
    if !valid_udid(&d.udid) {
        return Ok(false);
    }
    match crate::fs_writes::AutoFiles::open(d)? {
        Some(files) => Ok(!files.has_legacy_artifacts()?),
        None => Ok(true),
    }
}
pub(super) fn plain(d: &Device) -> bool {
    check_plain(d).unwrap_or(false)
}

fn eligible(d: &Device) -> Result<Option<Arc<Dir>>> {
    let pin = crate::disk::open_data(d)?;
    Ok(check_plain(d)?.then(|| Arc::new(pin)))
}

impl Watcher<'_> {
    fn stopped(&self) -> bool {
        (self.stop)()
    }

    fn emit(&self, d: &Device, event: &'static str, services: Option<usize>, error: Option<&str>) {
        (self.events)(WatchEvent {
            event,
            udid: &d.udid,
            set: &d.set,
            services,
            error,
        });
    }

    fn seed(&self, d: &Device) {
        if let Some(pass) = self.claim_seed(d) {
            self.run_seed(d, pass);
        }
    }

    fn claim_seed(&self, d: &Device) -> Option<Arc<Pass>> {
        if d.state != "Shutdown" {
            return None;
        }
        let pin = eligible(d).ok()??;
        let id = &d.udid;
        let mut state = self.state.lock().unwrap();
        if state
            .seeded
            .get(id)
            .is_some_and(|old| old.pin.identity == pin.identity)
            || state.passes.contains_key(id)
            || self.stopped()
            || state.seeding.contains_key(id)
        {
            return None;
        }
        let pass = Arc::new(Pass {
            started: Instant::now(),
            boot: OnceLock::new(),
            pin,
            cancel: Arc::default(),
        });
        state.seeding.insert(id.clone(), pass.clone());
        Some(pass)
    }

    fn run_seed(&self, d: &Device, pass: Arc<Pass>) {
        let id = &d.udid;
        // Don't hold the pass registry while simctl confirms shutdown.
        let result = self.backend.preslim(d, &pass);
        let changed = matches!(result, Ok(n) if n != 0)
            && d.data_path
                .parent()
                .is_none_or(|p| dirs::changed_since_shutdown(p, &d.set));
        let mut state = self.state.lock().unwrap();
        if self.stopped() || pass.cancel.load(Ordering::Acquire) {
            return;
        }
        state.seeding.remove(id);
        let n = match result {
            Ok(n) => n,
            Err(e) => {
                (self.report)(&format!("watch: {id}: slim before boot: {e}"));
                return;
            }
        };
        if state.passes.contains_key(id) || self.stopped() {
            return;
        }
        state.seeded.insert(id.clone(), pass);
        if n == 0 {
            return;
        }
        if changed {
            (self.report)(&format!(
                "watch: {id} booted before its slim ({n} services) landed; slimming it as it boots"
            ));
            return;
        }
        (self.report)(&format!(
            "watch: slimmed {id} before boot ({n} services disabled, set {})",
            d.set
        ));
        self.emit(d, "slimmed_before_boot", Some(n), None);
    }

    fn scan<'s>(&'s self, scope: &'s Scope<'s, '_>) {
        let start = Instant::now();
        let devices = match self.backend.list() {
            Ok(devices) => devices,
            Err(e) => {
                if !self.stopped() {
                    (self.report)(&format!("watch: list devices: {e}"));
                }
                return;
            }
        };
        let roots = if devices.iter().any(Device::is_booted) {
            crate::measure::Roots::capture().ok()
        } else {
            None
        };
        self.reconcile(scope, start, devices, |id| roots.as_ref()?.boot_id(id))
    }

    fn reconcile<'s>(
        &'s self,
        scope: &'s Scope<'s, '_>,
        start: Instant,
        mut devices: Vec<Device>,
        boot_id: impl Fn(&str) -> Option<BootId>,
    ) {
        devices.sort_by(|a, b| a.udid.cmp(&b.udid));
        {
            let listed: HashMap<_, _> = devices.iter().map(|d| (&d.udid, d)).collect();
            let mut state = self.state.lock().unwrap();
            let keep = |id: &String, pass: &Pass, expected: &str| {
                if pass.started >= start {
                    return true;
                }
                let current = listed
                    .get(id)
                    .is_some_and(|d| pass.same_boot(boot_id(id)) && pass.matches(d, expected));
                if !current {
                    pass.cancel.store(true, Ordering::Release);
                }
                current
            };
            state.seeding.retain(|id, pass| keep(id, pass, "Shutdown"));
            state.passes.retain(|id, pass| keep(id, pass, "Booted"));
            state.seeded.retain(|id, pass| {
                pass.started >= start || listed.get(id).is_some_and(|d| !d.is_booted())
            });
        }
        for d in devices {
            if self.stopped() {
                break;
            }
            if !d.is_booted() {
                if let Some(pass) = self.claim_seed(&d) {
                    scope.spawn(move || self.run_seed(&d, pass));
                }
                continue;
            }
            let pass = {
                let mut state = self.state.lock().unwrap();
                if state.passes.contains_key(&d.udid) {
                    continue;
                }
                let Ok(Some(pin)) = eligible(&d) else {
                    continue;
                };
                if state.seeding.contains_key(&d.udid) || state.seeded.contains_key(&d.udid) {
                    continue;
                }
                let pass = Arc::new(Pass {
                    started: Instant::now(),
                    boot: boot_id(&d.udid).map_or_else(OnceLock::new, OnceLock::from),
                    pin,
                    cancel: Arc::default(),
                });
                state.passes.insert(d.udid.clone(), pass.clone());
                pass
            };
            scope.spawn(move || {
                self.run_pass(d, &pass, |id| {
                    crate::measure::Roots::capture().ok()?.boot_id(id)
                })
            });
        }
    }

    // A shutdown can kill launchctl before the next scan cancels this pass.
    fn pass_ended(
        &self,
        d: &Device,
        pass: &Pass,
        boot_id: impl FnOnce(&str) -> Option<BootId>,
    ) -> bool {
        if self.stopped() || pass.cancel.load(Ordering::Acquire) {
            return true;
        }
        match self.backend.current(d, pass) {
            Ok(now) if now.runtime_id != d.runtime_id || !pass.matches(&now, "Booted") => {
                return true;
            }
            Err(crate::Error::NoSuchDevice(_)) => return true,
            _ => {}
        }
        pass.boot.get().is_some() && !pass.same_boot(boot_id(&d.udid))
    }

    fn run_pass(&self, d: Device, pass: &Arc<Pass>, boot_id: impl FnOnce(&str) -> Option<BootId>) {
        let id = &d.udid;
        (self.report)(&format!("watch: slimming {id} (set {})", d.set));
        self.emit(&d, "slimming", None, None);
        let report = |msg: &str| (self.report)(&format!("watch: {id}: {msg}"));
        let result = self.backend.slim(&d, pass, &report);
        let ended = result.is_err() && self.pass_ended(&d, pass, boot_id);
        // Publish and check ownership under the same lock as the next boot's claim.
        let mut state = self.state.lock().unwrap();
        if self.stopped() {
            return;
        }
        let owned = state
            .passes
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, pass));
        if owned && result.is_err() {
            state.passes.remove(id);
        }
        if !owned || ended {
            (self.report)(&format!("watch: {id} shut down; stopped its slim"));
            self.emit(&d, "stopped", None, None);
        } else if let Err(e) = result {
            let message = e.to_string();
            report(&message);
            self.emit(&d, "failed", None, Some(&message));
        } else {
            (self.report)(&format!("watch: slimmed {id}"));
            self.emit(&d, "slimmed", None, None);
        }
    }

    fn run(&self, dirs: Vec<(PathBuf, String)>, interval: Duration) {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::scope(|scope| {
            scope.spawn(|| {
                dirs::watch(
                    dirs,
                    interval,
                    || self.stopped(),
                    |path, set| {
                        if !path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(valid_udid)
                        {
                            return;
                        }
                        let tx = &tx;
                        scope.spawn(move || {
                            if let Some(d) = dirs::wait_for_device(&path, &set, || self.stopped()) {
                                self.seed(&d);
                            }
                            let _ = tx.try_send(());
                        });
                    },
                )
            });
            let mut tick = Instant::now() + interval;
            while !self.stopped() {
                self.scan(scope);
                while !self.stopped() {
                    let now = Instant::now();
                    if now >= tick {
                        tick = now + interval;
                        break;
                    }
                    if rx
                        .recv_timeout((tick - now).min(Duration::from_millis(50)))
                        .is_ok()
                    {
                        break;
                    }
                }
            }
            let state = self.state.lock().unwrap();
            for pass in state.passes.values().chain(state.seeding.values()) {
                pass.cancel.store(true, Ordering::Release);
            }
        });
    }
}
