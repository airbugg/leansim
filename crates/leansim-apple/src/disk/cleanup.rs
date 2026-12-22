use super::{DeviceDirectory, inventory};
use crate::{Device, fs_writes, launchd::Session, simctl::check_cancelled};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::dir::{Dir, identity, is_dir};
use crate::{Error, Result};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub downside: &'static str,
    pub recovery: &'static str,
    pub risk: &'static str,
    pub default_selected: bool,
    pub can_clean: bool,
}

pub const CATEGORIES: [Category; 5] = [
    Category {
        id: "caches",
        name: "System & App Caches",
        description: "Generated cache files belonging to iOS and installed apps.",
        downside: "Next launches may be slower; downloaded or offline cache content can disappear.",
        recovery: "Old cache contents stay deleted; apps build new caches as needed.",
        risk: "Lower risk",
        default_selected: true,
        can_clean: true,
    },
    Category {
        id: "logs",
        name: "Logs & Diagnostics",
        description: "Unified logs, signposts, symbol text, crash logs, and app log folders.",
        downside: "Existing diagnostic and crash history is deleted.",
        recovery: "Old history stays deleted; future runs create new logs.",
        risk: "Lower risk",
        default_selected: true,
        can_clean: true,
    },
    Category {
        id: "temporary",
        name: "Temporary Files",
        description: "Files in simulator and app temporary directories.",
        downside: "Apps that misuse temporary storage may lose in-progress work.",
        recovery: "Old contents stay deleted; apps create new temporary files as needed.",
        risk: "Lower risk",
        default_selected: true,
        can_clean: true,
    },
    Category {
        id: "linguistic-data",
        name: "Downloaded Language Data",
        description: "On-demand language models used by Siri, Search, and text analysis.",
        downside: "Language-aware features may be limited until iOS downloads the package again.",
        recovery: "iOS downloads the language package again when a feature needs it.",
        risk: "Restored on demand",
        default_selected: false,
        can_clean: true,
    },
    Category {
        id: "required-siri-assets",
        name: "Required Siri Assets",
        description: "Siri understanding, speech, voice, and accessibility downloads restored by iOS.",
        downside: "Manual deletion is unsupported, and iOS promptly downloads required assets again.",
        recovery: "Required assets return automatically after boot.",
        risk: "System managed",
        default_selected: false,
        can_clean: false,
    },
];

