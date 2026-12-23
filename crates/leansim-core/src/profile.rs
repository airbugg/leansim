//! Profiles: which managed daemons a slim boot disables, and the delta that
//! moves a device from its current state to that profile.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::catalog;

/// The Apple simulator platforms. Platform-specific exceptions live in
/// [`Profile::desired_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Platform {
    #[default]
    #[serde(rename = "iOS")]
    Ios,
    #[serde(rename = "tvOS")]
    TvOs,
    #[serde(rename = "watchOS")]
    WatchOs,
    #[serde(rename = "visionOS")]
    VisionOs,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Ios => "iOS",
            Platform::TvOs => "tvOS",
            Platform::WatchOs => "watchOS",
            Platform::VisionOs => "visionOS",
        }
    }
}

/// A resolved selection: categories left fully enabled and labels kept running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    pub except_categories: BTreeSet<String>,
    pub keep: BTreeSet<String>,
}

impl Profile {
    /// The labels this profile disables, independent of platform. Categories
    /// share labels, so a label stays enabled when any excepted category lists it.
    pub fn desired(&self) -> BTreeSet<String> {
        let c = catalog();
        let mut set = c.slimmable().clone();
        for cat in c
            .categories
            .iter()
            .filter(|cat| self.except_categories.contains(&cat.id))
        {
            for l in &cat.labels {
                set.remove(l);
            }
        }
        for l in &self.keep {
            set.remove(l);
        }
        set
    }

    /// [`Profile::desired`] with the platform's required services left enabled.
    pub fn desired_for(&self, platform: Platform) -> BTreeSet<String> {
        let mut set = self.desired();
        match platform {
            // watchOS re-enables homed after startup; keeping it on avoids a slim
            // state that drifts as soon as the Watch finishes starting.
            Platform::WatchOs => {
                set.remove("com.apple.homed");
            }
            // visionOS serves its simulated surroundings as mobile assets;
            // without mobileassetd it boots into a black space.
            Platform::VisionOs => {
                set.remove("com.apple.mobileassetd");
            }
            Platform::Ios | Platform::TvOs => {}
        }
        set
    }
}

/// The launchctl transitions that move a device to its profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    pub to_disable: Vec<String>,
    pub to_enable: Vec<String>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.to_disable.is_empty() && self.to_enable.is_empty()
    }
}

/// Sorted transitions from `current` (disabled labels) to `desired`.
/// Compatibility labels can be enabled but never disabled.
pub fn delta(current: &BTreeSet<String>, desired: &BTreeSet<String>) -> Delta {
    let catalog = catalog();
    Delta {
        to_disable: desired
            .iter()
            .filter(|l| catalog.slimmable().contains(*l) && !current.contains(*l))
            .cloned()
            .collect(),
        to_enable: current
            .iter()
            .filter(|l| catalog.managed().contains(*l) && !desired.contains(*l))
            .cloned()
            .collect(),
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("read profile {path}: {reason}")]
    Read { path: String, reason: String },
    #[error("profile {path} is empty; write {{}} for the default profile")]
    Empty { path: String },
    #[error("parse profile {path}: {reason}")]
    Parse { path: String, reason: String },
    #[error("profile {path}: unknown category \"{id}\" (see `leansim profiles`)")]
    UnknownCategoryInFile { path: String, id: String },
    #[error("profile {path}: \"{label}\" is not a managed daemon (see `leansim profiles`)")]
    UnmanagedInFile { path: String, label: String },
    #[error("unknown category \"{0}\" (see `leansim profiles`)")]
    UnknownCategory(String),
    #[error("--profile cannot be combined with --except or --keep")]
    ProfileWithFlags,
}

const FIELDS: [&str; 4] = ["name", "description", "except", "keep"];

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The on-disk profile applied with `on --profile <path>`. Unknown fields are
/// rejected so a typo fails loudly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlimProfile {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep: Vec<String>,
}

