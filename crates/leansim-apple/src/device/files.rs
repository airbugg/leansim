//! A failed proof discards the whole set. Never mix a partial file snapshot
//! with a newer simctl response or reuse state between calls.

use super::{Device, parse_runtime, set_name, valid_udid};
use crate::{Error, Result, measure::Roots};
use serde::Deserialize;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const CORE_SIMULATOR: &str = "/Library/Developer/CoreSimulator";

#[derive(Deserialize)]
struct Set {
    #[serde(rename = "Version")]
    version: u32,
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "UDID")]
    udid: String,
    name: String,
    runtime: String,
    state: u32,
    #[serde(rename = "isDeleted")]
    deleted: bool,
    #[serde(rename = "isAvailable")]
    available: Option<bool>,
    #[serde(rename = "runtimePolicy")]
    runtime_policy: String,
    #[serde(rename = "deviceType")]
    device_type: String,
}

// Use the account database instead of trusting an inherited HOME for destructive paths.
pub(crate) fn account_home() -> Result<PathBuf> {
    leansim_host::account_home()
        .ok_or_else(|| Error::Other("cannot determine simulator account home".into()))
}

pub(crate) fn set_path(set: &str) -> Result<PathBuf> {
    Ok(match set {
        "" => account_home()?.join("Library/Developer/CoreSimulator/Devices"),
        "testing" => account_home()?.join("Library/Developer/XCTestDevices"),
        path => PathBuf::from(path),
    })
}

pub(super) fn set_root(token: &str) -> Option<PathBuf> {
    // Leave relative paths and any other simctl special tokens to simctl.
    if !matches!(token, "" | "testing") && !Path::new(token).is_absolute() {
        return None;
    }
    set_path(token).ok()
}

// XCTest can leave an empty directory after removing the last device.
// A missing index never proves absence if even one entry remains.
fn indexed(root: &Path, token: &str) -> Option<bool> {
    let index = root.join("device_set.plist");
    if matches!(token, "" | "testing") && !index.try_exists().ok()? {
        return fs::read_dir(root).ok()?.next().is_none().then_some(false);
    }
    (read_plist::<Set>(&index)?.version == 0).then_some(true)
}

pub(super) fn absent(token: &str, id: &str) -> Option<bool> {
    absent_at(&set_root(token)?, token, id)
}

fn absent_at(root: &Path, token: &str, id: &str) -> Option<bool> {
    match root.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(true),
        other => other.ok()?,
    };
    if !indexed(root, token)? {
        return Some(true);
    }
    for entry in fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if name.eq_ignore_ascii_case(OsStr::new(id)) {
            return Some(false);
        }
        let kind = entry.file_type().ok()?;
        if kind.is_symlink() || (kind.is_dir() && !valid_udid(name.to_str()?)) {
            return None;
        }
    }
    Some(true)
}

/// `roots` is a process snapshot the caller already took for this same scan;
/// without one, the first device that needs process evidence takes its own.
pub(super) fn read(token: &str, id: Option<&str>, roots: Option<&Roots>) -> Option<Vec<Device>> {
    let root = set_root(token)?;
    if token == "testing" && !root.try_exists().ok()? {
        return Some(vec![]);
    }
    let own = OnceCell::new();
    read_at(
        &root,
        token,
        id,
        Path::new(CORE_SIMULATOR),
        |data| match roots {
            Some(roots) => roots.evidence(data),
            None => running(&own, data),
        },
    )
}

fn running(roots: &OnceCell<Option<Roots>>, data: &Path) -> Option<(bool, bool)> {
    roots
        .get_or_init(|| Roots::capture().ok())
        .as_ref()?
        .evidence(data)
}

fn read_plist<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    plist::from_bytes(&crate::fs_writes::read_plist_bytes(path).ok()?).ok()
}

fn plist_string(path: &Path, key: &str) -> Option<String> {
    let mut dict = read_plist::<plist::Value>(path)?.into_dictionary()?;
    dict.remove(key)?.into_string()
}

