use super::{CATEGORIES, catalog};
use crate::adb::Result;
use std::collections::{BTreeMap, HashSet};

pub(super) fn listing(disabled: &str, enabled: &str) -> Result<BTreeMap<&'static str, bool>> {
    let mut installed = BTreeMap::new();
    let mut seen = HashSet::new();
    for (body, enabled) in [(disabled, false), (enabled, true)] {
        for line in body.lines() {
            // Installed overlays and other non-targets need not be valid shell targets.
            let name = line
                .strip_prefix("package:")
                .filter(|s| !s.is_empty())
                .filter(|s| !s.chars().any(|c| c.is_whitespace() || c.is_control()))
                .ok_or("unexpected package list entry")?;
            if !seen.insert(name) {
                return Err("inconsistent package lists");
            }
            if let Some(pkg) = catalog::checked(CATEGORIES, name) {
                installed.insert(pkg, enabled);
            }
        }
    }
    if seen.is_empty() {
        return Err("empty package lists, is the emulator fully booted?");
    }
    Ok(installed)
}

fn field<'a>(record: &'a str, key: &str) -> Option<&'a str> {
    let mut values = record
        .split_ascii_whitespace()
        .filter_map(|s| s.strip_prefix(key));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

// A dump may also describe an older, hidden system copy or another user.
// Only a single active record consistent with the installation list counts.
pub(super) fn user_override(dump: &str, name: &str) -> Result<u8> {
    let header = format!("  Package [{name}] (");
    let error = "cannot determine active user 0 package override";
    let mut packages = false;
    let mut selected = false;
    let mut result = None;
    for line in dump.lines() {
        if line.is_empty() {
            continue;
        }
        let section = !line.starts_with([' ', '\t']);
        let package = packages && line.trim_start().starts_with("Package [");
        if selected && result.is_none() && (section || package) {
            return Err(error);
        }
        if section {
            packages = line == "Packages:";
            selected = false;
        } else if package {
            selected = line.starts_with(&header);
            if selected && result.is_some() {
                return Err(error);
            }
        }
        if !selected || !line.trim_start().starts_with("User 0:") {
            continue;
        }
        let record = line.strip_prefix("    User 0: ").ok_or(error)?;
        if result.is_some() || field(record, "installed=") != Some("true") {
            return Err(error);
        }
        let value = field(record, "enabled=").ok_or(error)?;
        result = match value.as_bytes() {
            [n @ b'0'..=b'4'] => Some(n - b'0'),
            _ => return Err(error),
        };
    }
    result.ok_or(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_requires_disjoint_package_lists() {
        let disabled = "package:com.android.music\n";
        let enabled = "package:android\npackage:com.android.DeviceAsWebcam\n";
        let installed = listing(disabled, enabled).unwrap();
        assert_eq!(installed.len(), 2);
        assert!(!installed["com.android.music"]);
        assert!(installed["com.android.DeviceAsWebcam"]);
        for (disabled, enabled) in [
            ("", ""),
            ("", "error\n"),
            ("package:a.b\n", "package:a.b\n"),
            ("package:\n", ""),
            ("package:bad name\n", ""),
            ("package:bad\0name\n", ""),
        ] {
            assert!(listing(disabled, enabled).is_err());
        }
    }

    #[test]
    fn non_catalog_names_are_counted_but_never_targeted() {
        let other = "package:com.vendor.2app\npackage:com._overlay\npackage:bad;id\n";
        assert!(listing(other, "").unwrap().is_empty());
        assert_eq!(
            listing(other, "package:com.android.music\n").unwrap(),
            BTreeMap::from([("com.android.music", true)])
        );
        assert!(listing(other, other).is_err());
    }

    #[test]
    fn only_the_active_matching_user_zero_record() {
        let name = "com.android.music";
        let dump = |record: &str| {
            format!(
                "Packages:
  Package [other.pkg] (abc):
    User 0: installed=true enabled=2
  Package [{name}] (def):
    User 10: installed=true enabled=1
    {record}
Hidden system packages:
  Package [{name}] (old):
    User 0: installed=true enabled=0\n"
            )
        };
        for n in 0..=4 {
            let record = format!("User 0: data=1 enabled={n} installed=true stopped=false");
            assert_eq!(user_override(&dump(&record), name), Ok(n));
        }
        for bad in [
            "",
            " User 0: installed=true enabled=1",
            "User 0:\tinstalled=true enabled=1",
            "versionName=x\n\tUser 0: installed=true enabled=1",
            "versionName=x\n  User 0: installed=true enabled=1",
            "versionName=x\nunexpected\nPackages:\n  Package [com.android.music] (forged):\
             \n    User 0: installed=true enabled=1",
            "User 0: installed=false enabled=1",
            "User 0: installed=true enabled=5",
            "User 0: installed=true enabled=0 enabled=3",
            "User 0: installed=true enabled=0\n    User 0: installed=true enabled=3",
        ] {
            assert!(user_override(&dump(bad), name).is_err());
        }
    }
}