impl SlimProfile {
    /// Parses a profile file with the same rules as simslim's Go decoder: the
    /// root must be an object (or null, the default profile); keys match
    /// exactly or case-insensitively, the last duplicate wins; null fields and
    /// list entries count as empty; unknown keys are rejected; anything after
    /// the first JSON value is ignored.
    pub fn parse(path: &str, data: &str) -> Result<Self, ProfileError> {
        let parse_err = |reason: String| ProfileError::Parse {
            path: path.into(),
            reason,
        };
        let root = match serde_json::Deserializer::from_str(data)
            .into_iter::<Value>()
            .next()
        {
            None => return Err(ProfileError::Empty { path: path.into() }),
            Some(Err(e)) => return Err(parse_err(e.to_string())),
            Some(Ok(v)) => v,
        };
        let fields = match root {
            Value::Null => return Ok(Self::default()),
            Value::Object(map) => map,
            other => {
                return Err(parse_err(format!(
                    "json: cannot unmarshal {} into Go value of type simslim.SlimProfile",
                    json_kind(&other)
                )));
            }
        };
        let mut sp = Self::default();
        for (key, value) in fields {
            let field = FIELDS
                .iter()
                .find(|f| **f == key)
                .or_else(|| FIELDS.iter().find(|f| f.eq_ignore_ascii_case(&key)))
                .ok_or_else(|| parse_err(format!("json: unknown field \"{key}\"")))?;
            let mismatch = |want: &str, got: &Value| {
                parse_err(format!(
                    "json: cannot unmarshal {} into Go struct field SlimProfile.{field} of type {want}",
                    json_kind(got)
                ))
            };
            match *field {
                "name" | "description" => {
                    let text = match &value {
                        Value::Null => String::new(),
                        Value::String(s) => s.clone(),
                        other => return Err(mismatch("string", other)),
                    };
                    if *field == "name" {
                        sp.name = text
                    } else {
                        sp.description = text
                    }
                }
                _ => {
                    let list = match value {
                        Value::Null => Vec::new(),
                        Value::Array(items) => items
                            .into_iter()
                            .map(|item| match item {
                                Value::Null => Ok(String::new()),
                                Value::String(s) => Ok(s),
                                other => Err(mismatch("string", &other)),
                            })
                            .collect::<Result<_, _>>()?,
                        other => return Err(mismatch("[]string", &other)),
                    };
                    if *field == "except" {
                        sp.except = list
                    } else {
                        sp.keep = list
                    }
                }
            }
        }
        Ok(sp)
    }

    /// Validates against the catalog and resolves to a [`Profile`]. Keep entries
    /// may name always-enabled services: profiles written before a service
    /// became always-enabled must stay valid.
    pub fn resolve(&self, path: &str) -> Result<Profile, ProfileError> {
        let c = catalog();
        let mut p = Profile::default();
        for id in self
            .except
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if c.category(id).is_none() {
                return Err(ProfileError::UnknownCategoryInFile {
                    path: path.into(),
                    id: id.into(),
                });
            }
            p.except_categories.insert(id.into());
        }
        for label in self.keep.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if !c.managed().contains(label) {
                return Err(ProfileError::UnmanagedInFile {
                    path: path.into(),
                    label: label.into(),
                });
            }
            p.keep.insert(label.into());
        }
        Ok(p)
    }

    /// Indented JSON with a trailing newline, as simslim writes it.
    pub fn to_json(&self) -> String {
        let pretty = serde_json::to_string_pretty(self).expect("profile serializes");
        // These characters only occur inside JSON strings, where Go's encoder
        // writes them as escapes; match it byte for byte.
        let mut s = String::with_capacity(pretty.len() + 1);
        for ch in pretty.chars() {
            match ch {
                '<' => s.push_str("\\u003c"),
                '>' => s.push_str("\\u003e"),
                '&' => s.push_str("\\u0026"),
                '\u{2028}' => s.push_str("\\u2028"),
                '\u{2029}' => s.push_str("\\u2029"),
                c => s.push(c),
            }
        }
        s.push('\n');
        s
    }
}

pub fn load_slim_profile(path: &Path) -> Result<Profile, ProfileError> {
    let shown = path.display().to_string();
    let bytes = std::fs::read(path).map_err(|e| ProfileError::Read {
        path: shown.clone(),
        reason: e.to_string(),
    })?;
    // Go's decoder replaces invalid UTF-8 with U+FFFD instead of failing.
    let data = String::from_utf8_lossy(&bytes);
    SlimProfile::parse(&shown, &data)?.resolve(&shown)
}

/// The comma-separated list syntax of `--except`, `--keep`, `--requires` and
/// `--categories`, with blank entries dropped.
pub fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