#[derive(Debug, Serialize)]
pub struct Measurement {
    #[serde(flatten)]
    pub category: Category,
    pub bytes: u64,
    pub targets: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    #[serde(skip)]
    pub skipped: Vec<PathBuf>,
    pub udid: String,
    pub total_bytes: u64,
    pub cleanable_bytes: u64,
    pub categories: Vec<Measurement>,
    pub storage: [inventory::Storage; 4],
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupResult {
    #[serde(skip)]
    pub skipped: Vec<PathBuf>,
    pub udid: String,
    pub category_ids: Vec<&'static str>,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub reclaimed_bytes: u64,
    pub was_booted: bool,
    pub boot_state_restored: bool,
}

#[derive(Debug)]
pub struct Selection {
    udid: String,
    ids: Vec<&'static str>,
}

impl Selection {
    pub fn confirmed(udid: &str, categories: &str, confirm: bool) -> Result<Self> {
        if !confirm {
            return Err(Error::Other(format!(
                "disk-clean permanently deletes data; pass --confirm after reviewing `leansim disk-plan {udid}`"
            )));
        }
        let mut ids = Vec::new();
        for id in leansim_core::split_list(categories) {
            let Some(category) = CATEGORIES.iter().find(|c| c.id == id) else {
                return Err(Error::Other(format!(
                    "unknown disk cleanup category {id:?}"
                )));
            };
            if !category.can_clean {
                return Err(Error::Other(format!(
                    "disk cleanup category {id:?} is measured only and cannot be cleaned"
                )));
            }
            ids.push(category.id);
        }
        if ids.is_empty() {
            return Err(Error::Other(
                "select at least one cleanable disk category".into(),
            ));
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(Self {
            udid: udid.into(),
            ids,
        })
    }

    fn check(&self, id: &str) -> Result<()> {
        if self.udid != id {
            return Err(Error::Other(
                "disk cleanup confirmation is for a different simulator".into(),
            ));
        }
        Ok(())
    }
}

const ASSETS: &str = "private/var/MobileAsset/AssetsV2";
const LANGUAGE: &str = "com_apple_MobileAsset_LinguisticData";
const REQUIRED: [&str; 4] = [
    "com_apple_MobileAsset_UAF_Siri_",
    "com_apple_MobileAsset_TTS",
    "com_apple_MobileAsset_VoiceServices_",
    "com_apple_MobileAsset_VoiceTrigger",
];

type Identity = (u64, u64);

struct Candidate {
    id: &'static str,
    path: PathBuf,
    discovered: Option<Identity>,
}

fn candidates(
    data: &Dir,
    selection: Option<&Selection>,
    skipped: &mut Vec<PathBuf>,
) -> Result<Vec<Candidate>> {
    let mut paths = Vec::new();
    let mut containers = HashSet::new();
    let mut selected_logs = HashSet::new();
    for path in [
        "Library/Logs",
        "var/log",
        "var/db/diagnostics",
        "var/db/uuidtext",
    ] {
        let discovered = if selection.is_some_and(|s| s.ids.contains(&"logs")) {
            let Some(dir) = data.resolve(Path::new(path), false, &HashSet::new(), skipped)? else {
                continue;
            };
            selected_logs.insert(dir.identity);
            Some(dir.identity)
        } else {
            None
        };
        paths.push(Candidate {
            id: "logs",
            path: path.into(),
            discovered,
        });
    }
    data.walk(false, |dir, name, stat| {
        let id = match name.to_str() {
            Some("Caches") => Some("caches"),
            Some("tmp") => Some("temporary"),
            Some("Logs") => Some("logs"),
            _ => None,
        };
        if !is_dir(stat) {
            if id.is_some() && stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
                skipped.push(dir.path.join(name));
            }
            return Ok(false);
        }
        // Launch job folders are never written, so never searched for cleanup targets either.
        if dir.matches(
            name,
            stat,
            &[
                "Documents",
                "Mobile Documents",
                "Media",
                "MobileAsset",
                "LaunchAgents",
                "LaunchDaemons",
            ],
        )? || (containers.contains(&dir.identity) && dir.matches(name, stat, &["Bundle"])?)
        {
            return Ok(false);
        }
        if dir.identity == data.identity && dir.matches(name, stat, &["Containers"])? {
            containers.insert(identity(stat));
        }
        // Selected roots are measured separately. Their children can include
        // unreadable empty directories which only unlinkat can remove.
        if selected_logs.contains(&identity(stat)) {
            return Ok(false);
        }
        if let Some(id) = id {
            let path = dir.path.strip_prefix(&data.path).unwrap().join(name);
            if id != "logs" || !path.iter().any(|part| part == "tmp") {
                paths.push(Candidate {
                    id,
                    path,
                    discovered: Some(identity(stat)),
                });
                if selection.is_some_and(|s| s.ids.contains(&id)) {
                    return Ok(false);
                }
            }
            return Ok(id != "caches");
        }
        Ok(true)
    })
    .map_err(|e| Error::Other(format!("scan System & App Caches: {e}")))?;
    let assets = Path::new(ASSETS);
    paths.push(Candidate {
        id: "linguistic-data",
        path: assets.join(LANGUAGE),
        discovered: None,
    });
    if selection.is_none()
        && let Some(dir) = data.resolve(assets, false, &HashSet::new(), skipped)?
    {
        for name in dir.names()? {
            if REQUIRED
                .iter()
                .any(|prefix| name.as_encoded_bytes().starts_with(prefix.as_bytes()))
            {
                paths.push(Candidate {
                    id: "required-siri-assets",
                    path: assets.join(name),
                    discovered: None,
                });
            }
        }
    }
    Ok(paths)
}

pub(crate) struct Target {
    id: &'static str,
    pub(crate) path: PathBuf,
    pub(crate) identity: Identity,
    bytes: u64,
}

fn scan(
    data: &Dir,
    selection: Option<&Selection>,
    measure: bool,
    skipped: &mut Vec<PathBuf>,
) -> Result<Vec<Target>> {
    let mut paths = candidates(data, selection, skipped)?;
    // An alias can differ in byte length. Visit ancestors first, then compare
    // every component's identity with the roots already included.
    paths.sort_by_key(|c| c.path.components().count());
    let mut covered = HashSet::new();
    let mut targets = Vec::new();
    for Candidate {
        id,
        path,
        discovered,
    } in paths
    {
        if selection.is_some_and(|s| !s.ids.contains(&id)) {
            continue;
        }
        let Some(dir) = data.resolve(&path, false, &covered, skipped)? else {
            continue;
        };
        if discovered.is_some_and(|old| old != dir.identity) {
            return Err(Error::Other(
                "cleanup target changed after discovery".into(),
            ));
        }
        covered.insert(dir.identity);
        let bytes = if measure {
            inventory::measure_tree(&dir, false, selection.is_some())
                .map_err(|e| Error::Other(format!("measure {}: {e}", dir.path.display())))?
        } else {
            0
        };
        targets.push(Target {
            id,
            path,
            identity: dir.identity,
            bytes,
        });
    }
    targets.sort_by(|a, b| {
        a.id.cmp(b.id)
            .then(a.path.as_os_str().len().cmp(&b.path.as_os_str().len()))
            .then_with(|| a.path.cmp(&b.path))
    });
    skipped.sort();
    skipped.dedup();
    Ok(targets)
}

fn total(targets: &[Target]) -> u64 {
    targets
        .iter()
        .fold(0u64, |sum, t| sum.saturating_add(t.bytes))
}

pub(super) fn plan_at(udid: &str, data: &Dir) -> Result<Plan> {
    let mut skipped = Vec::new();
    let targets = scan(data, None, true, &mut skipped)?;
    let mut categories = Vec::new();
    let mut cleanable_bytes = 0u64;
    for category in CATEGORIES {
        let mut row = Measurement {
            category,
            bytes: 0,
            targets: 0,
        };
        for target in targets.iter().filter(|t| t.id == category.id) {
            row.bytes = row.bytes.saturating_add(target.bytes);
            row.targets += 1;
        }
        if category.can_clean {
            cleanable_bytes = cleanable_bytes.saturating_add(row.bytes);
        }
        categories.push(row);
    }
    Ok(Plan {
        udid: udid.into(),
        total_bytes: total(&targets),
        cleanable_bytes,
        categories,
        storage: inventory::storage(data)?,
        skipped,
    })
}

pub(crate) trait Lifecycle {
    fn check_idle(&self) -> Result<()>;
    fn shutdown_and_wait(&self, device: &Device) -> Result<()>;
    fn boot_and_wait(&self, device: &Device, check_pin: &dyn Fn() -> Result<()>) -> Result<()>;
}

#[derive(Debug)]
pub struct CleanupFailure {
    pub error: Error,
    pub cleared: Vec<PathBuf>,
    pub removed_entries: u64,
}

impl std::fmt::Display for CleanupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)?;
        if self.removed_entries > 0 {
            let noun = if self.removed_entries == 1 {
                "entry"
            } else {
                "entries"
            };
            write!(f, "\nAlready removed {} {noun}.", self.removed_entries)?;
            for path in &self.cleared {
                write!(f, "\nCleared {}", path.display())?;
            }
        }
        Ok(())
    }
}
impl std::error::Error for CleanupFailure {}
impl From<Error> for CleanupFailure {
    fn from(error: Error) -> Self {
        Self {
            error,
            cleared: Vec::new(),
            removed_entries: 0,
        }
    }
}
type Outcome = std::result::Result<CleanupResult, CleanupFailure>;

