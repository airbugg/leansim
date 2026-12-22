//! Device sets and the simulators in them.

mod files;
mod scope;
pub use files::state_probe;
pub(crate) use files::{WatchHint, account_home, raw_state, set_path, watch_device};

use crate::{Error, Result, Simctl};
use leansim_core::Platform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A simulator. Serialises exactly like simslim's `Device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub udid: String,
    pub name: String,
    /// "Booted", "Shutdown", "Booting", "Shutting Down", ... as simctl spells it.
    pub state: String,
    pub platform: Platform,
    #[serde(rename = "osVersion")]
    pub os_version: String,
    /// The set's name: "default", "testing", or the path given with `--set`.
    pub set: String,
    #[serde(skip)]
    pub data_path: PathBuf,
    /// For example `com.apple.CoreSimulator.SimRuntime.iOS-26-5`.
    #[serde(skip)]
    pub runtime_id: String,
}

impl Device {
    pub fn is_booted(&self) -> bool {
        self.state == "Booted"
    }

    /// The `simctl --set` token for this device's set; "" is the default set.
    pub fn set_token(&self) -> &str {
        if self.set == "default" { "" } else { &self.set }
    }
}

/// Splits a runtime identifier into platform and dotted version; `None` for platforms we do not slim.
pub fn parse_runtime(runtime: &str) -> Option<(Platform, String)> {
    let (platform, version) = runtime
        .strip_prefix("com.apple.CoreSimulator.SimRuntime.")?
        .split_once('-')?;
    let platform = match platform {
        "iOS" => Platform::Ios,
        "tvOS" => Platform::TvOs,
        "watchOS" => Platform::WatchOs,
        // CoreSimulator still names the visionOS runtime xrOS.
        "xrOS" => Platform::VisionOs,
        _ => return None,
    };
    (!version.is_empty()).then(|| (platform, version.replace('-', ".")))
}

/// The selected sets, in discovery order.
#[derive(Debug, Clone)]
pub struct DeviceSets {
    pub(crate) tokens: Vec<String>,
    only: Option<std::sync::Arc<scope::Scope>>,
}

impl Default for DeviceSets {
    fn default() -> Self {
        Self {
            tokens: vec![String::new(), "testing".into()],
            only: None,
        }
    }
}

