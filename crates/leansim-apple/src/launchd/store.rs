use super::{Labels, ManagedLabel, Report, Session, legacy::RestoreLabel, managed};
use crate::fs_writes::StoreDir;
use leansim_core::delta;
use plist::{Dictionary, Value};
use std::io;

fn entries(file: io::Result<Vec<u8>>) -> io::Result<Dictionary> {
    let f = match file {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Dictionary::new()),
        other => other?,
    };
    Value::from_reader(io::Cursor::new(f))
        .map_err(io::Error::other)?
        .into_dictionary()
        .ok_or(io::ErrorKind::InvalidData.into())
}

fn disabled(dict: &Dictionary) -> Labels {
    dict.iter()
        .filter(|(_, v)| v.as_boolean() == Some(true))
        .map(|(k, _)| k.clone())
        .collect()
}

enum Changes<'a> {
    Seed(&'a [ManagedLabel]),
    Missing(&'a [ManagedLabel]),
    Managed {
        disable: &'a [ManagedLabel],
        enable: &'a [ManagedLabel],
    },
    Restore(&'a [RestoreLabel]),
}

impl Session<'_> {
    fn store_path(&self) -> std::path::PathBuf {
        self.store_root.join(format!(
            "com.apple.CoreSimulator.SimDevice.{}",
            self.device.udid
        ))
    }
    pub(crate) fn stored_disabled(&self) -> io::Result<Labels> {
        let path = self.store_path();
        let current = entries(StoreDir::open(&path, false).and_then(|dir| dir.read()))?;
        Ok(disabled(&current))
    }
    pub(super) fn stored_enabled(&self) -> io::Result<Labels> {
        let path = self.store_path();
        let current = entries(StoreDir::open(&path, false).and_then(|dir| dir.read()))?;
        Ok(current
            .iter()
            .filter(|(_, v)| v.as_boolean() == Some(false))
            .map(|(k, _)| k.clone())
            .collect())
    }
    /// Every service the list has an entry for, on or off.
    pub(super) fn stored_labels(&self) -> io::Result<Labels> {
        let path = self.store_path();
        let current = entries(StoreDir::open(&path, false).and_then(|dir| dir.read()))?;
        Ok(current.keys().cloned().collect())
    }
    pub(super) fn configure_store(
        &self,
        desired: &[ManagedLabel],
        report: Report,
    ) -> crate::Result<bool> {
        let desired = desired.iter().map(ToString::to_string).collect();
        let plan = delta(&self.stored_disabled()?, &desired);
        if plan.is_empty() {
            return Ok(false);
        }
        report(&format!(
            "Reconfiguring {} background services while the simulator is off...",
            plan.to_disable.len() + plan.to_enable.len()
        ));
        self.merge_store(Changes::Managed {
            disable: &managed(&plan.to_disable)?,
            enable: &managed(&plan.to_enable)?,
        })?;
        Ok(true)
    }

    pub(super) fn restore_auto(&self, enable: &[RestoreLabel]) -> crate::Result<()> {
        self.merge_store(Changes::Restore(enable)).map(drop)
    }

    pub(crate) fn seed_store(&self, desired: &[ManagedLabel]) -> crate::Result<usize> {
        self.merge_store(Changes::Seed(desired))
    }

    pub(super) fn add_missing(&self, labels: &[ManagedLabel]) -> crate::Result<usize> {
        self.merge_store(Changes::Missing(labels))
    }

    fn merge_store(&self, changes: Changes<'_>) -> crate::Result<usize> {
        self.require_state("Shutdown")?;
        let path = self.store_path();
        // Re-read under the directory lock so concurrent merges don't lose unrelated keys.
        let dir = StoreDir::open(&path, true)?;
        let mut dict = entries(dir.read())?;
        let mut added = 0;
        match changes {
            Changes::Seed(labels) => {
                for l in labels {
                    if dict.get(l.name()).and_then(Value::as_boolean) != Some(true) {
                        dict.insert(l.to_string(), Value::Boolean(true));
                        added += 1;
                    }
                }
                if added == 0 {
                    return Ok(0);
                }
            }
            Changes::Missing(labels) => {
                for l in labels {
                    if !dict.contains_key(l.name()) {
                        dict.insert(l.to_string(), Value::Boolean(true));
                        added += 1;
                    }
                }
                if added == 0 {
                    return Ok(0);
                }
            }
            Changes::Managed { disable, enable } => {
                for (labels, value) in [(disable, true), (enable, false)] {
                    for l in labels {
                        dict.insert(l.to_string(), Value::Boolean(value));
                    }
                }
            }
            Changes::Restore(labels) => {
                for l in labels {
                    dict.insert(l.name().into(), Value::Boolean(false));
                }
            }
        }
        dict.sort_keys();
        let mut bytes = Vec::new();
        Value::Dictionary(dict)
            .to_writer_xml(&mut bytes)
            .map_err(io::Error::other)?;
        self.check_pin()?;
        dir.write(&bytes, self.runner.cancel_flag())?;
        Ok(added)
    }
}