pub fn clean(session: &Session, selection: Selection, preserve: bool) -> Outcome {
    clean_device(session.device(), selection, preserve, session, || {
        session.confirm()
    })
}

pub(super) fn clean_device(
    device: &Device,
    selection: Selection,
    preserve: bool,
    lifecycle: &dyn Lifecycle,
    find: impl Fn() -> Result<Device>,
) -> Outcome {
    let udid = &device.udid;
    selection.check(udid)?;
    check_cancelled().map_err(Error::from)?;
    let pinned = DeviceDirectory::open(device, false)?;
    let data = pinned.data()?;
    let restore = match device.state.as_str() {
        "Shutdown" => false,
        "Booted" => preserve,
        _ => {
            return Err(Error::Other(format!(
                "refusing disk cleanup: simulator {udid} is not shut down"
            ))
            .into());
        }
    };

    let mut cleared = Vec::new();
    let mut removed_entries = 0;
    let mut can_restore = false;
    let mut result = (|| -> Result<CleanupResult> {
        if device.is_booted() {
            lifecycle.shutdown_and_wait(device)?;
        }
        can_restore = true;
        let mut skipped = Vec::new();
        let before = scan(&data, Some(&selection), true, &mut skipped)?;
        can_restore = false;
        let current = find()?;
        if current.state != "Shutdown" || current.udid != *udid || current.set != device.set {
            return Err(Error::Other(format!(
                "refusing disk cleanup: simulator {udid} changed or is not shut down"
            )));
        }
        pinned.check(&current)?;
        can_restore = true;
        let old: HashMap<_, _> = before.iter().map(|t| (&t.path, t.identity)).collect();
        let targets = scan(&data, Some(&selection), false, &mut skipped)?;
        for t in &targets {
            if old.get(&t.path).is_some_and(|id| *id != t.identity) {
                return Err(Error::Other(
                    "cleanup target changed after discovery".into(),
                ));
            }
        }
        for target in targets {
            can_restore = false;
            check_cancelled()?;
            lifecycle.check_idle()?;
            pinned.check(device)?;
            can_restore = true;
            let start = removed_entries;
            fs_writes::clear_directory_contents(&data, &target, &mut removed_entries).map_err(
                |e| {
                    Error::Other(format!(
                        "clean {}: {e}",
                        data.path.join(&target.path).display()
                    ))
                },
            )?;
            if removed_entries > start {
                cleared.push(target.path);
            }
        }
        let before_bytes = total(&before);
        let after_bytes = total(&scan(&data, Some(&selection), true, &mut skipped)?);
        check_cancelled()?;
        Ok(CleanupResult {
            udid: udid.clone(),
            category_ids: selection.ids,
            before_bytes,
            after_bytes,
            reclaimed_bytes: before_bytes.saturating_sub(after_bytes),
            was_booted: device.is_booted(),
            boot_state_restored: restore,
            skipped,
        })
    })();
    if restore && (can_restore || check_cancelled().is_err()) {
        let restored =
            crate::simctl::cleanup(|| lifecycle.boot_and_wait(device, &|| pinned.check(device)));
        if let Err(e) = restored {
            result = Err(Error::Other(match result {
                Err(err) => format!("{err}; additionally could not restore boot state: {e}"),
                Ok(_) => format!("disk cleanup finished, but could not restore boot state: {e}"),
            }));
        }
    }
    if result.is_ok()
        && let Err(e) = check_cancelled()
    {
        result = Err(e.into());
    }
    result.map_err(|error| CleanupFailure {
        error,
        cleared,
        removed_entries,
    })
}
