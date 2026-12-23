//! Features: the daemons behind one testable capability, checked by `doctor`.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::catalog::{Feature, catalog};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorOutput {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub udid: String,
    pub ok: bool,
    pub features: Vec<FeatureStatus>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FeatureStatus {
    pub id: String,
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
}

/// Maps IDs to features, failing on the first unknown one so a typo in
/// `--requires` fails loudly.
pub fn resolve_features(ids: &[String]) -> Result<Vec<&'static Feature>, String> {
    ids.iter()
        .map(|id| {
            catalog()
                .feature(id)
                .ok_or_else(|| format!("unknown feature \"{id}\" (see `leansim doctor --list`)"))
        })
        .collect()
}

/// Which of each feature's daemons are disabled. OK only when none are.
pub fn diagnose_features(features: &[&Feature], disabled: &BTreeSet<String>) -> DoctorOutput {
    let features: Vec<FeatureStatus> = features
        .iter()
        .map(|f| {
            let down: Vec<String> = f
                .labels
                .iter()
                .filter(|l| disabled.contains(*l))
                .cloned()
                .collect();
            FeatureStatus {
                id: f.id.clone(),
                name: f.name.clone(),
                ok: down.is_empty(),
                disabled: down,
            }
        })
        .collect();
    DoctorOutput {
        udid: String::new(),
        ok: features.iter().all(|f| f.ok),
        features,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_features_resolve() {
        let known = &catalog().features[0].id;
        let found = resolve_features(std::slice::from_ref(known)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(&found[0].id, known);
        assert!(
            resolve_features(&["nope".into()])
                .unwrap_err()
                .contains("nope")
        );
    }

    #[test]
    fn broken_feature_lists_its_disabled_daemons() {
        let f = catalog().features.first().unwrap();
        let disabled: BTreeSet<String> = [f.labels[0].clone()].into();
        let out = diagnose_features(&[f], &disabled);
        assert!(!out.ok);
        assert_eq!(out.features[0].disabled, vec![f.labels[0].clone()]);
        assert!(diagnose_features(&[f], &BTreeSet::new()).ok);
    }
}
