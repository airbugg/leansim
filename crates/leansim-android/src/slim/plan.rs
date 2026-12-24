use super::{CATEGORIES, Entries, Journal, Name, Packages, Phase, SlimOptions, catalog};
use crate::adb::Result;
use std::collections::BTreeSet;

pub(super) fn desired(options: &SlimOptions) -> Result<BTreeSet<Name>> {
    for name in &options.except {
        if !CATEGORIES.iter().any(|c| c.name == name.as_str()) {
            return Err("unknown --except category, see 'leansim android categories'");
        }
    }
    for name in &options.keep {
        if catalog::checked(CATEGORIES, name).is_none() {
            return Err("unknown --keep package, see 'leansim android categories'");
        }
    }
    let mut selected = BTreeSet::new();
    for c in CATEGORIES {
        if (c.default || options.aggressive) && !options.except.iter().any(|s| s == c.name) {
            for &name in c.packages {
                if !options.keep.iter().any(|s| s == name) {
                    selected.insert(name);
                }
            }
        }
    }
    Ok(selected)
}

// The manifest can disable a package even at override 0. A later on may
// disable a re-enabled package again, but must preserve its first original.
pub(super) fn on(
    selected: &BTreeSet<Name>,
    installed: &Packages,
    mut originals: Entries,
) -> (Journal, Entries) {
    let mut changes = Entries::new();
    for &name in selected {
        if let Some(p) = installed.get(name)
            && p.enabled
            && p.user_override <= 1
        {
            originals.entry(name).or_insert(p.user_override);
            changes.insert(name, 3);
        }
    }
    let journal = Journal {
        state: Phase::Applying,
        originals,
    };
    (journal, changes)
}

pub(super) fn off(installed: &Packages, mut journal: Journal) -> (Journal, Entries) {
    journal.state = Phase::Restoring;
    let mut changes = Entries::new();
    for (&name, &original) in &journal.originals {
        if super::disabled_user(installed, name) {
            changes.insert(name, original);
        }
    }
    (journal, changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slim::Package;

    #[test]
    fn selection_and_originals_across_runs() {
        let mut options = SlimOptions::default();
        let defaults = desired(&options).unwrap();
        assert!(!defaults.contains("com.android.chrome"));
        assert!(defaults.contains("com.android.music"));
        options.except.push("media-apps".into());
        options.keep.push("com.android.printspooler".into());
        options.aggressive = true;
        let selected = desired(&options).unwrap();
        assert!(!selected.contains("com.android.music"));
        assert!(!selected.contains("com.android.printspooler"));
        assert!(selected.contains("com.android.chrome"));

        let package = |enabled, user_override| Package {
            enabled,
            user_override,
        };
        let installed = Packages::from([
            ("com.android.chrome", package(true, 1)),
            ("com.android.bips", package(true, 0)),
            ("com.android.music", package(true, 0)),
            ("com.android.printspooler", package(true, 0)),
            ("com.android.dialer", package(false, 0)),
            ("com.android.contacts", package(false, 3)),
            ("com.android.mms", package(true, 4)),
        ]);
        let old = Entries::from([("com.android.bips", 1)]);
        let (journal, changes) = on(&selected, &installed, old);
        assert_eq!(journal.originals.len(), 2);
        assert_eq!(journal.originals["com.android.bips"], 1);
        assert_eq!(journal.originals["com.android.chrome"], 1);
        assert_eq!(changes.len(), 2);
        assert!(!changes.contains_key("com.android.stk"));
        options.except.push("typo".into());
        assert!(desired(&options).is_err());
    }
}