impl DeviceSets {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tokens.iter().map(|token| set_name(token))
    }
    pub(crate) fn distinct_tokens(&self) -> impl Iterator<Item = &str> {
        let mut seen = std::collections::HashSet::new();
        self.tokens
            .iter()
            .map(String::as_str)
            .filter(move |token| root_identity(token).is_none_or(|i| seen.insert(i)))
    }

    pub fn register(&mut self, token: &str) {
        if self.only.is_none() && !self.tokens.iter().any(|t| t == token) {
            self.tokens.push(token.into());
        }
    }

    pub fn list(&self, simctl: &Simctl) -> Result<Vec<Device>> {
        self.scan(None, |token, id| discover(self, simctl, token, id))
    }

    /// Fast, read-only lookup by exact UDID. File state can be stale. Before
    /// mutating a device, confirm it with [Self::find_for_mutation].
    pub fn find(&self, simctl: &Simctl, udid: &str) -> Result<Device> {
        if valid_udid(udid) {
            let found = self.scan(Some(udid), |token, id| discover(self, simctl, token, id))?;
            if let Some(device) = found.into_iter().next() {
                return Ok(device);
            }
        }
        Err(Error::NoSuchDevice(udid.into()))
    }

    /// Immediately before a mutation, ask simctl for the exact UDID in the
    /// previously selected set. Pass the candidate's `set` or `set_token()`
    /// (both "default" and "" pin the default set). Use the returned device's
    /// state, UDID and set token for the operation. Never retry in another set.
    pub fn find_for_mutation(&self, simctl: &Simctl, udid: &str, set: &str) -> Result<Device> {
        self.find_unique(udid, set, |token| simctl.list_devices(token))
    }

    // The override store is keyed only by UDID. Check other sets first and
    // leave the pinned set's state read until immediately before the action.
    pub(crate) fn find_unique(
        &self,
        udid: &str,
        set: &str,
        list: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Device> {
        self.mutation_listing(udid, set, list)?
            .find(set_name(set), udid)
    }

    pub(crate) fn mutation_listing(
        &self,
        udid: &str,
        set: &str,
        mut list: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Listing> {
        let pinned = self.registered(udid, set)?;
        self.check_outside(udid)?;
        for token in self.other_sets(pinned, udid) {
            let other = listing(&list(token)?)?;
            if other.contains(udid) {
                return Err(Error::Other(format!("ambiguous simulator {udid}")));
            }
        }
        let result = self.pinned_listing(pinned, udid, list)?;
        self.validate()?;
        self.check_outside(udid)?;
        Ok(result)
    }

    // A log descriptor supplies no set. Only skip a listing for a proven
    // alias or an unambiguous absence in a standard device set.
    fn other_sets<'a>(&'a self, pinned: &str, id: &str) -> Vec<&'a str> {
        let mut seen = std::collections::HashSet::new();
        if let Some(identity) = root_identity(pinned) {
            seen.insert(identity);
        }
        let present = files::set_root(pinned)
            .and_then(|p| p.join(id).symlink_metadata().ok())
            .is_some_and(|m| m.is_dir());
        self.tokens
            .iter()
            .map(String::as_str)
            .filter(|&token| {
                token != pinned
                    && !root_identity(token).is_some_and(|i| !seen.insert(i))
                    && !(present && files::absent(token, id) == Some(true))
            })
            .collect()
    }

    pub(crate) fn unique_on_disk(&self, set: &str, id: &str) -> bool {
        self.other_sets(set, id).is_empty()
    }

    /// `roots` is the snapshot being measured. It only proves the boot for a
    /// read-only measurement and must never authorize a mutation.
    pub(crate) fn check_measurement(
        &self,
        id: &str,
        unknown: bool,
        roots: Option<&crate::measure::Roots>,
        mut list: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<()> {
        self.validate()?;
        if !valid_udid(id) {
            return Err(Error::NoSuchDevice(id.into()));
        }
        if !unknown
            && self.tokens.iter().any(|token| {
                // A log identifies a UDID, not a set. A scoped measurement
                // also needs a verified boot in one of the selected roots.
                if self.only.is_some() {
                    return self
                        .read_set(token, Some(id), roots)
                        .is_some_and(|rows| matches!(rows.as_slice(), [d] if d.is_booted()));
                }
                files::set_root(token)
                    .is_some_and(|root| root.join(id).symlink_metadata().is_ok_and(|m| m.is_dir()))
                    && self.unique_on_disk(token, id)
            })
        {
            return Ok(());
        }
        let mut found = None;
        for token in self.distinct_tokens() {
            let list = listing(&list(token)?)?;
            if list.contains(id) {
                if found.is_some() {
                    return Err(Error::Other(format!("ambiguous simulator {id}")));
                }
                let device = list.find(set_name(token), id)?;
                self.check_path(&device)?;
                found = Some(device);
            }
        }
        if found.is_some_and(|d| d.is_booted()) {
            Ok(())
        } else {
            Err(crate::measure::not_booted(id))
        }
    }

    fn read_set(
        &self,
        token: &str,
        id: Option<&str>,
        roots: Option<&crate::measure::Roots>,
    ) -> Option<Vec<Device>> {
        if std::env::var_os("DEVELOPER_DIR").is_some_and(|v| !v.is_empty()) {
            return None;
        }
        let devices = files::read(token, id, roots)?;
        for d in &devices {
            self.check_path(d).ok()?;
            if !self.unique_on_disk(token, &d.udid) {
                return None;
            }
        }
        (!has_tied_rows(&devices)).then_some(devices)
    }

    fn registered<'a>(&self, udid: &str, set: &'a str) -> Result<&'a str> {
        self.validate()?;
        let token = if set == "default" { "" } else { set };
        if !valid_udid(udid) || !self.tokens.iter().any(|t| t == token) {
            return Err(Error::NoSuchDevice(udid.into()));
        }
        Ok(token)
    }
    fn optional_set_missing(&self, token: &str) -> bool {
        self.only.is_none()
            && !token.is_empty()
            && files::set_root(token).is_some_and(|root| matches!(root.try_exists(), Ok(false)))
    }

    fn pinned_listing(
        &self,
        token: &str,
        udid: &str,
        list: impl FnOnce(&str) -> Result<Vec<u8>>,
    ) -> Result<Listing> {
        let result = list(token).and_then(|out| listing(&out));
        crate::simctl::check_cancelled()?;
        match result {
            Err(_) if self.optional_set_missing(token) => Err(Error::NoSuchDevice(udid.into())),
            result => result,
        }
    }
    pub(crate) fn find_pinned(
        &self,
        udid: &str,
        set: &str,
        list: impl FnOnce(&str) -> Result<Vec<u8>>,
    ) -> Result<Device> {
        let token = self.registered(udid, set)?;
        self.pinned_listing(token, udid, list)?
            .find(set_name(token), udid)
    }

    fn scan(
        &self,
        id: Option<&str>,
        mut read: impl FnMut(&str, Option<&str>) -> Result<Vec<Device>>,
    ) -> Result<Vec<Device>> {
        self.validate()?;
        let mut devices = Vec::new();
        let mut lookup_error = None;
        for token in self.distinct_tokens() {
            crate::simctl::check_cancelled()?;
            match read(token, id) {
                Ok(found) => {
                    if let Some(id) = id {
                        if let Some(device) = found.into_iter().find(|d| d.udid == id) {
                            return Ok(vec![device]);
                        }
                    } else {
                        devices.extend(found);
                    }
                }
                Err(e) if token.is_empty() || self.only.is_some() => return Err(e),
                Err(_) if self.optional_set_missing(token) => {}
                Err(e) if id.is_some() => {
                    lookup_error.get_or_insert(e);
                }
                // A partial scan would tell watch that a whole set disappeared.
                Err(e) => return Err(e),
            }
        }
        crate::simctl::check_cancelled()?;
        lookup_error.map_or(Ok(devices), Err)
    }
}

