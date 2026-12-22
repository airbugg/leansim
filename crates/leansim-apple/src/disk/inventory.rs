use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::dir::{Dir, is_dir};
use crate::{Error, Result};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Storage {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub bytes: u64,
}

pub const STORAGE: [Storage; 4] = [
    Storage {
        id: "installed-apps",
        name: "Installed Apps",
        description: "Developer-installed app and test-runner bundles. Built-in apps live in the shared runtime.",
        bytes: 0,
    },
    Storage {
        id: "documents",
        name: "Documents",
        description: "Files in app and app-group Documents directories.",
        bytes: 0,
    },
    Storage {
        id: "app-data",
        name: "App Data",
        description: "Preferences, databases, and support files outside Documents and cleanup categories.",
        bytes: 0,
    },
    Storage {
        id: "user-media",
        name: "User Media",
        description: "Photos, videos, downloads, and other files in the simulator media library.",
        bytes: 0,
    },
];

// Unlike du, the Go inventory adds blocks for each name, including hard links.
pub(super) fn allocated(dir: &Dir, app_data: bool) -> io::Result<u64> {
    measure_tree(dir, app_data, false)
}

pub(super) fn measure_tree(dir: &Dir, app_data: bool, allow_denied: bool) -> io::Result<u64> {
    let mut bytes = dir.file.metadata()?.blocks().saturating_mul(512);
    dir.walk(allow_denied, |parent, name, stat| {
        if app_data
            && is_dir(stat)
            && parent.matches(name, stat, &["Caches", "Documents", "Logs", "tmp"])?
        {
            return Ok(false);
        }
        bytes = bytes.saturating_add((stat.st_blocks.max(0) as u64).saturating_mul(512));
        Ok(true)
    })?;
    Ok(bytes)
}

fn directory_bytes(data: &Dir, relative: &Path) -> io::Result<u64> {
    match data.descendant(relative, false)? {
        Some(dir) => allocated(&dir, false),
        None => Ok(0),
    }
}

fn measure(data: &Dir, id: &str) -> io::Result<u64> {
    match id {
        "installed-apps" => {
            return directory_bytes(data, Path::new("Containers/Bundle/Application"));
        }
        "user-media" => return directory_bytes(data, Path::new("Media")),
        _ => {}
    }
    let mut bytes = 0u64;
    for root in ["Containers/Data/Application", "Containers/Shared/AppGroup"] {
        let Some(root) = data.descendant(Path::new(root), false)? else {
            continue;
        };
        if id == "app-data" {
            bytes = bytes.saturating_add(allocated(&root, true)?);
        } else {
            for name in root.names()? {
                let stat = root.stat(&name, true)?;
                if is_dir(&stat) {
                    bytes = bytes.saturating_add(directory_bytes(
                        &root.child(&name, &stat)?,
                        Path::new("Documents"),
                    )?);
                }
            }
        }
    }
    Ok(bytes)
}

pub(super) fn storage(data: &Dir) -> Result<[Storage; 4]> {
    let mut rows = STORAGE;
    for row in &mut rows {
        row.bytes = measure(data, row.id)
            .map_err(|e| Error::Other(format!("measure {}: {e}", row.name)))?;
    }
    Ok(rows)
}