#[derive(Deserialize)]
struct State {
    #[serde(rename = "UDID")]
    udid: String,
    state: u32,
}

pub(crate) fn raw_state(path: &Path, id: &str) -> Option<u32> {
    let state: State = read_plist(path)?;
    (state.udid == id).then_some(state.state)
}

fn stamp(path: &Path) -> Option<(u64, u64, std::time::SystemTime)> {
    let meta = path.symlink_metadata().ok()?;
    meta.is_file()
        .then_some((meta.dev(), meta.ino(), meta.modified().ok()?))
}

// CoreSimulatorBridge exits before launchd_sim and state 3 clear during shutdown.
// Only read-only discovery uses this decision. Mutations always ask simctl.
fn verdict(state: u32, alive: bool, bridge: bool) -> Option<&'static str> {
    match (state, alive, bridge) {
        (1, false, false) => Some("Shutdown"),
        (3, true, true) => Some("Booted"),
        _ => None,
    }
}

pub(crate) enum WatchHint {
    Fallback,
    Ready(Device),
}

// A creation event can precede the set index. A hint still requires the same
// process proof as list and never authorizes a write without simctl.
pub(crate) fn watch_device(dir: &Path, set: &str) -> Option<WatchHint> {
    #[derive(Deserialize)]
    struct Created {
        #[serde(rename = "UDID")]
        udid: String,
        runtime: String,
        state: u32,
        #[serde(rename = "isDeleted", default)]
        deleted: bool,
    }
    let id = dir.file_name()?.to_str()?;
    if !valid_udid(id) {
        return None;
    }
    let token = if set == "default" { "" } else { set };
    let root = crate::disk::dir::Dir::set_root(&set_path(token).ok()?).ok()?;
    let child = root
        .child(id.as_ref(), &root.stat(id.as_ref(), true).ok()?)
        .ok()?;
    let path = dir.canonicalize().ok()?;
    let meta = path.metadata().ok()?;
    if (meta.dev(), meta.ino()) != child.identity {
        return None;
    }
    let file = path.join("device.plist");
    let before = stamp(&file)?;
    let file_handle = child.regular_file("device.plist").ok()?;
    let raw = crate::fs_writes::read_plist_file(file_handle).ok()?;
    let record: Created = plist::from_bytes(&raw).ok()?;
    if record.state == 0 || record.deleted || record.udid != id {
        return None;
    }
    let data_path = path.join("data");
    let evidence = running(&OnceCell::new(), &data_path);
    if stamp(&file) != Some(before) {
        return None;
    }
    let Some(state) = evidence.and_then(|(live, bridge)| verdict(record.state, live, bridge))
    else {
        return Some(WatchHint::Fallback);
    };
    let Some((platform, os_version)) = parse_runtime(&record.runtime) else {
        return Some(WatchHint::Fallback);
    };
    Some(WatchHint::Ready(Device {
        udid: record.udid,
        name: String::new(),
        state: state.into(),
        platform,
        os_version,
        set: set.into(),
        data_path,
        runtime_id: record.runtime,
    }))
}

/// Sample the same state proof as list, without ever falling back to simctl.
pub fn state_probe(
    sets: &super::DeviceSets,
    id: &str,
) -> (Option<u32>, Option<bool>, Option<bool>, &'static str) {
    let missing = (None, None, None, "Fallback");
    if !valid_udid(id) {
        return missing;
    }
    let Some((token, root)) = sets.tokens.iter().find_map(|t| {
        let root = set_root(t)?;
        root.join(id).is_dir().then_some((t, root))
    }) else {
        return missing;
    };
    if sets.validate().is_err() || !sets.unique_on_disk(token, id) {
        return missing;
    }
    let roots = OnceCell::new();
    probe_at(&root, token, id, Path::new(CORE_SIMULATOR), |path| {
        running(&roots, path)
    })
}

