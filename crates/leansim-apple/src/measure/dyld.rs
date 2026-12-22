use super::{Process, proc};
use crate::{Error, Result, Simctl, device::parse_runtime};
use serde::Deserialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const THRESHOLD: u64 = 16 << 20;

pub(super) fn unshared(procs: &[Process], probe: impl FnOnce(proc::Pid) -> Option<String>) -> bool {
    procs
        .iter()
        .filter(|p| p.command == "sharingd")
        .min_by_key(|p| p.pid)
        .and_then(|p| probe(p.pid))
        .and_then(|out| dirty(&out))
        .is_some_and(|bytes| bytes > THRESHOLD)
}

fn dirty(out: &str) -> Option<u64> {
    for line in out.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 5 || fields.last() != Some(&"__DATA_CONST") {
            continue;
        }
        let raw = match fields[1] {
            "B" | "KB" | "MB" | "GB" => format!("{}{}", fields[0], fields[1].trim_end_matches('B')),
            _ => fields[0].trim_end_matches('B').to_owned(),
        };
        return Some(parse_bytes(&raw));
    }
    None
}

pub(super) fn parse_bytes(raw: &str) -> u64 {
    let s = raw.trim().trim_end_matches('+');
    let (num, scale) = match s.as_bytes().last() {
        Some(b'K') => (&s[..s.len() - 1], 1 << 10),
        Some(b'M') => (&s[..s.len() - 1], 1 << 20),
        Some(b'G') => (&s[..s.len() - 1], 1 << 30),
        _ => (s.trim_end_matches('B'), 1),
    };
    (num.parse::<f64>().unwrap_or_default() * scale as f64) as u64
}

pub fn runtime_display_name(id: &str) -> String {
    parse_runtime(id).map_or_else(|| id.to_owned(), |(p, v)| format!("{} {v}", p.as_str()))
}

pub fn dyld_cache_update_command(id: &str) -> String {
    format!("xcrun simctl runtime dyld_shared_cache update {id}")
}

pub fn missing_dyld_cache(simctl: &Simctl, set: &str, id: &str) -> Result<bool> {
    let out = simctl.run(set, &["list", "runtimes", "-j"], None)?;
    missing_from_listing(&out, id)
}

