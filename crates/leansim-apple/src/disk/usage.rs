use super::dir::{Dir, identity, is_dir};
use crate::{Error, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Serialize)]
pub struct DiskMeasurement {
    pub bytes: u64,
}

struct Usage {
    links: Mutex<HashSet<(u64, u64)>>,
    errors: Mutex<Vec<String>>,
}

fn diagnostic(path: &Path, error: io::Error) -> String {
    let message = error.to_string();
    let message = message.split(" (os error").next().unwrap();
    format!("du: {}: {message}", path.display())
}

impl Usage {
    fn warn(&self, path: &Path, error: io::Error) {
        self.errors.lock().unwrap().push(diagnostic(path, error));
    }

    fn entries(&self, dir: &Dir) -> std::vec::IntoIter<std::ffi::OsString> {
        dir.names()
            .unwrap_or_else(|err| {
                self.warn(&dir.path, err);
                Vec::new()
            })
            .into_iter()
    }

    fn walk(&self, root: Dir, mut queue: Option<&mut Vec<Dir>>) -> u64 {
        let mut blocks = 0u64;
        let entries = self.entries(&root);
        let mut stack = vec![(root, entries)];
        while let Some((dir, names)) = stack.last_mut() {
            if crate::simctl::check_cancelled().is_err() {
                break;
            }
            let Some(name) = names.next() else {
                stack.pop();
                continue;
            };
            let stat = match dir.stat(&name, false) {
                Ok(stat) => stat,
                Err(err) => {
                    self.warn(&dir.path.join(name), err);
                    continue;
                }
            };
            if stat.st_nlink > 1 && !self.links.lock().unwrap().insert(identity(&stat)) {
                continue;
            }
            if is_dir(&stat) {
                let child = match dir.child(&name, &stat) {
                    Ok(child) => child,
                    Err(err) => {
                        self.warn(&dir.path.join(name), err);
                        continue;
                    }
                };
                if let Some(q) = &mut queue
                    && q.len() < 4
                    && name != "data"
                    && stack.len() <= 2
                {
                    q.push(child);
                } else {
                    let entries = self.entries(&child);
                    stack.push((child, entries));
                }
            }
            blocks = blocks.saturating_add(stat.st_blocks.max(0) as u64);
        }
        blocks
    }
}

pub(super) fn open_error(path: &Path, e: io::Error) -> Error {
    Error::Other(format!(
        "measure simulator disk usage: exit status 1: {}",
        diagnostic(path, e)
    ))
}

pub(super) fn measure(root: Dir) -> Result<DiskMeasurement> {
    let path = root.path.clone();
    let usage = Usage {
        links: Mutex::new(HashSet::from([root.identity])),
        errors: Mutex::default(),
    };
    // Split at the device and data roots, bounding both workers and open handles.
    let mut jobs = Vec::new();
    let mut blocks = root
        .file
        .metadata()?
        .blocks()
        .saturating_add(usage.walk(root, Some(&mut jobs)));
    std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .into_iter()
            .map(|dir| scope.spawn(|| usage.walk(dir, None)))
            .collect();
        for h in handles {
            blocks = blocks.saturating_add(h.join().unwrap());
        }
    });
    crate::simctl::check_cancelled()?;
    let kib = blocks.div_ceil(2);
    let mut errors = usage.errors.into_inner().unwrap();
    if !errors.is_empty() {
        errors.sort();
        return Err(Error::Other(format!(
            "measure simulator disk usage: exit status 1: {}\n{kib}\t{}",
            errors.join("\n"),
            path.display()
        )));
    }
    Ok(DiskMeasurement {
        bytes: kib.saturating_mul(1024),
    })
}

#[test]
fn disk_uses_allocated_blocks_rounded_to_kib() {
    use std::os::unix::fs::MetadataExt;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/measure");
    let mut blocks = dir.metadata().unwrap().blocks();
    for file in dir.read_dir().unwrap() {
        blocks += file.unwrap().metadata().unwrap().blocks();
    }
    let allocated_bytes = |path: &Path| measure(Dir::open(path).ok()?).ok().map(|m| m.bytes);
    assert_eq!(allocated_bytes(&dir), Some(blocks.div_ceil(2) * 1024));
    assert_eq!(allocated_bytes(&dir.join("nonexistent")), None);
}