fn probe_at(
    root: &Path,
    token: &str,
    id: &str,
    core: &Path,
    alive: impl Fn(&Path) -> Option<(bool, bool)>,
) -> (Option<u32>, Option<bool>, Option<bool>, &'static str) {
    let data = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_owned())
        .join(id)
        .join("data");
    let file = data.with_file_name("device.plist");
    let before = stamp(&file);
    let state = raw_state(&file, id);
    let rows = read_at(root, token, Some(id), core, &alive);
    let running = alive(&data);
    let result = match rows.as_deref() {
        Some([d]) if before.is_some() && before == stamp(&file) => {
            if d.is_booted() {
                "Booted"
            } else {
                "Shutdown"
            }
        }
        _ => "Fallback",
    };
    (state, running.map(|v| v.0), running.map(|v| v.1), result)
}

fn read_at(
    root: &Path,
    token: &str,
    id: Option<&str>,
    core: &Path,
    alive: impl Fn(&Path) -> Option<(bool, bool)>,
) -> Option<Vec<Device>> {
    let root = root.canonicalize().ok()?;
    if !indexed(&root, token)? {
        return Some(vec![]);
    }
    // DefaultDevices omits clones and may still contain deleted devices.
    let mut dirs = Vec::new();
    if let Some(id) = id {
        let dir = root.join(id);
        if dir.try_exists().ok()? {
            dirs.push(dir);
        }
    } else {
        for entry in fs::read_dir(&root).ok()? {
            let entry = entry.ok()?;
            if valid_udid(entry.file_name().to_str()?) {
                dirs.push(entry.path());
            }
        }
    }

    if dirs.is_empty() {
        return Some(vec![]);
    }
    let mut types = HashMap::<String, HashSet<String>>::new();
    let mut devices = Vec::new();
    let mut records = Vec::new();
    for dir in dirs {
        crate::simctl::check_cancelled().ok()?;
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let file = dir.join("device.plist");
        let before = stamp(&file)?;
        let record: Record = read_plist(&file)?;
        if record.udid != dir.file_name()?.to_str()? {
            return None;
        }
        records.push((file, before, record));
    }
    // Take the process snapshot after all the plists have been read.
    for (file, before, record) in records {
        let data_path = file.with_file_name("data");
        let (running, bridge) = alive(&data_path)?;
        let state = verdict(record.state, running, bridge)?;
        if (record.deleted && running) || stamp(&file)? != before {
            return None;
        }
        if record.deleted {
            continue;
        }
        let (platform, os_version) = parse_runtime(&record.runtime)?;
        if !data_path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        if record.available == Some(false)
            || record.runtime_policy != "System"
            || record.device_type.is_empty()
        {
            return None;
        }
        types
            .entry(record.device_type)
            .or_default()
            .insert(record.runtime.clone());
        devices.push(Device {
            udid: record.udid,
            name: record.name,
            platform,
            os_version,
            state: state.into(),
            set: set_name(token).into(),
            data_path,
            runtime_id: record.runtime,
        });
    }
    if !devices.is_empty() {
        let ready = ready_runtimes(&core.join("Images/images.plist"))?;
        // Names on disk differ from device type identifiers. Match bundle IDs.
        for entry in fs::read_dir(core.join("Profiles/DeviceTypes")).ok()? {
            let path = entry.ok()?.path();
            if path.extension().is_none_or(|s| s != "simdevicetype") {
                continue;
            }
            let id = plist_string(&path.join("Contents/Info.plist"), "CFBundleIdentifier")?;
            if let Some(runtimes) = types.remove(&id) {
                let profile: DeviceProfile =
                    read_plist(&path.join("Contents/Resources/profile.plist"))?;
                for runtime in runtimes {
                    let (_, version) = parse_runtime(&runtime)?;
                    profile.compatible(&version, ready.get(&runtime)?)?;
                }
            }
            if types.is_empty() {
                break;
            }
        }
        if !types.is_empty() {
            return None;
        }
    }
    Some(devices)
}

#[derive(Deserialize)]
struct DeviceProfile {
    #[serde(rename = "modelIdentifier")]
    model: String,
    #[serde(rename = "minRuntimeVersion")]
    min: String,
    #[serde(rename = "maxRuntimeVersion")]
    max: Option<String>,
    #[serde(rename = "supportedProductFamilyIDs")]
    families: Vec<u32>,
}