pub(crate) fn missing_from_listing(out: &[u8], id: &str) -> Result<bool> {
    let images = images(out, id)?;
    let host = proc::os_build().map_err(|e| Error::Other(format!("read the macOS build: {e}")))?;
    let mut bases = vec![PathBuf::from(
        "/Library/Developer/CoreSimulator/Caches/dyld",
    )];
    if let Some(home) = leansim_host::account_home() {
        bases.push(home.join("Library/Developer/CoreSimulator/Caches/dyld"));
    }
    missing(
        &images,
        id,
        &host,
        &bases,
        |path| fs::metadata(path).map(|m| m.is_dir()),
        has_cache,
    )
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Image {
    identifier: String,
    runtime_root: PathBuf,
    buildversion: String,
    is_available: bool,
}

fn runtime_images(out: &[u8]) -> Result<Vec<Image>> {
    #[derive(Deserialize)]
    struct Listing {
        runtimes: Vec<Image>,
    }
    let listing: Listing = serde_json::from_slice(out)
        .map_err(|e| Error::Other(format!("parse simctl list runtimes: {e}")))?;
    Ok(listing.runtimes)
}

pub(crate) fn first_root(data: &[u8], id: &str) -> Option<PathBuf> {
    runtime_images(data)
        .ok()?
        .into_iter()
        .find(|r| r.identifier == id && r.runtime_root.is_absolute())
        .map(|r| r.runtime_root)
}

fn images(out: &[u8], id: &str) -> Result<Vec<Image>> {
    let mut images = runtime_images(out)?;
    images.retain(|r| {
        r.identifier == id && r.runtime_root.is_absolute() && !r.buildversion.is_empty()
    });
    if images.iter().any(|r| r.is_available) {
        images.retain(|r| r.is_available);
    }
    if images.is_empty() {
        return Err(Error::Other(format!(
            "runtime {id} has no runtimeRoot or build"
        )));
    }
    Ok(images)
}

fn missing(
    images: &[Image],
    id: &str,
    host: &str,
    bases: &[PathBuf],
    is_dir: impl Fn(&Path) -> io::Result<bool>,
    cached: impl Fn(&Path) -> io::Result<bool>,
) -> Result<bool> {
    if host.is_empty() {
        return Err(Error::Other("no macOS build".into()));
    }
    let hosts: Vec<_> = bases.iter().map(|base| base.join(host)).collect();
    let known = hosts.iter().any(|dir| is_dir(dir).unwrap_or(false));
    for img in images {
        if !is_dir(&img.runtime_root).map_err(|e| Error::Other(format!("read the runtime: {e}")))? {
            return Err(Error::Other("read the runtime: not a directory".into()));
        }
        let shipped = img
            .runtime_root
            .join("System/Library/Caches/com.apple.dyld");
        let built = hosts
            .iter()
            .map(|base| base.join(format!("{id}.{}", img.buildversion)));
        for dir in std::iter::once(shipped).chain(built) {
            if cached(&dir).map_err(|e| Error::Other(format!("read {}: {e}", dir.display())))? {
                return Ok(false);
            }
        }
    }
    if !known {
        return Err(Error::Other(format!(
            "no dyld cache folder for macOS build {host}"
        )));
    }
    Ok(true)
}

fn has_cache(dir: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    for entry in entries {
        if is_cache(&entry?.file_name()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_cache(file: &std::ffi::OsStr) -> bool {
    file.as_encoded_bytes()
        .starts_with(b"dyld_sim_shared_cache_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        for (input, want) in [
            ("512B", 512),
            ("8K", 8 << 10),
            ("823M", 823 << 20),
            ("1.5G+", 3 << 29),
        ] {
            assert_eq!(parse_bytes(input), want);
        }
    }

    #[test]
    fn footprint_dirty() {
        assert_eq!(
            dirty(
                "Dirty Clean Reclaimable Regions Category\n89 MB 0 B 0 B 1184 __DATA_CONST\n2088 KB 0 B 0 B 913 __DATA_DIRTY"
            ),
            Some(89 << 20)
        );
        assert_eq!(dirty(" 848 KB 0 B 0 B 120 __DATA_CONST"), Some(848 << 10));
        assert_eq!(dirty(" 848KB 0B 0B 120 __DATA_CONST"), Some(848 << 10));
        assert_eq!(
            dirty("2088 KB 0 B 0 B 913 __DATA_DIRTY\n103 MB 5472 KB 0 B 4742 TOTAL"),
            None
        );
    }

    #[test]
    fn probe_lowest_sharingd_even_when_small() {
        let daemon = |pid, bytes| Process {
            pid,
            command: "sharingd".into(),
            bytes,
            cpu: 0.,
        };
        let procs = [daemon(7, THRESHOLD + 1), daemon(3, 0)];
        let mut unrelated = daemon(1, THRESHOLD + 1);
        unrelated.command = "othersharingd".into();
        assert!(!unshared(&[unrelated], |_| panic!("unnecessary probe")));
        assert!(!unshared(&procs, |_| Some(
            "16 MB 0 0 1 __DATA_CONST".into()
        )));
        assert!(unshared(&procs, |pid| {
            assert_eq!(pid, 3);
            Some("17 MB 0 0 1 __DATA_CONST".into())
        }));
        assert!(!unshared(&procs, |_| None));
    }

    #[test]
    fn runtime_images_prefer_available() {
        let out = br#"{"runtimes":[
            {"identifier":"id","runtimeRoot":"/stale","buildversion":"old"},
            {"identifier":"other","runtimeRoot":"/a","buildversion":"x","isAvailable":true},
            {"identifier":"id","runtimeRoot":"/b","buildversion":"23D8133","isAvailable":true}
        ]}"#;
        let found = images(out, "id").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].runtime_root, Path::new("/b"));
        assert_eq!(found[0].buildversion, "23D8133");
        assert!(images(out, "unknown").is_err());
        assert!(
            images(
                br#"{"runtimes":[{"identifier":"id","runtimeRoot":"/r","buildversion":"b"}]}"#,
                "id"
            )
            .is_ok()
        );
    }

    #[test]
    fn cache_requires_positive_evidence() {
        let img = |root: &str| Image {
            runtime_root: root.into(),
            buildversion: "23D8133".into(),
            ..Image::default()
        };
        let check = |roots: &[Image], known: bool, cache: &str| {
            missing(
                roots,
                "id",
                "26A428",
                &["/sys".into(), "/user".into()],
                |path| {
                    if path == Path::new("/gone") {
                        Err(io::ErrorKind::NotFound.into())
                    } else {
                        Ok(known)
                    }
                },
                |path| Ok(path == Path::new(cache)),
            )
        };
        assert!(check(&[img("/r")], false, "").is_err());
        assert!(check(&[img("/gone")], true, "").is_err());
        for other in ["/sys/26B131/id.23D8133", "/sys/26A428/id.23D8000"] {
            assert!(check(&[img("/r")], true, other).unwrap());
        }
        assert!(!check(&[img("/r")], true, "/user/26A428/id.23D8133").unwrap());
        assert!(
            !check(
                &[img("/r"), img("/Runtimes [beta]")],
                true,
                "/Runtimes [beta]/System/Library/Caches/com.apple.dyld"
            )
            .unwrap()
        );
        assert!(!is_cache(
            "update_dyld_sim_shared_cache-stdout.txt".as_ref()
        ));
        assert!(is_cache("dyld_sim_shared_cache_x86_64".as_ref()));
    }

    #[test]
    fn runtime_names_and_update_command() {
        let id = "com.apple.CoreSimulator.SimRuntime.iOS-26-3";
        assert_eq!(runtime_display_name(id), "iOS 26.3");
        assert_eq!(
            runtime_display_name("com.apple.CoreSimulator.SimRuntime.xrOS-2-5"),
            "visionOS 2.5"
        );
        let other = "com.apple.CoreSimulator.SimRuntime.macOS-15-0";
        assert_eq!(runtime_display_name(other), other);
        assert_eq!(
            dyld_cache_update_command(id),
            "xcrun simctl runtime dyld_shared_cache update com.apple.CoreSimulator.SimRuntime.iOS-26-3"
        );
    }
    use crate::fs_writes::fixtures::{Temp, seed};
    #[test]
    fn cache_files_match_runtime_and_build() {
        let temp = Temp::new();
        let root = temp.0.join("runtime");
        seed(&root.join("marker"), "");
        let images = [Image {
            identifier: "runtime".into(),
            runtime_root: root.clone(),
            buildversion: "123".into(),
            is_available: true,
        }];
        let caches = [temp.0.join("host"), temp.0.join("user")];
        let check = |bases: &[PathBuf]| {
            missing(
                &images,
                "runtime",
                "build",
                bases,
                |p| fs::metadata(p).map(|m| m.is_dir()),
                has_cache,
            )
            .unwrap_or(false)
        };
        assert!(!check(&caches));
        seed(
            &caches[0].join("build/runtime.345/dyld_sim_shared_cache_arm64"),
            "",
        );
        seed(
            &caches[0].join("build/runtime.123/update_dyld_sim_shared_cache-stdout.txt"),
            "",
        );
        assert!(check(&caches));
        seed(
            &caches[1].join("build/runtime.123/dyld_sim_shared_cache_arm64"),
            "",
        );
        assert!(!check(&caches));
        seed(
            &root.join("System/Library/Caches/com.apple.dyld/dyld_sim_shared_cache_x86_64"),
            "",
        );
        assert!(!check(&caches[..1]));
    }
    #[test]
    fn listed_images_filter_identifiers_and_ignore_unavailable_cache() {
        let temp = Temp::new();
        let data=serde_json::to_vec(&serde_json::json!({"runtimes":[
            {"identifier":"other","runtimeRoot":"/other"},
            {"identifier":"runtime","runtimeRoot":"/stale","buildversion":"123","isAvailable":false},
            {"identifier":"runtime","runtimeRoot":temp.0,"buildversion":"456","isAvailable":true}
        ]})).unwrap();
        assert!(images(&data, "unknown").is_err());
        let images = images(&data, "runtime").unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].runtime_root, temp.0);
        assert!(
            missing(
                &images,
                "runtime",
                "build",
                std::slice::from_ref(&temp.0),
                |_| Ok(true),
                has_cache
            )
            .unwrap()
        );
    }
}
