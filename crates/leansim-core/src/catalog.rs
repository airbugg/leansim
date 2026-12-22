//! The service catalog, generated from upstream simslim by `tools/gen-catalog`
//! and embedded at compile time. Regenerate with `tools/gen-catalog/gen.sh`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Labels that deadlock or wedge a simulator when disabled. They must never be
/// managed; `catalog_tests` asserts none is in a category. Mirrors simslim's
/// `forbiddenLabels`.
pub const FORBIDDEN_LABELS: &[&str] = &[
    "com.apple.nanoregistryd",
    "com.apple.nanoregistrylaunchd",
    "com.apple.nanoprefsyncd.2",
    "com.apple.nanotimekitcompaniond",
    "com.apple.nanobackupd",
    "com.apple.sleepd",
    "com.apple.appprotectiond",
    "com.apple.ManagedSettingsAgent",
    "com.apple.managedconfiguration.profiled",
    "com.apple.mobiletimerd",
    "com.apple.routined",
    "com.apple.biomed",
    "com.apple.biomesyncd",
    "com.apple.dmd",
    "com.apple.donotdisturbd",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Category {
    pub id: String,
    pub name: String,
    pub description: String,
    pub downside: String,
    #[serde(rename = "approxMemoryMB")]
    pub approx_memory_mb: u32,
    pub labels: Vec<String>,
    pub service_descriptions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_enabled: Vec<AlwaysEnabledService>,
}

/// Shown with a category for transparency, never part of a slim profile. It is
/// managed only so legacy state that disabled it can be repaired to enabled.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AlwaysEnabledService {
    pub label: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Feature {
    pub id: String,
    pub name: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Catalog {
    /// The simslim version the catalog was generated from.
    pub upstream: String,
    pub categories: Vec<Category>,
    pub features: Vec<Feature>,
    #[serde(skip)]
    slimmable: BTreeSet<String>,
    #[serde(skip)]
    managed: BTreeSet<String>,
}

impl Catalog {
    fn index(mut self) -> Self {
        self.slimmable = self
            .categories
            .iter()
            .flat_map(|c| c.labels.iter().cloned())
            .collect();
        self.managed = self.slimmable.clone();
        self.managed.extend(
            self.categories
                .iter()
                .flat_map(|c| c.always_enabled.iter().map(|s| s.label.clone())),
        );
        self
    }

    pub fn category(&self, id: &str) -> Option<&Category> {
        self.categories.iter().find(|c| c.id == id)
    }

    pub fn feature(&self, id: &str) -> Option<&Feature> {
        self.features.iter().find(|f| f.id == id)
    }

    /// Every label some category may disable.
    pub fn slimmable(&self) -> &BTreeSet<String> {
        &self.slimmable
    }

    /// The complete mutation allowlist: slimmable labels plus always-enabled
    /// compatibility services. Nothing outside it is ever touched.
    pub fn managed(&self) -> &BTreeSet<String> {
        &self.managed
    }
}

const CATALOG_JSON: &str = include_str!("../data/catalog.json");

/// The embedded catalog, parsed once.
pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str::<Catalog>(CATALOG_JSON)
            .expect("embedded catalog.json is valid")
            .index()
    })
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn managed_excludes_forbidden() {
        let managed = catalog().managed();
        for label in FORBIDDEN_LABELS {
            assert!(
                !managed.contains(*label),
                "forbidden daemon {label} is managed"
            );
        }
    }

    #[test]
    fn every_category_has_a_positive_memory_estimate_and_labels() {
        for c in &catalog().categories {
            assert!(c.approx_memory_mb > 0, "{}", c.id);
            assert!(!c.labels.is_empty(), "{}", c.id);
        }
    }

    #[test]
    fn every_feature_label_is_managed() {
        let managed = catalog().managed();
        for f in &catalog().features {
            for l in &f.labels {
                assert!(
                    managed.contains(l),
                    "feature {} label {l} is not managed",
                    f.id
                );
            }
        }
    }

    #[test]
    fn always_enabled_is_never_slimmable() {
        let c = catalog();
        for cat in &c.categories {
            for s in &cat.always_enabled {
                assert!(!c.slimmable().contains(&s.label), "{} is both", s.label);
            }
        }
    }
}