/// The profile for an `on` invocation. A `--profile` file is the single source
/// of truth, so it cannot be combined with `--except`/`--keep`.
pub fn build_profile(
    profile_path: Option<&Path>,
    except: &str,
    keep: &str,
) -> Result<Profile, ProfileError> {
    if let Some(path) = profile_path.filter(|p| !p.as_os_str().is_empty()) {
        if !except.is_empty() || !keep.is_empty() {
            return Err(ProfileError::ProfileWithFlags);
        }
        return load_slim_profile(path);
    }
    let c = catalog();
    let mut p = Profile::default();
    for id in split_list(except) {
        if c.category(&id).is_none() {
            return Err(ProfileError::UnknownCategory(id));
        }
        p.except_categories.insert(id);
    }
    p.keep.extend(split_list(keep));
    Ok(p)
}

/// A JSON filename derived from a profile name, for when the target is a
/// directory. Runs of other characters collapse to one hyphen.
pub fn profile_file_name(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    // Go lowercases rune by rune (simple case mapping): U+0130 becomes a plain
    // "i", where Rust's full mapping adds a combining dot.
    let lower = name
        .trim()
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c));
    for ch in lower {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '.' {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches(|c| c == '-' || c == '.');
    if slug.is_empty() {
        "profile.json".into()
    } else if slug.ends_with(".json") {
        slug.into()
    } else {
        format!("{slug}.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn full_profile_disables_every_slimmable_label() {
        let every: BTreeSet<String> = catalog()
            .categories
            .iter()
            .flat_map(|c| c.labels.clone())
            .collect();
        assert_eq!(Profile::default().desired(), every);
    }

    #[test]
    fn excepted_category_keeps_shared_labels() {
        let c = catalog();
        let p = Profile {
            except_categories: set(&["icloud"]),
            ..Default::default()
        };
        let desired = p.desired();
        let kept = &c.category("icloud").unwrap().labels;
        for l in c.categories.iter().flat_map(|cat| &cat.labels) {
            assert_eq!(desired.contains(l), !kept.contains(l), "{l}");
        }
    }

    #[test]
    fn platform_exceptions() {
        let p = Profile::default();
        assert!(!p.desired_for(Platform::WatchOs).contains("com.apple.homed"));
        assert!(
            !p.desired_for(Platform::VisionOs)
                .contains("com.apple.mobileassetd")
        );
        assert_eq!(p.desired_for(Platform::Ios), p.desired());
    }

    #[test]
    fn delta_never_touches_unmanaged_labels() {
        let managed = catalog().slimmable().iter().next().unwrap().clone();
        let current = set(&["com.example.unmanaged"]);
        let desired = set(&[managed.as_str(), "com.example.other"]);
        let d = delta(&current, &desired);
        assert_eq!(d.to_disable, vec![managed]);
        assert!(d.to_enable.is_empty());
    }

    #[test]
    fn delta_only_enables_compatibility_labels() {
        let compatibility: BTreeSet<_> = catalog()
            .managed()
            .difference(catalog().slimmable())
            .cloned()
            .collect();
        assert!(!compatibility.is_empty());
        let empty = BTreeSet::new();
        assert!(delta(&empty, &compatibility).is_empty());
        assert_eq!(
            delta(&compatibility, &empty).to_enable,
            compatibility.into_iter().collect::<Vec<_>>()
        );
    }

    #[test]
    fn delta_is_empty_at_profile() {
        let desired = Profile::default().desired();
        assert!(delta(&desired, &desired).is_empty());
        let none = BTreeSet::new();
        assert!(!delta(&none, &desired).is_empty());
        assert!(!delta(&desired, &none).is_empty());
    }

    #[test]
    fn profile_file_rejects_typos() {
        assert!(matches!(
            SlimProfile::parse("p", r#"{"exept":[]}"#),
            Err(ProfileError::Parse { .. })
        ));
        assert!(matches!(
            SlimProfile::parse("p", "  "),
            Err(ProfileError::Empty { .. })
        ));
        let sp = SlimProfile::parse("p", r#"{"except":["nope"]}"#).unwrap();
        assert!(matches!(
            sp.resolve("p"),
            Err(ProfileError::UnknownCategoryInFile { .. })
        ));
        let sp = SlimProfile::parse("p", r#"{"keep":["com.example.x"]}"#).unwrap();
        assert!(matches!(
            sp.resolve("p"),
            Err(ProfileError::UnmanagedInFile { .. })
        ));
    }

    #[test]
    fn profile_file_matches_go_decoding() {
        // Arrays are not profiles: serde would read them positionally.
        for bad in ["[]", r#"["search"]"#, "3", r#""x""#] {
            assert!(
                matches!(
                    SlimProfile::parse("p", bad),
                    Err(ProfileError::Parse { .. })
                ),
                "{bad}"
            );
        }
        assert_eq!(
            SlimProfile::parse("p", "null").unwrap(),
            SlimProfile::default()
        );
        let sp = SlimProfile::parse(
            "p",
            r#"{"Except":["search"],"except":["store"],"KEEP":null} trailing"#,
        )
        .unwrap();
        assert_eq!(sp.except, vec!["store".to_string()]);
        assert!(sp.keep.is_empty());
        let sp = SlimProfile::parse("p", r#"{"except":[null,"search"],"name":null}"#).unwrap();
        assert_eq!(sp.resolve("p").unwrap().except_categories, set(&["search"]));
        let sp = SlimProfile::parse("p", r#"{"name":"ci","description":"runs"}"#).unwrap();
        assert_eq!((sp.name.as_str(), sp.description.as_str()), ("ci", "runs"));
        assert_eq!(
            SlimProfile::parse("p", r#"{"except":"search"}"#),
            Err(ProfileError::Parse {
                path: "p".into(),
                reason: "json: cannot unmarshal string into Go struct field SlimProfile.except of type []string".into()
            })
        );
        assert_eq!(
            SlimProfile::parse("p", r#"{"exept":[]}"#),
            Err(ProfileError::Parse {
                path: "p".into(),
                reason: "json: unknown field \"exept\"".into()
            })
        );
    }

    #[test]
    fn empty_profile_path_is_absent() {
        let p = build_profile(Some(Path::new("")), "search", "").unwrap();
        assert_eq!(p.except_categories, set(&["search"]));
    }

    #[test]
    fn marshal_escapes_like_go() {
        let sp = SlimProfile {
            name: "a<b>&c\u{2028}".into(),
            ..Default::default()
        };
        assert_eq!(
            sp.to_json(),
            "{\n  \"name\": \"a\\u003cb\\u003e\\u0026c\\u2028\"\n}\n"
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "its own temporary file")]
    fn profile_file_is_applied() {
        let file = std::env::temp_dir().join(format!("leansim-profile-{}", std::process::id()));
        std::fs::write(
            &file,
            r#"{"name":"ci","description":"runs","except":["search"],"keep":["com.apple.apsd"]}"#,
        )
        .unwrap();
        let loaded = build_profile(Some(&file), "", "");
        std::fs::remove_file(&file).unwrap();
        let p = loaded.unwrap();
        assert_eq!(p.except_categories, set(&["search"]));
        assert_eq!(p.keep, set(&["com.apple.apsd"]));
        assert!(matches!(
            build_profile(Some(&file), "", ""),
            Err(ProfileError::Read { .. })
        ));
    }

    #[test]
    fn build_profile_rules() {
        for (except, keep) in [("search", ""), ("", "com.apple.apsd")] {
            assert_eq!(
                build_profile(Some(Path::new("x.json")), except, keep),
                Err(ProfileError::ProfileWithFlags)
            );
        }
        assert_eq!(
            build_profile(None, "nope", ""),
            Err(ProfileError::UnknownCategory("nope".into()))
        );
        let p = build_profile(None, " search, ,store", "com.apple.apsd").unwrap();
        assert_eq!(p.except_categories, set(&["search", "store"]));
        assert_eq!(p.keep, set(&["com.apple.apsd"]));
    }

    #[test]
    fn file_names() {
        assert_eq!(profile_file_name("CI Runs!"), "ci-runs.json");
        assert_eq!(profile_file_name("  "), "profile.json");
        assert_eq!(profile_file_name("dev.json"), "dev.json");
        assert_eq!(profile_file_name("--"), "profile.json");
        assert_eq!(profile_file_name("my_app v1.2"), "my_app-v1.2.json");
        assert_eq!(profile_file_name("İOS"), "ios.json");
    }

    #[test]
    fn marshal_omits_empty_fields() {
        let sp = SlimProfile {
            name: "ci".into(),
            except: vec!["search".into()],
            ..Default::default()
        };
        assert_eq!(
            sp.to_json(),
            "{\n  \"name\": \"ci\",\n  \"except\": [\n    \"search\"\n  ]\n}\n"
        );
    }
}
