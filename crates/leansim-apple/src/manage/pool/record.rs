//! What a pool owns, as stored on disk. Every simulator is in the record before
//! or as soon as it exists, so a crash at any point leaves it attributable.
use crate::{
    Device, Error, Result,
    device::{ListedDevice, Listing, parse_runtime, set_path, valid_udid},
    fs_writes::PoolDir,
};
use leansim_core::Profile;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// How long CoreSimulator may still finish a clone whose command was killed or
/// failed, counted from when that was noticed.
const LATE_CLONE: u64 = 60;

/// The simulator name every member has. It is also a directory name and part of
/// a Detox query, so it is limited to characters that are plain in both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolName(String);

impl PoolName {
    pub fn parse(raw: &str) -> Result<Self> {
        let plain = |c: char| c.is_ascii_alphanumeric() || " -_.()".contains(c);
        if raw.is_empty()
            || raw.len() > 64
            || !raw.chars().all(plain)
            || raw.starts_with(['.', ' ', '-'])
            || raw.ends_with(' ')
        {
            return Err(Error::Other(format!(
                "invalid pool name {}: use 1 to 64 ASCII letters, digits, spaces or -_.() and start with a letter, digit, _ or bracket",
                super::super::quote(raw)
            )));
        }
        Ok(Self(raw.into()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Whether Detox's applesimutils could take `name` for this one. It compares
    /// with `==[cd]`, which ignores case and accents. Without Unicode tables, any
    /// non-ASCII character may stand for one character of the pool's name (é) or
    /// for none (a combining accent). So no accented letter is missed, and some
    /// names are refused that did not have to be.
    pub(super) fn matches(&self, name: &str) -> bool {
        let pool = self.0.as_bytes();
        // How much of the pool's name the characters so far can stand for.
        let mut ends = BTreeSet::from([0]);
        for c in name.chars() {
            let fits = |&&i: &&usize| {
                pool.get(i)
                    .is_some_and(|&p| !c.is_ascii() || c.eq_ignore_ascii_case(&p.into()))
            };
            let mut next: BTreeSet<_> = ends.iter().filter(fits).map(|i| i + 1).collect();
            if !c.is_ascii() {
                next.extend(ends);
            }
            ends = next;
        }
        ends.contains(&pool.len())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "stage",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Member {
    /// Written before `simctl clone` runs. The label is random and is the new
    /// simulator's name, so a device that has it can only be this clone.
    /// `lost_since` is unset while the command that wrote it may still run.
    Cloning {
        label: String,
        lost_since: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
    /// Exists, but was never proved ready. Only ever deleted, never resumed.
    Unfinished {
        udid: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
    /// Slim, detached from the golden, named after the pool, booted once.
    Ready {
        udid: String,
        /// The member that `reset` deletes once this one is ready. Set until then,
        /// so that a crash in between doesn't leave it open which one is old.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
}

const LABEL: &str = "leansim clone ";

/// Only a name that leansim itself made up proves that a simulator is a clone.
fn is_label(label: &str) -> bool {
    label.strip_prefix(LABEL).is_some_and(|id| {
        id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

impl Member {
    pub(super) fn cloning(replaces: Option<String>) -> (String, Self) {
        use std::hash::{BuildHasher, Hasher};
        let id = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let label = format!("{LABEL}{id:016x}");
        let intent = Self::Cloning {
            label: label.clone(),
            lost_since: None,
            replaces,
        };
        (label, intent)
    }
    pub(super) fn udid(&self) -> Option<&str> {
        match self {
            Self::Cloning { .. } => None,
            Self::Unfinished { udid, .. } | Self::Ready { udid, .. } => Some(udid),
        }
    }
    pub(super) fn replaces(&self) -> &Option<String> {
        match self {
            Self::Cloning { replaces, .. }
            | Self::Unfinished { replaces, .. }
            | Self::Ready { replaces, .. } => replaces,
        }
    }
    fn replaces_mut(&mut self) -> &mut Option<String> {
        match self {
            Self::Cloning { replaces, .. }
            | Self::Unfinished { replaces, .. }
            | Self::Ready { replaces, .. } => replaces,
        }
    }
    pub(super) fn has_label(&self, wanted: &str) -> bool {
        matches!(self, Self::Cloning { label, .. } | Self::Unfinished { label, .. } if label == wanted)
    }
    pub(super) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
    fn recover(&mut self, list: &Listing, known: &BTreeSet<String>) -> bool {
        let Self::Cloning {
            label,
            lost_since,
            replaces,
        } = self
        else {
            return true;
        };
        let new = |d: &&ListedDevice| !known.contains(&d.udid.to_ascii_uppercase());
        match named(list, label).filter(new).collect::<Vec<_>>()[..] {
            [] => now().saturating_sub(*lost_since.get_or_insert_with(now)) < LATE_CLONE,
            [d] => {
                *self = Self::Unfinished {
                    udid: d.udid.clone(),
                    label: std::mem::take(label),
                    replaces: replaces.take(),
                };
                true
            }
            // No telling which one is the clone.
            _ => true,
        }
    }
}

fn named<'a>(list: &'a Listing, name: &'a str) -> impl Iterator<Item = &'a ListedDevice> {
    list.devices
        .values()
        .flatten()
        .filter(move |d| d.name == name)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Pool {
    version: u32,
    pub name: String,
    pub golden: String,
    pub runtime: String,
    pub set: String,
    /// The set's real folder. The set can be a symlink that later points elsewhere.
    pub folder: PathBuf,
    pub except: BTreeSet<String>,
    pub keep: BTreeSet<String>,
    pub count: usize,
    pub members: Vec<Member>,
}

/// What the device set says about a recorded member.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Found {
    Gone,
    Ours,
    /// No longer provably this pool's. Never changed or deleted.
    Changed(String),
}

impl Pool {
    pub(super) fn new(name: &PoolName, golden: &Device, profile: &Profile) -> Result<Self> {
        Ok(Self {
            version: 1,
            name: name.0.clone(),
            golden: golden.udid.clone(),
            runtime: golden.runtime_id.clone(),
            set: golden.set.clone(),
            folder: set_path(golden.set_token())?.canonicalize()?,
            except: profile.except_categories.clone(),
            keep: profile.keep.clone(),
            count: 0,
            members: vec![],
        })
    }

    pub(super) fn load(root: &Path, name: &PoolName) -> Result<Option<Self>> {
        let bad = |e: String| {
            Error::Other(format!(
                "cannot use the record of pool {} in {}: {e}",
                super::super::quote(&name.0),
                root.display()
            ))
        };
        let Some(bytes) = PoolDir::read(root, &name.0).map_err(|e| bad(e.to_string()))? else {
            return Ok(None);
        };
        let pool: Self = serde_json::from_slice(&bytes).map_err(|e| bad(e.to_string()))?;
        pool.check(name).map_err(|e| bad(e.into()))?;
        Ok(Some(pool))
    }

    fn check(&self, name: &PoolName) -> std::result::Result<(), &'static str> {
        if self.version != 1 {
            return Err("it was written by another leansim version");
        }
        if self.name != name.0 {
            return Err("it belongs to a pool whose name differs only in case");
        }
        let mut seen = BTreeSet::from([self.golden.to_ascii_uppercase()]);
        if !valid_udid(&self.golden)
            || parse_runtime(&self.runtime).is_none()
            || self.set.is_empty()
            || self
                .members
                .iter()
                .filter_map(Member::udid)
                .any(|id| !valid_udid(id) || !seen.insert(id.to_ascii_uppercase()))
            || self.members.iter().any(|m| match m {
                Member::Cloning { label, .. } | Member::Unfinished { label, .. } => {
                    !is_label(label)
                }
                Member::Ready { .. } => false,
            })
            || self.members.iter().enumerate().any(|(i, m)| {
                // The old member can be gone already. If not, it is ready and came first.
                let old = |o: &Member| o.udid().is_some() && o.udid() == m.replaces().as_deref();
                let at = self.members.iter().position(old);
                at.is_some_and(|at| at >= i || !self.members[at].is_ready())
            })
        {
            return Err("it is damaged");
        }
        Ok(())
    }

    /// Whether the device set is still the folder that has the members.
    pub(super) fn in_place(&self) -> bool {
        set_path(self.anchor().set_token())
            .is_ok_and(|p| p.canonicalize().is_ok_and(|p| p == self.folder))
    }

    /// Looks for the simulators of clones that never reported a UDID, and drops
    /// the entries whose simulator can no longer appear. `over`: false for a
    /// clone that may still be running.
    pub(super) fn recover(&mut self, list: &Listing, over: impl Fn(&Member) -> bool) {
        let ids = self.members.iter().filter_map(Member::udid);
        let known = ids
            .chain([&*self.golden])
            .map(str::to_ascii_uppercase)
            .collect();
        self.members
            .retain_mut(|m| !over(m) || m.recover(list, &known));
    }

    pub(super) fn profile(&self) -> Profile {
        Profile {
            except_categories: self.except.clone(),
            keep: self.keep.clone(),
        }
    }

    /// Stands in for the golden simulator where only its set and runtime matter,
    /// so a pool can still be taken down after the golden is gone.
    pub(super) fn anchor(&self) -> Device {
        let (platform, os_version) = parse_runtime(&self.runtime).expect("checked on load");
        Device {
            udid: self.golden.clone(),
            name: String::new(),
            state: String::new(),
            platform,
            os_version,
            set: self.set.clone(),
            data_path: Default::default(),
            runtime_id: self.runtime.clone(),
        }
    }

    pub(super) fn identify(&self, member: &Member, list: &Listing) -> Found {
        let id = match member {
            Member::Unfinished { udid, .. } | Member::Ready { udid, .. } => udid,
            Member::Cloning { label, .. } => {
                return Found::Changed(if named(list, label).nth(1).is_some() {
                    format!(
                        "several simulators are named {label:?}, and only one is the pool's interrupted clone; delete or rename the others"
                    )
                } else {
                    format!(
                        "the interrupted clone {label:?} may still appear; run a pool command again in a minute"
                    )
                });
            }
        };
        if !list.contains(id) {
            // An empty listing is not proof while the simulator is still on disk.
            return match self.folder.join(id).symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Gone,
                _ => Found::Changed("simctl does not list it, but its folder is on disk".into()),
            };
        }
        let (runtime, d) = match list.raw(id) {
            Ok(found) => found,
            Err(e) => return Found::Changed(e.to_string()),
        };
        if d.udid != *id || runtime != self.runtime {
            return Found::Changed(format!("its runtime is now {runtime}"));
        }
        if d.name != self.name && !member.has_label(&d.name) {
            return Found::Changed(format!("its name is now {}", super::super::quote(&d.name)));
        }
        Found::Ours
    }
}

/// A locked record. Every change is on disk before `update` returns.
pub(super) struct Store {
    dir: PoolDir,
    pool: Mutex<Pool>,
}

impl Store {
    pub(super) fn lock(root: &Path, name: &PoolName) -> Result<PoolDir> {
        PoolDir::lock(root, &name.0).map_err(|e| {
            Error::Other(match e.kind() {
                std::io::ErrorKind::WouldBlock => format!(
                    "another leansim command is changing pool {}; wait for it to finish",
                    super::super::quote(&name.0)
                ),
                _ => format!("open pool record in {}: {e}", root.display()),
            })
        })
    }
    pub(super) fn new(dir: PoolDir, pool: Pool) -> Self {
        Self {
            dir,
            pool: Mutex::new(pool),
        }
    }
    pub(super) fn get(&self) -> Pool {
        self.pool.lock().unwrap().clone()
    }
    /// Also saves after Ctrl-C: what just happened must be on record.
    pub(super) fn update<T>(&self, change: impl FnOnce(&mut Pool) -> T) -> Result<T> {
        let mut pool = self.pool.lock().unwrap();
        let mut next = pool.clone();
        let value = change(&mut next);
        if *pool != next {
            let bytes = serde_json::to_vec_pretty(&next).map_err(std::io::Error::other)?;
            crate::simctl::cleanup(|| self.dir.write(&bytes))
                .map_err(|e| Error::Other(format!("save the pool record: {e}")))?;
            *pool = next;
        }
        Ok(value)
    }
    /// Moves the member with this label to its next stage. What it replaces stays.
    pub(super) fn advance(&self, label: &str, udid: &str, mut next: Member) -> Result<()> {
        let found = self.update(|p| {
            let member = p.members.iter_mut().find(|m| m.has_label(label));
            member
                .map(|m| {
                    *next.replaces_mut() = m.replaces_mut().take();
                    *m = next;
                })
                .is_some()
        })?;
        if !found {
            return Err(Error::Other(format!(
                "simulator {udid} is no longer in the pool record, so leansim left it alone; if it is not in use, run `leansim delete {udid}`"
            )));
        }
        Ok(())
    }
    pub(super) fn forget(&self, udid: &str) -> Result<()> {
        self.update(|p| {
            p.members.retain(|m| m.udid() != Some(udid));
            for m in &mut p.members {
                m.replaces_mut().take_if(|old| old == udid);
            }
        })
    }
    pub(super) fn remove(self) -> Result<()> {
        crate::simctl::cleanup(|| self.dir.remove())
            .map_err(|e| Error::Other(format!("remove the pool record: {e}")))
    }
}
