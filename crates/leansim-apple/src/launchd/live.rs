use super::{Labels, Report, Session, managed};
use crate::{Error, Result, fs_writes};
use leansim_core::{Profile, ProfileError, SlimProfile, catalog};
use serde::Serialize;
use std::{fs, path::Path};

/// Match the common os.ReadFile and json.Decoder diagnostics for both profile flags.
pub fn profile_error(error: ProfileError) -> Error {
    let msg = match &error {
        ProfileError::Read { path, reason } => {
            let reason = reason
                .split(" (os error ")
                .next()
                .unwrap_or(reason)
                .to_lowercase();
            let op = if reason == "is a directory" {
                "read"
            } else {
                "open"
            };
            format!("read profile {path}: {op} {path}: {reason}")
        }
        ProfileError::Parse { path, reason } if reason.starts_with("EOF ") => {
            format!("parse profile {path}: unexpected EOF")
        }
        _ => error.to_string(),
    };
    Error::Other(msg)
}

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServicesOutput {
    pub action: &'static str,
    pub udid: String,
    pub live: bool,
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_started: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub still_enabled: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub saved: String,
}

#[derive(Debug)]
pub struct Services {
    categories: Labels,
    labels: Labels,
    enable: bool,
    save: String,
}
fn covered(id: &str, label: &str) -> bool {
    catalog()
        .category(id)
        .is_some_and(|c| c.labels.iter().any(|l| l == label))
}
impl Services {
    pub fn new(ids: Vec<String>, enable: bool, save: String) -> Result<Self> {
        let mut s = Self {
            categories: Labels::new(),
            labels: Labels::new(),
            enable,
            save,
        };
        if ids.is_empty() {
            return Err(Error::Other(format!(
                "name at least one category ID or managed daemon to {} (see `leansim profiles`)",
                s.action()
            )));
        }
        for id in ids {
            if catalog().category(&id).is_some() {
                s.categories.insert(id);
            } else if catalog().managed().contains(&id) {
                s.labels.insert(id);
            } else {
                return Err(Error::Other(format!(
                    "unknown category or managed daemon {id:?} (see `leansim profiles`)"
                )));
            }
        }
        if !enable && let Some(l) = s.labels.difference(catalog().slimmable()).next() {
            return Err(Error::Other(format!(
                "{l} is never disabled: leansim keeps it running for compatibility (see `leansim profiles`)"
            )));
        }
        if !s.save.is_empty() {
            s.update()?;
        }
        Ok(s)
    }
    fn action(&self) -> &'static str {
        if self.enable { "enable" } else { "disable" }
    }
    fn update(&self) -> Result<Option<SlimProfile>> {
        let path = &self.save;
        let original = match fs::read(path) {
            Ok(data) => {
                let p = SlimProfile::parse(path, &String::from_utf8_lossy(&data))
                    .map_err(profile_error)?;
                p.resolve(path).map_err(profile_error)?;
                Some(p)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(profile_error(ProfileError::Read {
                    path: path.clone(),
                    reason: e.to_string(),
                }));
            }
        };
        let mut p = original.clone().unwrap_or_default();
        if self.enable {
            for id in &self.categories {
                if !p.except.contains(id) {
                    p.except.push(id.clone());
                }
            }
            for label in &self.labels {
                if !p.keep.contains(label) && !p.except.iter().any(|id| covered(id, label)) {
                    p.keep.push(label.clone());
                }
            }
        } else {
            p.except.retain(|id| !self.categories.contains(id));
            p.keep.retain(|l| !self.labels.contains(l));
            for l in &self.labels {
                if let Some(id) = p.except.iter().find(|id| covered(id, l)) {
                    return Err(Error::Other(format!(
                        "profile {path} keeps {l} enabled through category {id:?}; disable that category instead, or edit the file"
                    )));
                }
            }
        }
        Ok((original.as_ref() != Some(&p)).then_some(p))
    }
    fn save(&self) -> Result<()> {
        if let Some(p) = self.update()? {
            fs_writes::save_profile(Path::new(&self.save), p.to_json().as_bytes())
                .map_err(|e| Error::Other(format!("write profile {}: {e}", self.save)))?;
        }
        Ok(())
    }
    fn apply(&self, session: &Session, out: &mut ServicesOutput, report: Report) -> Result<()> {
        let mut covered = self.labels.clone();
        for c in &catalog().categories {
            if self.categories.contains(&c.id) {
                covered.extend(c.labels.iter().cloned())
            }
        }
        if self.enable {
            out.labels = covered.into_iter().collect();
            report(&format!(
                "Starting {} background services without a reboot...",
                out.labels.len()
            ));
            out.not_started = session.start_services(&managed(&out.labels)?, report)?;
        } else {
            let disabled = session.disabled()?;
            let allowed = Profile::default().desired_for(session.device.platform);
            let neighbours: Labels = catalog()
                .categories
                .iter()
                .filter(|c| {
                    !self.categories.contains(&c.id)
                        && c.labels.iter().all(|l| !disabled.contains(l))
                })
                .flat_map(|c| c.labels.iter().cloned())
                .collect();
            (out.labels, out.still_enabled) = covered.into_iter().partition(|l| {
                allowed.contains(l) && (self.labels.contains(l) || !neighbours.contains(l))
            });
            if !out.labels.is_empty() {
                report(&format!(
                    "Stopping {} background services without a reboot...",
                    out.labels.len()
                ));
                session.stop_services(&managed(&out.labels)?, &disabled, report)?;
            }
        }
        Ok(())
    }
}