pub fn valid_udid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn root_identity(token: &str) -> Option<(u64, u64)> {
    scope::identity(&files::set_root(token)?).ok()
}

fn discover(
    sets: &DeviceSets,
    simctl: &Simctl,
    token: &str,
    id: Option<&str>,
) -> Result<Vec<Device>> {
    simctl.ensure_available()?;
    if let Some(devices) = sets.read_set(token, id, None) {
        return Ok(devices);
    }
    let out = simctl.list_devices(token)?;
    let devices = if let Some(id) = id {
        match listing(&out)?.find(set_name(token), id) {
            Ok(d) => vec![d],
            Err(Error::NoSuchDevice(_)) => vec![],
            Err(e) => return Err(e),
        }
    } else {
        parse_listing(token, &out)?
    };
    for device in &devices {
        sets.check_path(device)?;
    }
    Ok(devices)
}

// Let simctl supply the original row order for equal list sort keys.
fn has_tied_rows(devices: &[Device]) -> bool {
    let mut seen = std::collections::HashSet::new();
    devices
        .iter()
        .any(|d| !seen.insert((d.platform.as_str(), &d.os_version, &d.name)))
}

fn set_name(token: &str) -> &str {
    if token.is_empty() { "default" } else { token }
}

#[derive(Deserialize)]
pub(crate) struct Listing {
    pub(crate) devices: BTreeMap<String, Vec<ListedDevice>>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedDevice {
    pub(crate) udid: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    pub(crate) data_path: PathBuf,
}

impl Listing {
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.devices
            .values()
            .flatten()
            .any(|d| d.udid.eq_ignore_ascii_case(id))
    }
    pub(crate) fn raw(&self, id: &str) -> Result<(&str, &ListedDevice)> {
        if !valid_udid(id) {
            return Err(Error::NoSuchDevice(id.into()));
        }
        let missing = || Error::NoSuchDevice(id.into());
        let mut found = self
            .devices
            .iter()
            .flat_map(|(runtime, ds)| ds.iter().map(move |d| (runtime, d)))
            .filter(|(_, d)| d.udid.eq_ignore_ascii_case(id));
        let (runtime, d) = found.next().ok_or_else(missing)?;
        if found.next().is_some() {
            return Err(Error::Other(format!("ambiguous simulator {id}")));
        }
        if !valid_udid(&d.udid) {
            return Err(missing());
        }
        Ok((runtime, d))
    }
    pub(crate) fn find(&self, set: &str, id: &str) -> Result<Device> {
        let (runtime, d) = self.raw(id)?;
        if d.udid != id {
            return Err(Error::NoSuchDevice(id.into()));
        }
        if d.state.is_empty() {
            return Err(Error::Other(format!(
                "simctl list: missing state for simulator {id}"
            )));
        }
        let (platform, version) = parse_runtime(runtime).ok_or_else(|| {
            Error::Other(format!("unsupported runtime {runtime} for simulator {id}"))
        })?;
        d.clone()
            .into_device(set, runtime, platform, &version)
            .ok_or_else(|| Error::Other(format!("simulator {id} is unavailable")))
    }
}

