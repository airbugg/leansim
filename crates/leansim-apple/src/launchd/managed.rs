use crate::{Error, Result};
use leansim_core::catalog;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ManagedLabel(&'static str);

impl ManagedLabel {
    pub(super) fn name(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for ManagedLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

pub(crate) fn managed<'a>(
    names: impl IntoIterator<Item = &'a String>,
) -> Result<Vec<ManagedLabel>> {
    names
        .into_iter()
        .map(|name| {
            catalog()
                .managed()
                .get(name)
                .map(|s| ManagedLabel(s))
                .ok_or_else(|| Error::Other(format!("unmanaged launchd label {name:?}")))
        })
        .collect()
}