impl Session<'_> {
    fn off_after(&self, enable: bool, changed: &[String], done: bool) -> Result<Labels> {
        // Without a record, an older leansim may have slimmed it.
        let recorded = self.recorded().unwrap_or_default();
        let (true, Some(mut off)) = (done, recorded) else {
            let mut off = self.slimmable_only(self.disabled()?);
            off.extend(self.lost().unwrap_or_default());
            return Ok(off);
        };
        for l in &self.stored_enabled().unwrap_or_default() {
            off.remove(l);
        }
        for l in changed {
            if enable {
                off.remove(l);
            } else {
                off.insert(l.clone());
            }
        }
        Ok(off)
    }

    pub fn services(&mut self, s: &Services, report: Report) -> Result<ServicesOutput> {
        self.begin(self.timeouts.boot);
        self.require_plain()?;
        let d = &self.device;
        let mut out = ServicesOutput {
            action: s.action(),
            udid: d.udid.clone(),
            live: d.is_booted(),
            ..Default::default()
        };
        if !out.live && s.save.is_empty() {
            return Err(Error::Other(format!(
                "simulator {} is not booted (it is {}): enable and disable change a running simulator only; pass --save <profile.json> to record the change, then apply it with `leansim on {} --profile <profile.json>`",
                d.udid, d.state, d.udid
            )));
        }
        let applied = if out.live {
            s.apply(self, &mut out, report)
        } else {
            Ok(())
        };
        if out.live && !out.labels.is_empty() {
            match self.off_after(s.enable, &out.labels, applied.is_ok()) {
                Ok(off) => self.remember(&off, report),
                Err(e) => report(&format!("Could not note which services are off now: {e}")),
            }
        }
        if let Err(e) = applied {
            if s.save.is_empty() {
                return Err(e);
            }
            return Err(Error::Other(format!(
                "{e} (profile {} not changed)",
                s.save
            )));
        }
        if !s.save.is_empty() {
            self.confirm()?;
            if let Err(e) = s.save() {
                if !out.live {
                    return Err(e);
                }
                return Err(Error::Other(format!(
                    "the simulator was changed, but profile {} was not: {e}",
                    s.save
                )));
            }
            out.saved = s.save.clone();
        }
        Ok(out)
    }
}
