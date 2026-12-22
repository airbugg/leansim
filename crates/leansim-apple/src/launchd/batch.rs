use super::{Labels, ManagedLabel, Report, Session};
use crate::{Error, Result};
use std::{collections::BTreeMap, io::Cursor, path::Path};
type Jobs = BTreeMap<ManagedLabel, String>;

impl Session<'_> {
    fn jobs(&self, root: &Path, labels: &[ManagedLabel]) -> Jobs {
        labels
            .iter()
            .filter_map(|label| {
                let path = ["LaunchDaemons", "LaunchAgents"].iter().find_map(|dir| {
                    let path = root
                        .join("System/Library")
                        .join(dir)
                        .join(format!("{label}.plist"));
                    let data = self.runner.read_job(&path)?;
                    let plist = plist::Value::from_reader(Cursor::new(data)).ok()?;
                    (plist.as_dictionary()?.get("Label")?.as_string()? == label.name())
                        .then_some(path)
                })?;
                Some((*label, path.into_os_string().into_string().ok()?))
            })
            .collect()
    }
    fn batch(&self, verb: &str, jobs: &Jobs) -> Result<()> {
        let paths: Vec<_> = jobs.values().map(String::as_str).collect();
        for chunk in paths.chunks(64) {
            self.require_state("Booted")?;
            let mut args = vec![verb, "-w"];
            args.extend_from_slice(chunk);
            match self.spawn(&args) {
                Err(e @ Error::NoSuchDevice(_)) => return Err(e),
                Err(Error::Timeout { .. }) => break,
                _ => (),
            }
        }
        Ok(())
    }
    pub(super) fn stop_services(
        &self,
        labels: &[ManagedLabel],
        disabled: &Labels,
        report: Report,
    ) -> Result<()> {
        // Both callers just read the overrides. Only the loaded jobs are still unknown.
        if let Ok(loaded) = self.loaded() {
            let pending = still_to_stop(labels, disabled, &loaded);
            if pending.is_empty() {
                report(&format!(
                    "  all {} services were already stopped",
                    labels.len()
                ));
                return Ok(());
            }
            let Some(root) = self.runtime_root() else {
                return self.stop_individually(labels, &pending, report);
            };
            let jobs = self.jobs(&root, &pending);
            if !jobs.is_empty() {
                self.batch("unload", &jobs)?;
                if let Ok((after, loaded)) = self.state() {
                    let rest = still_to_stop(&pending, &after, &loaded);
                    report(&format!(
                        "  {}/{} services stopped in one batch",
                        pending.len() - rest.len(),
                        pending.len()
                    ));
                    // With no further writes this snapshot is also the final verification.
                    if rest.is_empty() {
                        return verify_stopped(labels, &after);
                    }
                    return self.stop_individually(labels, &rest, report);
                }
            }
            return self.stop_individually(labels, &pending, report);
        }
        self.stop_individually(labels, labels, report)
    }
    fn stop_individually(
        &self,
        labels: &[ManagedLabel],
        remaining: &[ManagedLabel],
        report: Report,
    ) -> Result<()> {
        self.apply(remaining, &[], true, report)?;
        verify_stopped(labels, &self.disabled()?)
    }
    pub(super) fn start_services(
        &self,
        labels: &[ManagedLabel],
        report: Report,
    ) -> Result<Vec<String>> {
        let (mut disabled, mut loaded) = self.state()?;
        let mut pending: Vec<_> = labels
            .iter()
            .filter(|l| disabled.contains(l.name()) || !loaded.contains(l.name()))
            .copied()
            .collect();
        let root = if pending.is_empty() {
            None
        } else {
            self.runtime_root()
        };
        let jobs = root
            .as_deref()
            .map(|r| self.jobs(r, &pending))
            .unwrap_or_default();
        let loadable = |l: &ManagedLabel| root.is_none() || jobs.contains_key(l);
        pending.retain(|l| disabled.contains(l.name()) || loadable(l));
        if pending.is_empty() {
            report(&format!(
                "  all {} services were already running",
                labels.len()
            ));
            return Ok(vec![]);
        }
        if !jobs.is_empty() {
            self.batch("load", &jobs)?;
            (disabled, loaded) = self.state()?;
            let done = pending
                .iter()
                .filter(|l| {
                    !disabled.contains(l.name()) && (loaded.contains(l.name()) || !loadable(l))
                })
                .count();
            report(&format!(
                "  {done}/{} services started in one batch",
                pending.len()
            ));
        }
        let enable: Vec<_> = pending
            .iter()
            .filter(|l| disabled.contains(l.name()))
            .copied()
            .collect();
        self.apply(&[], &enable, false, report)?;
        let mut changed = !enable.is_empty();
        for (l, path) in &jobs {
            if !loaded.contains(l.name()) {
                self.require_state("Booted")?;
                if let Err(e @ Error::NoSuchDevice(_)) = self.spawn(&["bootstrap", "system", path])
                {
                    return Err(e);
                }
                changed = true;
            }
        }
        if changed {
            (disabled, loaded) = self.state()?
        }
        let still: Vec<_> = pending
            .iter()
            .filter(|l| disabled.contains(l.name()))
            .copied()
            .collect();
        if !still.is_empty() {
            return Err(Error::Other(format!(
                "{} of {} services are still disabled: {}",
                still.len(),
                pending.len(),
                still
                    .iter()
                    .map(|l| l.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        Ok(pending
            .into_iter()
            .filter(|l| !loaded.contains(l.name()) && loadable(l))
            .map(|l| l.to_string())
            .collect())
    }
}

fn still_to_stop(labels: &[ManagedLabel], disabled: &Labels, loaded: &Labels) -> Vec<ManagedLabel> {
    labels
        .iter()
        .filter(|l| !disabled.contains(l.name()) || loaded.contains(l.name()))
        .copied()
        .collect()
}

fn verify_stopped(labels: &[ManagedLabel], after: &Labels) -> Result<()> {
    let missing = labels.iter().filter(|l| !after.contains(l.name())).count();
    if missing > 0 {
        return Err(Error::Other(format!(
            "{missing} of {} disable overrides did not take",
            labels.len()
        )));
    }
    Ok(())
}
