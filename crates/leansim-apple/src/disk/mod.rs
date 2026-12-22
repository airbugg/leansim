//! Allocated storage and permanent, opt-in cleanup for one exact simulator.
mod cleanup;
pub(crate) mod dir;
mod inventory;
mod usage;

use crate::{Device, DeviceSets, Error, Result, Simctl};
use dir::Dir;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

pub use cleanup::{
    CATEGORIES, Category, CleanupFailure, CleanupResult, Measurement, Plan, Selection, clean,
};
pub(crate) use cleanup::{Lifecycle, Target};
pub use dir::raise_limit as raise_descriptor_limit;
pub use inventory::STORAGE;
pub use usage::DiskMeasurement;

struct DeviceDirectory {
    root: Dir,
    parent: Dir,
    data_id: (u64, u64),
}

pub(crate) fn reported_root(device: &Device) -> Result<&Path> {
    let path = &device.data_path;
    if path.as_os_str().is_empty() {
        return Err(Error::Other(format!(
            "simctl reported no data path for {}",
            device.udid
        )));
    }
    if path.is_absolute()
        && crate::device::valid_udid(&device.udid)
        && path
            .as_os_str()
            .as_bytes()
            .ends_with(format!("/{}/data", device.udid).as_bytes())
        && !path.components().any(|c| c == Component::ParentDir)
        && let Some(parent) = path.parent()
        && let Some(root) = parent.parent()
    {
        return Ok(root);
    }
    Err(Error::Other(format!(
        "invalid simulator data path for {}",
        device.udid
    )))
}

impl DeviceDirectory {
    fn open(device: &Device, size: bool) -> Result<Self> {
        let reported = reported_root(device)?;
        let root = open_root(device)?;
        if Dir::set_root(reported)?.identity != root.identity {
            return Err(Error::Other(format!(
                "invalid simulator data path for {}",
                device.udid
            )));
        }
        let name = OsStr::new(&device.udid);
        let stat = root.stat(name, true)?;
        if !dir::is_dir(&stat) {
            return Err(Error::Other(
                "simulator device path is not a real directory".into(),
            ));
        }
        let mut parent = root.child(name, &stat).map_err(|e| {
            if size {
                usage::open_error(device.data_path.parent().unwrap(), e)
            } else {
                Error::Io(e)
            }
        })?;
        parent.path = device.data_path.parent().unwrap().to_owned();
        let stat = parent.stat("data".as_ref(), true).map_err(|e| {
            Error::Other(format!(
                "locate simulator data: lstat {}: {}",
                device.data_path.display(),
                e.to_string()
                    .split(" (os error")
                    .next()
                    .unwrap()
                    .to_lowercase()
            ))
        })?;
        if !dir::is_dir(&stat) {
            return Err(Error::Other(format!(
                "simulator data path is not a real directory: {}",
                device.data_path.display()
            )));
        }
        Ok(Self {
            root,
            parent,
            data_id: dir::identity(&stat),
        })
    }

    fn data(&self) -> Result<Dir> {
        let name = OsStr::new("data");
        let stat = self.parent.stat(name, true)?;
        if dir::identity(&stat) != self.data_id {
            return Err(Error::Other(
                "simulator data directory changed while opening it".into(),
            ));
        }
        Ok(self.parent.child(name, &stat)?)
    }

    fn check(&self, device: &Device) -> Result<()> {
        #[derive(serde::Deserialize)]
        struct Record {
            #[serde(rename = "UDID")]
            udid: String,
            state: u32,
            #[serde(rename = "isDeleted", default)]
            deleted: bool,
        }
        let current = || -> Option<()> {
            let file = self.parent.regular_file("device.plist").ok()?;
            let record: Record = plist::from_reader(file).ok()?;
            let reported = reported_root(device).ok()?;
            let still_pinned = |path: &Path| {
                path.metadata()
                    .is_ok_and(|m| (m.dev(), m.ino()) == self.root.identity)
            };
            (record.udid == device.udid
                && record.state == 1
                && !record.deleted
                && still_pinned(reported)
                && (reported == self.root.path || still_pinned(&self.root.path))
                && dir::identity(&self.root.stat(device.udid.as_ref(), true).ok()?)
                    == self.parent.identity
                && dir::identity(&self.parent.stat("data".as_ref(), true).ok()?) == self.data_id)
                .then_some(())
        };
        let checked = current();
        crate::simctl::check_cancelled()?;
        checked.ok_or_else(|| {
            Error::Other(format!(
                "refusing disk cleanup: simulator {} changed or is not shut down",
                device.udid
            ))
        })
    }
}

pub(crate) fn open_root(device: &Device) -> Result<Dir> {
    Ok(Dir::set_root(&crate::device::set_path(
        device.set_token(),
    )?)?)
}

pub(crate) fn open_parent(device: &Device) -> Result<Dir> {
    Ok(DeviceDirectory::open(device, false)?.parent)
}

pub(crate) fn open_data(device: &Device) -> Result<Dir> {
    DeviceDirectory::open(device, false)?.data()
}

pub fn device_disk_usage(device: &Device) -> Result<DiskMeasurement> {
    usage::measure(DeviceDirectory::open(device, true)?.parent)
}

pub fn plan(sets: &DeviceSets, simctl: &Simctl, udid: &str) -> Result<Plan> {
    let device = sets.find(simctl, udid)?;
    cleanup::plan_at(udid, &open_data(&device)?)
}

#[cfg(test)]
mod tests;