#[derive(Deserialize)]
struct RuntimeProfile {
    #[serde(rename = "supportedProductFamilyIDs")]
    families: Vec<u32>,
    #[serde(rename = "unsupportedDeviceTypes", default)]
    excluded: Vec<String>,
}

fn version(raw: &str) -> Option<[u32; 3]> {
    let mut v = [0; 3];
    for (i, n) in raw.split('.').enumerate() {
        *v.get_mut(i)? = n.parse().ok()?;
    }
    Some(v)
}

impl DeviceProfile {
    fn compatible(&self, os: &str, runtime: &RuntimeProfile) -> Option<()> {
        let v = version(os)?;
        if let Some(max) = &self.max
            && v > version(max)?
        {
            return None;
        }
        if v < version(&self.min)?
            || runtime.excluded.contains(&self.model)
            || !self.families.iter().any(|f| runtime.families.contains(f))
        {
            return None;
        }
        Some(())
    }
}

fn ready_runtimes(path: &Path) -> Option<HashMap<String, RuntimeProfile>> {
    let index = read_plist::<plist::Value>(path)?;
    let images = index.as_dictionary()?.get("images")?.as_array()?;
    let mut seen = HashSet::new();
    let mut ready = HashMap::new();
    for image in images {
        let image = image.as_dictionary()?;
        let runtime = image.get("runtimeInfo")?.as_dictionary()?;
        let id = runtime.get("bundleIdentifier")?.as_string()?;
        // Multiple builds can share an identifier. Leave build selection to simctl.
        if !seen.insert(id) {
            ready.remove(id);
            continue;
        }
        // images.plist on this Mac marks mounted runtime images with 5.
        // Also verify the actual mounted bundle and its system build below.
        if image.get("state")?.as_unsigned_integer()? == 5
            && [image, runtime].iter().all(|dict| {
                ["isAvailable", "isUsable"]
                    .iter()
                    .all(|key| dict.get(key).is_none_or(|v| v.as_boolean() == Some(true)))
            })
            && let Some(profile) = mounted_runtime(runtime, id)
        {
            ready.insert(id.into(), profile);
        }
    }
    Some(ready)
}

