//! Never retain unselected values (notably cmdline and gRPC credentials).
use leansim_host::proc;
use std::{
    collections::BTreeMap,
    fs::{Metadata, OpenOptions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub type Ini = BTreeMap<String, String>;
const MAX: u64 = 128 * 1024;

pub fn read(path: &Path, keys: &[&str], private: bool) -> Option<(Ini, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    parse(file, keys, private)
}

pub fn parse(file: std::fs::File, keys: &[&str], private: bool) -> Option<(Ini, Metadata)> {
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.len() > MAX
        || (private && (meta.uid() != proc::uid() || meta.mode() & 0o022 != 0))
    {
        return None;
    }
    // Scan key prefixes only. Skip unselected values without constructing
    // strings or retaining an entire registration (including its command line).
    let mut input = BufReader::new(file.take(MAX + 1));
    let mut ini = Ini::new();
    let mut key = Vec::new();
    let mut value = String::new();
    loop {
        key.clear();
        loop {
            let buf = input.fill_buf().ok()?;
            if buf.is_empty() {
                return (input.get_ref().limit() > 0).then_some((ini, meta));
            }
            let byte = buf[0];
            input.consume(1);
            if byte == b'=' {
                break;
            }
            if byte == b'\n' {
                key.clear();
                continue;
            }
            if key.len() == 256 {
                input.skip_until(b'\n').ok()?;
                key.clear();
                continue;
            }
            key.push(byte);
        }
        let selected = std::str::from_utf8(&key)
            .ok()
            .map(str::trim)
            .filter(|k| keys.contains(k));
        let Some(key) = selected else {
            input.skip_until(b'\n').ok()?;
            continue;
        };
        value.clear();
        input.read_line(&mut value).ok()?;
        let val = value.trim();
        if val.chars().any(char::is_control) || ini.insert(key.into(), val.into()).is_some() {
            return None;
        }
    }
}

pub fn text(ini: &Ini, key: &str) -> Option<String> {
    ini.get(key).filter(|s| valid_name(s)).cloned()
}

pub fn image_fields(ini: &Ini) -> impl Iterator<Item = &String> {
    ["tag.id", "tag.ids", "image.sysdir.1"]
        .into_iter()
        .filter_map(move |key| ini.get(key))
}

pub fn is_atd(ini: &Ini) -> bool {
    image_fields(ini)
        .chain(ini.get("disk.systemPartition.initPath"))
        .flat_map(|s| s.split([',', ';', '/', ' ']))
        .any(|tag| matches!(tag, "aosp_atd" | "google_atd"))
}

pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub fn version(ini: &Ini, key: &str) -> Option<String> {
    // Accept only known numeric build decorations. Never echo free-form tails.
    let raw = ini.get(key)?;
    let base = if let Some((v, build)) = raw.split_once(" (build_id ") {
        build.strip_suffix(')')?.parse::<u32>().ok()?;
        v
    } else {
        raw
    };
    let numeric = if let Some((v, rc)) = base.split_once("-rc") {
        rc.parse::<u32>().ok()?;
        v
    } else {
        base
    };
    (valid_name(base) && numeric.split('.').all(|v| v.parse::<u32>().is_ok()))
        .then(|| base.to_owned())
}