impl ListedDevice {
    fn into_device(
        self,
        set: &str,
        runtime: &str,
        platform: Platform,
        version: &str,
    ) -> Option<Device> {
        if !self.is_available {
            return None;
        }
        Some(Device {
            udid: self.udid,
            name: self.name,
            state: self.state,
            data_path: self.data_path,
            set: set.into(),
            platform,
            os_version: version.into(),
            runtime_id: runtime.into(),
        })
    }
}

pub(crate) fn listing(out: &[u8]) -> Result<Listing> {
    serde_json::from_slice(out).map_err(|e| Error::Other(format!("parse simctl list: {e}")))
}

fn parse_listing(token: &str, out: &[u8]) -> Result<Vec<Device>> {
    let listing = listing(out)?;
    let set = set_name(token);
    let mut devices = Vec::new();
    for (runtime_id, listed) in listing.devices {
        let Some((platform, version)) = parse_runtime(&runtime_id) else {
            continue;
        };
        devices.extend(
            listed
                .into_iter()
                .filter_map(|d| d.into_device(set, &runtime_id, platform, &version)),
        );
    }
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires stable host device sets, mounted runtimes and visible launchd_sim descriptors"]
    fn host_discovery_without_simctl() {
        let tool = Simctl::fake(std::path::Path::new("/private/var/tmp"), |token, args| {
            panic!("unexpected simctl call for {}: {args:?}", set_name(token))
        });
        for sets in [
            DeviceSets::default(),
            DeviceSets::only(vec!["default".into()]).unwrap(),
        ] {
            let devices = sets.list(&tool).unwrap();
            assert!(!devices.is_empty());
            let mut ids = Vec::new();
            for d in &devices {
                assert_eq!(&sets.find(&tool, &d.udid).unwrap(), d);
                if d.is_booted() {
                    ids.push(d.udid.as_str());
                }
            }
            eprintln!("{} devices, {} booted", devices.len(), ids.len());
            let memory = crate::measure::measure_many(&sets, &tool, &ids);
            for id in ids {
                eprintln!("{id}: {:?}", memory[id].as_ref().unwrap());
            }
        }
    }

    #[test]
    fn runtimes() {
        for (suffix, platform, version) in [
            ("iOS-26-5", "iOS", "26.5"),
            ("tvOS-18-5", "tvOS", "18.5"),
            ("watchOS-11-5-1", "watchOS", "11.5.1"),
            ("watchOS-26-0", "watchOS", "26.0"),
            ("xrOS-26-0", "visionOS", "26.0"),
            ("xrOS-2-5", "visionOS", "2.5"),
        ] {
            let (p, v) =
                parse_runtime(&format!("com.apple.CoreSimulator.SimRuntime.{suffix}")).unwrap();
            assert_eq!((p.as_str(), v.as_str()), (platform, version));
        }
        for id in [
            "com.apple.CoreSimulator.SimRuntime.visionOS-26-0",
            "com.apple.CoreSimulator.SimRuntime.not-iOS-26-0",
            "com.apple.CoreSimulator.SimRuntime.iOS-",
            "iOS-26-5",
            "",
        ] {
            assert!(parse_runtime(id).is_none());
        }
    }

    #[test]
    fn aliases_and_paths_are_never_devices() {
        let sets = DeviceSets::default();
        let tool = Simctl::default();
        for bad in [
            "",
            "all",
            "booted",
            "../",
            "not-a-udid",
            "00000000-0000-0000-0000-00000000000Z",
            "00000000/0000-0000-0000-000000000000",
            "00000000-0000-0000-0000-000000000000\n",
        ] {
            for result in [
                sets.find(&tool, bad),
                sets.find_for_mutation(&tool, bad, "default"),
                sets.find_pinned(bad, "testing", |_| panic!("invalid ID reached simctl")),
            ] {
                let err = result.unwrap_err();
                assert!(matches!(err, Error::NoSuchDevice(_)));
                assert_eq!(err.to_string(), format!("no simulator with udid {bad}"));
            }
        }
        assert!(valid_udid("00000000-0000-0000-0000-0000000000aB"));
    }

    const ID: &str = "00000000-0000-0000-0000-0000000000AB";

    fn simctl_response(id: &str, state: &str, available: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"devices":{
            "com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{
                "udid":id, "name":"Phone", "state":state, "isAvailable":available,
                "dataPath":"/fresh/data"
            }]
        }}))
        .unwrap()
    }

    #[test]
    fn equal_list_sort_keys_need_simctl_order() {
        let mut rows = parse_listing("", &simctl_response(ID, "Booted", true)).unwrap();
        let mut other = rows[0].clone();
        other.udid = ID.replace("AB", "CD");
        other.state = "Shutdown".into();
        rows.push(other);
        assert!(has_tied_rows(&rows));
        rows[1].os_version = "27.0".into();
        assert!(!has_tied_rows(&rows));
    }

    #[test]
    fn mutation_uses_the_current_simctl_record_only_in_the_pinned_set() {
        let mut sets = DeviceSets::default();
        sets.register("/custom/devices");
        for (set, token) in [
            ("default", ""),
            ("", ""),
            ("testing", "testing"),
            ("/custom/devices", "/custom/devices"),
        ] {
            for state in ["Shutdown", "Creating", "Booting", "Booted", "Shutting Down"] {
                let device = sets
                    .find_pinned(ID, set, |requested| {
                        assert_eq!(requested, token);
                        Ok(simctl_response(ID, state, true))
                    })
                    .unwrap();
                assert_eq!(device.udid, ID);
                assert_eq!(device.state, state);
                assert_eq!(device.set_token(), token);
                assert_eq!(device.data_path, PathBuf::from("/fresh/data"));
            }
        }
    }

    #[test]
    fn mutation_requires_an_exact_available_match_and_never_switches_sets() {
        let sets = DeviceSets::default();
        for reply in [
            simctl_response(&ID.to_lowercase(), "Booted", true),
            br#"{"devices":{}}"#.to_vec(),
        ] {
            let error = sets
                .find_pinned(ID, "testing", |token| {
                    assert_eq!(token, "testing");
                    Ok(reply)
                })
                .unwrap_err();
            assert_eq!(error.to_string(), format!("no simulator with udid {ID}"));
        }
        assert!(matches!(
            sets.find_pinned(ID, "/unregistered", |_| panic!(
                "unknown set reached simctl"
            )),
            Err(Error::NoSuchDevice(_))
        ));
        for (reply, reason) in [
            (simctl_response(ID, "Shutdown", false), "unavailable"),
            (simctl_response(ID, "", true), "missing state"),
        ] {
            let err = sets.find_pinned(ID, "testing", |_| Ok(reply)).unwrap_err();
            assert!(err.to_string().contains(reason));
        }
        assert_eq!(
            sets.find_pinned(ID, "default", |_| Err(Error::Other("list failed".into())))
                .unwrap_err()
                .to_string(),
            "list failed"
        );
    }

    #[test]
    fn mutation_does_not_treat_lookup_errors_as_absence() {
        let t = crate::fs_writes::fixtures::Temp::new();
        let selected = t.0.join("selected").display().to_string();
        let other = t.0.join("other").display().to_string();
        let sets = DeviceSets {
            tokens: vec![selected.clone(), other.clone()],
            only: None,
        };
        // With neither directory present, both sets still need simctl.
        for invalid_root in [false, true] {
            if invalid_root {
                t.write(&format!("selected/{ID}/marker"), "");
                t.write("other", "not a directory");
            }
            let mut calls = Vec::new();
            sets.find_unique(ID, &selected, |token| {
                calls.push(token.to_owned());
                Ok(if token == other {
                    br#"{"devices":{}}"#.to_vec()
                } else {
                    simctl_response(ID, "Shutdown", true)
                })
            })
            .unwrap();
            assert_eq!(calls, [other.as_str(), selected.as_str()]);
        }
    }

    #[test]
    fn set_identity_case_and_uncertain_layout_control_the_shortcut() {
        let t = crate::fs_writes::fixtures::Temp::new();
        let path = |name: &str| t.0.join(name).display().to_string();
        t.write(&format!("selected/{ID}/data/a"), "");
        t.symlink("alias", &t.0.join("selected"));
        let selected = path("selected");
        let mut sets = DeviceSets {
            tokens: vec![selected.clone(), path("alias")],
            only: None,
        };
        sets.find_unique(ID, &selected, |t| {
            assert_eq!(t, selected);
            Ok(simctl_response(ID, "Booted", true))
        })
        .unwrap();
        let other = path("other");
        sets.register(&other);
        t.write("other/marker", "");
        assert!(!sets.unique_on_disk(&selected, ID));
        t.write(
            "other/device_set.plist",
            r#"<plist version="1.0"><dict><key>Version</key><integer>0</integer></dict></plist>"#,
        );
        assert!(sets.unique_on_disk(&selected, ID));
        t.write(&format!("other/{}/data/a", ID.to_ascii_lowercase()), "");
        assert!(!sets.unique_on_disk(&selected, ID));
        assert!(
            sets.find_unique(ID, &selected, |t| {
                assert_eq!(t, other);
                Ok(simctl_response(&ID.to_ascii_lowercase(), "Booted", true))
            })
            .is_err()
        );
        t.write("unusual/nested/marker", "");
        t.write(
            "unusual/device_set.plist",
            std::fs::read(t.0.join("other/device_set.plist")).unwrap(),
        );
        sets.tokens = vec![selected.clone(), path("unusual")];
        assert!(!sets.unique_on_disk(&selected, ID));
        sets.tokens = vec![selected.clone(), "relative".into()];
        assert_eq!(sets.other_sets(&selected, ID), ["relative"]);
    }

    #[test]
    fn measurement_requires_unique_ownership_and_checks_unknown_state_with_simctl() {
        let t = crate::fs_writes::fixtures::Temp::new();
        let first = t.0.join("first").display().to_string();
        let other = t.0.join("other").display().to_string();
        let sets = DeviceSets {
            tokens: vec![first.clone(), other],
            only: None,
        };
        t.write(&format!("first/{ID}/data/marker"), "");
        sets.check_measurement(ID, false, None, |_| panic!("unique"))
            .unwrap();
        let err = sets
            .check_measurement(ID, true, None, |token| {
                Ok(if token == first {
                    simctl_response(ID, "Shutdown", true)
                } else {
                    br#"{"devices":{}}"#.to_vec()
                })
            })
            .unwrap_err();
        assert!(err.to_string().contains("does not appear to be booted"));
        t.write(&format!("other/{ID}/data/marker"), "");
        let err = sets
            .check_measurement(ID, false, None, |_| Ok(simctl_response(ID, "Booted", true)))
            .unwrap_err();
        assert!(err.to_string().contains("ambiguous"));
    }

    #[test]
    fn mutation_refuses_duplicates_and_checks_pinned_set_last() {
        let mut sets = DeviceSets::default();
        sets.register("/custom");
        assert!(
            sets.find_unique(ID, "default", |token| Ok(if token.is_empty() {
                simctl_response(ID, "Shutdown", true)
            } else {
                b"{}".to_vec()
            }))
            .is_err()
        );
        for target in ["default", "testing", "/custom"] {
            assert!(
                sets.find_unique(ID, target, |_| Ok(simctl_response(ID, "Shutdown", true)))
                    .is_err()
            );
            let mut calls = vec![];
            let d = sets
                .find_unique(ID, target, |token| {
                    calls.push(token.to_string());
                    Ok(if set_name(token) == target {
                        simctl_response(ID, "Booted", true)
                    } else {
                        br#"{"devices":{}}"#.to_vec()
                    })
                })
                .unwrap();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls.last().unwrap(), d.set_token());
            assert!(d.is_booted());
        }
    }

    #[test]
    fn read_only_lookup_is_also_case_sensitive() {
        let sets = DeviceSets::default();
        let found = sets
            .scan(Some(ID), |token, _| {
                parse_listing(token, &simctl_response(&ID.to_lowercase(), "Booted", true))
            })
            .unwrap();
        assert!(found.is_empty());
    }

    fn listing(token: &str, _: Option<&str>) -> Result<Vec<Device>> {
        let s = match token {
            "" => {
                r#"{"devices":{
              "com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{"udid":"PHONE","name":"Phone","state":"Shutdown","isAvailable":true}],
              "com.apple.CoreSimulator.SimRuntime.tvOS-26-0":[{"udid":"TV","name":"Living room","state":"Booted","isAvailable":true,"dataPath":"/tmp/tv/data"},{"udid":"UNAVAILABLE","isAvailable":false}],
              "com.apple.CoreSimulator.SimRuntime.xrOS-26-0":[{"udid":"VISION","isAvailable":true}],
              "other":[{"udid":"OTHER","isAvailable":true}]}}"#
            }
            "testing" => {
                r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.watchOS-11-5":[{"udid":"WATCH","name":"Renamed device","state":"Booted","isAvailable":true,"dataPath":"/tmp/watch/data"}]}}"#
            }
            "/custom/devices" => {
                r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.tvOS-18-5":[{"udid":"CUSTOM","name":"Custom TV","state":"Shutdown","isAvailable":true}]}}"#
            }
            _ => return Err(Error::Other("missing set".into())),
        };
        parse_listing(token, s.as_bytes())
    }

    #[test]
    fn list_and_find_across_platforms_and_sets() {
        let mut sets = DeviceSets::default();
        let root = crate::fs_writes::fixtures::Temp::new();
        let missing = root.0.join("missing");
        for token in [
            "",
            "testing",
            missing.to_str().unwrap(),
            "/custom/devices",
            "/custom/devices",
        ] {
            sets.register(token);
        }
        let devices = sets.scan(None, listing).unwrap();
        assert_eq!(devices.len(), 5);
        for (id, platform, version, token, path) in [
            ("PHONE", "iOS", "26.5", "", ""),
            ("TV", "tvOS", "26.0", "", "/tmp/tv/data"),
            ("VISION", "visionOS", "26.0", "", ""),
            ("WATCH", "watchOS", "11.5", "testing", "/tmp/watch/data"),
            ("CUSTOM", "tvOS", "18.5", "/custom/devices", ""),
        ] {
            let d = devices.iter().find(|d| d.udid == id).unwrap();
            assert_eq!(
                (
                    d.platform.as_str(),
                    d.os_version.as_str(),
                    d.set_token(),
                    d.data_path.to_str().unwrap()
                ),
                (platform, version, token, path)
            );
            assert_eq!(
                sets.scan(Some(id), listing).unwrap(),
                std::slice::from_ref(d)
            );
            let encoded = serde_json::to_string(d).unwrap();
            assert!(encoded.contains(&format!(r#""platform":"{platform}""#)));
            assert!(!encoded.contains("runtime") && !encoded.contains("dataPath"));
        }
        assert!(
            sets.scan(None, |_, _| Err(Error::Other("default failed".into())))
                .is_err()
        );
    }
}