fn mounted_runtime(runtime: &plist::Dictionary, id: &str) -> Option<RuntimeProfile> {
    let build = runtime.get("build")?.as_string()?;
    if build.is_empty() {
        return None;
    }
    let url = runtime
        .get("bundlePath")?
        .as_dictionary()?
        .get("relative")?
        .as_string()?;
    // Only the local file URLs seen in images.plist. Other escapes fall back.
    let path = url.strip_prefix("file://")?.replace("%20", " ");
    if !path.starts_with('/') || path.contains('%') {
        return None;
    }
    let contents = Path::new(&path).join("Contents");
    (plist_string(&contents.join("Info.plist"), "CFBundleIdentifier")? == id
        && plist_string(
            &contents.join("Resources/RuntimeRoot/System/Library/CoreServices/SystemVersion.plist"),
            "ProductBuildVersion",
        )? == build)
        .then_some(())?;
    read_plist(&contents.join("Resources/profile.plist"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_writes::fixtures::Temp;
    use serde_json::json;

    const ID: &str = "00000000-0000-0000-0000-000000000001";
    const OTHER: &str = "00000000-0000-0000-0000-000000000002";
    const RT: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";

    fn encode(value: serde_json::Value, binary: bool) -> Vec<u8> {
        let mut buf = Vec::new();
        if binary {
            plist::to_writer_binary(&mut buf, &value).unwrap();
        } else {
            plist::to_writer_xml(&mut buf, &value).unwrap();
        }
        buf
    }

    fn record(t: &Temp, state: u32, deleted: bool, binary: bool) {
        t.write(
            &format!("{ID}/device.plist"),
            encode(
                json!({
                    "UDID":ID, "name":"Démo & 📱","runtime":RT,"state":state,"isDeleted":deleted,
                    "runtimePolicy":"System","deviceType":"com.apple.CoreSimulator.SimDeviceType.iPhone-17"
                }),
                binary,
            ),
        );
    }

    fn fixture() -> Temp {
        let t = Temp::new();
        t.write(
            "device_set.plist",
            encode(json!({"Version":0,"DefaultDevices":{}}), true),
        );
        t.write(&format!("{ID}/data/marker"), "");
        record(&t, 1, false, false);
        t.write(
            "Profiles/DeviceTypes/iPhone 17.simdevicetype/Contents/Info.plist",
            encode(
                json!({"CFBundleIdentifier":"com.apple.CoreSimulator.SimDeviceType.iPhone-17"}),
                true,
            ),
        );
        t.write("Profiles/DeviceTypes/iPhone 17.simdevicetype/Contents/Resources/profile.plist",encode(json!({"modelIdentifier":"iPhone17,1","minRuntimeVersion":"18.1","supportedProductFamilyIDs":[1]}),false));
        t.write(
            "iOS 26.simruntime/Contents/Resources/profile.plist",
            encode(json!({"supportedProductFamilyIDs":[1,2]}), true),
        );
        let url = format!("file://{}/iOS%2026.simruntime/", t.0.display());
        t.write(
            "Images/images.plist",
            encode(
                json!({"images":[{"state":5,"runtimeInfo":{
                    "build":"23F1","bundleIdentifier":RT,"bundlePath":{"relative":url}
                }}]}),
                true,
            ),
        );
        t.write(
            "iOS 26.simruntime/Contents/Info.plist",
            encode(json!({"CFBundleIdentifier":RT}), false),
        );
        t.write("iOS 26.simruntime/Contents/Resources/RuntimeRoot/System/Library/CoreServices/SystemVersion.plist",
            encode(json!({"ProductBuildVersion":"23F1"}),true));
        t
    }

    fn scan(t: &Temp, id: Option<&str>) -> Option<Vec<Device>> {
        read_at(&t.0, "testing", id, &t.0, |_| Some((false, false)))
    }

    #[test]
    fn empty_standard_set_needs_no_index() {
        for token in ["", "testing"] {
            let t = Temp::new();
            let read = |id| read_at(&t.0, token, id, &t.0, |_| panic!("empty set"));
            assert_eq!(absent_at(&t.0, token, ID), Some(true));
            assert!(read(None).unwrap().is_empty());
            assert!(read(Some(ID)).unwrap().is_empty());
            for path in [
                "unexpected",
                &format!("{ID}/marker"),
                &format!("{OTHER}/marker"),
                "device_set.plist",
            ] {
                let odd = Temp::new();
                odd.write(path, "corrupt");
                assert_eq!(absent_at(&odd.0, token, ID), None);
                for id in [None, Some(ID)] {
                    assert!(read_at(&odd.0, token, id, &odd.0, |_| panic!()).is_none());
                }
            }
        }
    }

    #[test]
    fn mounted_ios_27_2_profiles_without_optional_keys() {
        let t = fixture();
        let runtime = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
        let kind = "com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro";
        let bundle = "Profiles/DeviceTypes/iPhone 18 Pro.simdevicetype/Contents";
        let contents = "iOS 27.2.simruntime/Contents";
        let url = format!("file://{}/iOS%2027.2.simruntime/", t.0.display());
        let write = |path: &str, value| t.write(path, encode(value, true));
        let path = format!("{ID}/device.plist");
        let mut device: serde_json::Value = plist::from_file(t.0.join(&path)).unwrap();
        device["runtime"] = json!(runtime);
        device["deviceType"] = json!(kind);
        write(&path, device);
        write(
            &format!("{bundle}/Info.plist"),
            json!({"CFBundleIdentifier": kind}),
        );
        write(
            &format!("{bundle}/Resources/profile.plist"),
            json!({
                "modelIdentifier": "iPhone19,2",
                "minRuntimeVersion": "27.0",
                "supportedProductFamilyIDs": [1]
            }),
        );
        write(
            "Images/images.plist",
            json!({"images": [{"state": 5, "runtimeInfo": {
                "build": "24B8117", "bundleIdentifier": runtime, "bundlePath": {"relative": url}
            }}]}),
        );
        write(
            &format!("{contents}/Info.plist"),
            json!({"CFBundleIdentifier": runtime}),
        );
        write(
            &format!(
                "{contents}/Resources/RuntimeRoot/System/Library/CoreServices/SystemVersion.plist"
            ),
            json!({"ProductBuildVersion": "24B8117"}),
        );
        write(
            &format!("{contents}/Resources/profile.plist"),
            json!({
                "supportedProductFamilyIDs": [2, 1],
                "unsupportedDeviceTypes": ["iPhone19,4"]
            }),
        );
        assert_eq!(scan(&t, None).unwrap()[0].os_version, "27.2");
    }

    #[test]
    fn reads_xml_and_binary_and_sees_changes() {
        let t = fixture();
        let d = scan(&t, None).unwrap().pop().unwrap();
        assert_eq!(d.name, "Démo & 📱");
        assert_eq!(d.state, "Shutdown");
        assert_eq!(d.set_token(), "testing");
        assert_eq!(d.os_version, "26.5");
        assert_eq!(d.data_path, t.0.join(ID).join("data"));
        record(&t, 1, false, true);
        assert_eq!(scan(&t, Some(ID)).unwrap(), [d]);
        record(&t, 1, true, true);
        assert!(scan(&t, None).unwrap().is_empty());
    }

    #[test]
    fn oversized_state_falls_back_even_when_the_xml_is_valid() {
        for path in ["device_set.plist".to_string(), format!("{ID}/device.plist")] {
            let t = fixture();
            let value = plist::Value::from_file(t.0.join(&path)).unwrap();
            let mut xml = Vec::new();
            value.to_writer_xml(&mut xml).unwrap();
            xml.resize((1 << 20) + 1, b' ');
            t.write(&path, xml);
            assert!(scan(&t, None).is_none());
        }
    }

    #[test]
    fn one_bad_device_discards_whole_list_but_not_unrelated_lookup() {
        let t = fixture();
        t.write(&format!("{OTHER}/device.plist"), "corrupt");
        assert!(scan(&t, None).is_none());
        assert_eq!(scan(&t, Some(ID)).unwrap().len(), 1);
        assert!(scan(&t, Some(OTHER)).is_none());
        t.write("device_set.plist", "corrupt");
        assert!(scan(&t, Some(ID)).is_none());
    }

    #[test]
    fn numeric_state_needs_matching_process_evidence() {
        let t = fixture();
        for n in [0, 1, 2, 3, 4, 5, 99, u32::MAX] {
            record(&t, n, false, true);
            for alive in [
                None,
                Some((true, false)),
                Some((false, true)),
                Some((false, false)),
                Some((true, true)),
            ] {
                for id in [None, Some(ID)] {
                    let rows = read_at(&t.0, "testing", id, &t.0, |data| {
                        assert_eq!(data, t.0.join(ID).join("data"));
                        alive
                    });
                    match (n, alive) {
                        (1, Some((false, false))) => assert_eq!(rows.unwrap()[0].state, "Shutdown"),
                        (3, Some((true, true))) => assert_eq!(rows.unwrap()[0].state, "Booted"),
                        _ => assert!(rows.is_none(), "{n} {alive:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn probe_reports_evidence_even_when_set_validation_fails() {
        let t = fixture();
        let probe = |alive| probe_at(&t.0, "testing", ID, &t.0, |_| alive);
        assert_eq!(
            probe(Some((false, false))),
            (Some(1), Some(false), Some(false), "Shutdown")
        );
        record(&t, 3, false, true);
        assert_eq!(
            probe(Some((true, true))),
            (Some(3), Some(true), Some(true), "Booted")
        );
        assert_eq!(
            probe(Some((true, false))),
            (Some(3), Some(true), Some(false), "Fallback")
        );
        assert_eq!(
            probe(Some((false, false))),
            (Some(3), Some(false), Some(false), "Fallback")
        );
        t.write("device_set.plist", "corrupt");
        assert_eq!(
            probe(Some((true, true))),
            (Some(3), Some(true), Some(true), "Fallback")
        );
        t.move_aside(&t.0.join(ID));
        assert_eq!(probe(None), (None, None, None, "Fallback"));
    }

    #[test]
    fn mixed_states_use_exact_canonical_paths_and_fail_as_a_set() {
        let t = fixture();
        let mut other: serde_json::Value =
            plist::from_file(t.0.join(ID).join("device.plist")).unwrap();
        other["UDID"] = json!(OTHER);
        other["state"] = json!(3);
        t.write(&format!("{OTHER}/device.plist"), encode(other, true));
        t.write(&format!("{OTHER}/data/marker"), "");
        t.symlink("alias", &t.0);
        let rows = read_at(&t.0.join("alias"), "test", None, &t.0, |path| {
            let live = path == t.0.join(OTHER).join("data");
            Some((live, live))
        })
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|d| d.is_booted() == (d.udid == OTHER)));
        assert!(scan(&t, None).is_none());
        assert_eq!(scan(&t, Some(ID)).unwrap().len(), 1);
    }

    #[test]
    fn transition_during_scan_invalidates_the_set() {
        let t = fixture();
        let file = t.0.join(ID).join("device.plist");
        let rows = read_at(&t.0, "testing", None, &t.0, |_| {
            t.move_aside(&file);
            record(&t, 3, false, true);
            Some((false, false))
        });
        assert!(rows.is_none());
    }

    #[test]
    fn uncertain_device_records_fall_back() {
        for (key, value) in [
            ("UDID", json!(OTHER)),
            ("isAvailable", json!(false)),
            ("runtimePolicy", json!("unknown")),
            (
                "deviceType",
                json!("com.apple.CoreSimulator.SimDeviceType.missing"),
            ),
        ] {
            let t = fixture();
            let path = format!("{ID}/device.plist");
            let mut record: serde_json::Value = plist::from_file(t.0.join(&path)).unwrap();
            record[key] = value;
            t.write(&path, encode(record, false));
            assert!(scan(&t, None).is_none(), "{key}");
        }
    }

    #[test]
    fn ambiguous_runtime_builds_fall_back() {
        let t = fixture();
        let mut index: serde_json::Value =
            plist::from_file(t.0.join("Images/images.plist")).unwrap();
        let mut other = index["images"][0].clone();
        other["runtimeInfo"]["build"] = json!("23F2");
        index["images"].as_array_mut().unwrap().push(other);
        t.write("Images/images.plist", encode(index, true));
        assert!(scan(&t, Some(ID)).is_none());
    }

    #[test]
    fn incompatible_runtime_and_device_type_fall_back() {
        let t = fixture();
        for (min, max, family) in [("27.0", "28", 1), ("18.0", "26.4", 1), ("18.0", "27", 3)] {
            t.write("Profiles/DeviceTypes/iPhone 17.simdevicetype/Contents/Resources/profile.plist",encode(json!({"modelIdentifier":"iPhone17,1","minRuntimeVersion":min,"maxRuntimeVersion":max,"supportedProductFamilyIDs":[family]}),false));
            assert!(scan(&t, None).is_none());
        }
        let t = fixture();
        t.write(
            "iOS 26.simruntime/Contents/Resources/profile.plist",
            encode(
                json!({"supportedProductFamilyIDs":[1],"unsupportedDeviceTypes":["iPhone17,1"]}),
                false,
            ),
        );
        assert!(scan(&t, None).is_none());
    }

    #[test]
    fn stale_or_missing_runtime_falls_back() {
        let t = fixture();
        t.write(
            "iOS 26.simruntime/Contents/Info.plist",
            encode(json!({"CFBundleIdentifier":"other"}), true),
        );
        assert!(scan(&t, None).is_none());
        t.write("Images/images.plist", encode(json!({"images":[]}), true));
        assert!(scan(&t, None).is_none());
    }
}
