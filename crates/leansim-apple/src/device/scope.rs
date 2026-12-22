use super::{Device, DeviceSets, files::set_path, set_name};
use crate::{Error, Result};
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

type Identity = (u64, u64);

#[derive(Debug)]
pub(super) struct Scope {
    roots: Vec<Identity>,
    builtins: [PathBuf; 2],
}

pub(super) fn identity(path: &Path) -> io::Result<Identity> {
    let m = path.metadata()?;
    if !m.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok((m.dev(), m.ino()))
}

fn required(token: &str, builtins: &[PathBuf; 2]) -> Result<Identity> {
    let path = match token {
        "" => builtins[0].as_path(),
        "testing" => builtins[1].as_path(),
        path => Path::new(path),
    };
    identity(path).map_err(|e| {
        Error::Other(format!(
            "--only-set: cannot use device set {} ({}): {e}",
            set_name(token),
            path.display()
        ))
    })
}

impl DeviceSets {
    pub fn only(names: Vec<String>) -> Result<Self> {
        Self::only_at(names, [set_path("")?, set_path("testing")?])
    }

    pub(crate) fn only_at(names: Vec<String>, builtins: [PathBuf; 2]) -> Result<Self> {
        if names.is_empty() || names.iter().any(|n| n.trim().is_empty()) {
            return Err(Error::Other(
                "--only-set requires a device set name or path".into(),
            ));
        }
        let mut tokens = Vec::new();
        let mut roots = Vec::new();
        for name in names {
            let token = if name == "default" {
                String::new()
            } else {
                name
            };
            let root = required(&token, &builtins)?;
            if !roots.contains(&root) {
                roots.push(root);
                tokens.push(token);
            }
        }
        Ok(Self {
            tokens,
            only: Some(Scope { roots, builtins }.into()),
        })
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(scope) = &self.only {
            for (token, root) in self.tokens.iter().zip(&scope.roots) {
                if required(token, &scope.builtins)? != *root {
                    return Err(Error::Other(format!(
                        "--only-set: device set {} changed",
                        set_name(token)
                    )));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_path(&self, d: &Device) -> Result<()> {
        let Some(scope) = &self.only else {
            return Ok(());
        };
        let root = crate::disk::reported_root(d)?;
        let actual = identity(root)?;
        if !self
            .tokens
            .iter()
            .zip(&scope.roots)
            .any(|(t, r)| t == d.set_token() && *r == actual)
        {
            return Err(Error::Other(format!(
                "device {} is outside --only-set",
                d.udid
            )));
        }
        Ok(())
    }

    // The launchd override store has no set component. Never enumerate an
    // excluded root, even when an entry is inaccessible.
    pub(crate) fn check_outside(&self, id: &str) -> Result<()> {
        let Some(scope) = &self.only else {
            return Ok(());
        };
        if !super::valid_udid(id) {
            return Err(Error::NoSuchDevice(id.into()));
        }
        let mut names = [
            id.to_owned(),
            id.to_ascii_uppercase(),
            id.to_ascii_lowercase(),
        ];
        names.sort_unstable();
        for root in &scope.builtins {
            match identity(root) {
                Ok(i) if scope.roots.contains(&i) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            for (index, name) in names.iter().enumerate() {
                if index > 0 && names[index - 1] == *name {
                    continue;
                }
                match root.join(name).symlink_metadata() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                    Ok(_) => {
                        return Err(Error::Other(format!(
                            "refusing to change simulator {id}: also present in {}",
                            root.display()
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Simctl, fs_writes::fixtures::Temp};
    const ID: &str = "00000000-0000-0000-0000-0000000000AB";

    #[test]
    fn existing_set_preserves_listing_errors_for_lookup_and_confirmation() {
        let root = Temp::new();
        let set = root.0.display().to_string();
        let mut sets = DeviceSets {
            tokens: vec![set.clone()],
            only: None,
        };
        for failure in ["timeout", "service", "malformed", "unavailable", "empty"] {
            let token = set.clone();
            let tool = Simctl::fake(&root.0, move |t, args| {
                assert_eq!(t, token);
                assert_eq!(args, ["list", "devices", "-j"]);
                match failure {
                    "timeout" => Err(Error::Timeout {
                        args: args.join(" "),
                        seconds: 5,
                    }),
                    "service" => Err(Error::Other(
                        "simctl list: CoreSimulator unavailable".into(),
                    )),
                    "malformed" => Ok(b"{".to_vec()),
                    "unavailable" => Ok(serde_json::json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[
                        {"udid":ID,"state":"Shutdown","isAvailable":false}
                    ]}}).to_string().into_bytes()),
                    _ => Ok(br#"{"devices":{}}"#.to_vec()),
                }
            });
            if !matches!(failure, "empty" | "unavailable") {
                assert!(sets.list(&tool).is_err());
            }
            for err in [
                sets.find(&tool, ID).unwrap_err(),
                sets.find_for_mutation(&tool, ID, &set).unwrap_err(),
            ] {
                match failure {
                    "timeout" => assert!(matches!(err, Error::Timeout { seconds: 5, .. })),
                    "service" => {
                        assert_eq!(err.to_string(), "simctl list: CoreSimulator unavailable")
                    }
                    "malformed" => assert!(err.to_string().starts_with("parse simctl list:")),
                    "unavailable" => {
                        assert_eq!(err.to_string(), format!("simulator {ID} is unavailable"))
                    }
                    _ => assert!(matches!(err, Error::NoSuchDevice(_))),
                }
            }
        }
        let missing = root.0.join("missing").display().to_string();
        sets.tokens = vec![missing.clone()];
        let tool = Simctl::fake(&root.0, |_, _| Err(Error::Other("missing set".into())));
        assert!(matches!(
            sets.find_for_mutation(&tool, ID, &missing),
            Err(Error::NoSuchDevice(_))
        ));
    }

    #[test]
    fn only_set_builtin_names_and_aliases_share_one_identity() {
        let t = Temp::new();
        t.write(&format!("default/{ID}/marker"), "");
        t.write("testing/marker", "");
        t.symlink("alias", &t.0.join("default"));
        let sets = DeviceSets::only_at(
            vec![
                "default".into(),
                t.0.join("alias").display().to_string(),
                "testing".into(),
            ],
            ["default", "testing"].map(|n| t.0.join(n)),
        )
        .unwrap();
        assert_eq!(sets.names().collect::<Vec<_>>(), ["default", "testing"]);
        assert_eq!(sets.tokens, ["", "testing"]);
        sets.validate().unwrap();
        sets.check_outside(ID).unwrap();
    }

    #[test]
    fn only_set_deduplicates_aliases_and_never_falls_back() {
        let t = Temp::new();
        let path = |name: &str| t.0.join(name).display().to_string();
        t.write("pool/marker", "");
        t.symlink("alias", &t.0.join("pool"));
        let missing = DeviceSets::only(vec![path("pool"), path("missing")]).unwrap_err();
        assert!(missing.to_string().contains("missing"));
        let sets = DeviceSets::only(vec![path("pool"), path("alias")]).unwrap();
        assert_eq!(sets.names().collect::<Vec<_>>(), [path("pool")]);
        let tool = Simctl::fake(&t.0, |_, _| {
            panic!("must not list a missing or replaced set")
        });
        t.move_aside(&t.0.join("pool"));
        assert!(sets.list(&tool).is_err());
        t.write("pool/marker", "");
        assert!(sets.list(&tool).is_err());
        assert!(sets.find_for_mutation(&tool, ID, &path("pool")).is_err());
    }

    #[test]
    fn only_set_rejects_misdirected_discovery_and_measurement() {
        let pool = Temp::new();
        let outside = Temp::new();
        let token = pool.0.display().to_string();
        let sets = DeviceSets::only_at(
            vec![token.clone()],
            [outside.0.clone(), outside.0.join("testing")],
        )
        .unwrap();
        let response=serde_json::json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{
            "udid":ID,"state":"Booted","isAvailable":true,"dataPath":outside.0.join(ID).join("data")
        }]}}).to_string().into_bytes();
        let tool = Simctl::fake(&pool.0, move |set, args| {
            assert_eq!(set, token);
            assert_eq!(args, ["list", "devices", "-j"]);
            Ok(response.clone())
        });
        for err in [
            sets.list(&tool).unwrap_err(),
            sets.check_measurement(ID, false, None, |t| tool.list_devices(t))
                .unwrap_err(),
        ] {
            assert!(err.to_string().contains("outside --only-set"));
        }
    }

    #[test]
    fn only_set_refuses_outside_collisions_by_stat_including_late_arrivals() {
        for name in ["default", "testing"] {
            let t = Temp::new();
            let pool = t.0.display().to_string();
            let outside = Temp::new();
            let sets = DeviceSets::only_at(
                vec![pool.clone()],
                ["default", "testing"].map(|n| outside.0.join(n)),
            )
            .unwrap();
            let list = |set: &str| {
                assert_eq!(set, pool);
                Ok(serde_json::json!({"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-5":[{
                    "udid":ID,"state":"Shutdown","isAvailable":true,"dataPath":format!("{set}/{ID}/data")
                }]}}).to_string().into_bytes())
            };
            sets.find_unique(ID, &pool, list).unwrap();
            let raced = sets.find_unique(ID, &pool, |set| {
                outside.write(&format!("{name}/{ID}/data/marker"), "");
                list(set)
            });
            assert!(raced.is_err());
            outside.mode(name, 0o100);
            let e = sets
                .find_unique(ID, &pool, |_| panic!("collision must not list"))
                .unwrap_err();
            outside.mode(name, 0o700);
            assert!(e.to_string().contains("also present"));
        }
    }
}
