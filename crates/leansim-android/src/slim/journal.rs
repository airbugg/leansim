use super::{CATEGORIES, Entries, catalog};
use crate::adb::Result;
use serde::Serialize;

const INVALID: &str = "invalid leansim_slim journal in guest settings, refusing to guess";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Applying,
    Applied,
    Restoring,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applying => "applying",
            Self::Applied => "applied",
            Self::Restoring => "restoring",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Journal {
    pub state: Phase,
    pub originals: Entries,
}

pub(super) fn check_size(value: &str) -> Result<()> {
    if !value.is_ascii() || value.len() > 32768 {
        return Err("leansim_slim journal must fit in 32768 ASCII bytes");
    }
    Ok(())
}

pub(super) fn parse(value: &str) -> Result<Option<Journal>> {
    if value == "null" {
        return Ok(None);
    }
    check_size(value)?;
    let (state, entries) = value
        .strip_prefix("v2:")
        .and_then(|s| s.split_once(':'))
        .ok_or(INVALID)?;
    let state = match state {
        "applying" => Phase::Applying,
        "applied" => Phase::Applied,
        "restoring" => Phase::Restoring,
        _ => return Err(INVALID),
    };
    let mut originals = Entries::new();
    for entry in entries.split(',') {
        let (name, original) = entry.split_once('=').ok_or(INVALID)?;
        let name = catalog::checked(CATEGORIES, name).ok_or(INVALID)?;
        let original = match original {
            "0" => 0,
            "1" => 1,
            _ => return Err(INVALID),
        };
        if originals.insert(name, original).is_some() {
            return Err(INVALID);
        }
    }
    Ok(Some(Journal { state, originals }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unset_or_complete_v2_records() {
        assert!(parse("null").unwrap().is_none());
        for bad in [
            "",
            "null ",
            "v1:applied:com.android.music=1",
            "v2:unknown:com.android.music=0",
            "v2:applied:",
            "v2:applied:com.android.music=0,",
            "v2:applied:com.android.music=0,com.android.music=1",
            "v2:applying:com.android.music=3",
            "v2:restoring:com.android.music=01",
            "v2:restoring:com.android.music=1\n",
            "v2:applied:com.android.music;echo=0",
            "v2:applied:com.android.sdksandbox=1",
            "v2:applied:unknown.package=1",
        ] {
            assert_eq!(parse(bad).unwrap_err(), INVALID);
        }
        let value = "v2:restoring:com.android.music=1,com.android.chrome=0";
        let j = parse(value).unwrap().unwrap();
        assert_eq!(j.state, Phase::Restoring);
        assert_eq!(j.originals["com.android.music"], 1);
        assert_eq!(j.originals["com.android.chrome"], 0);
    }

    #[test]
    fn settings_limit() {
        assert!(check_size(&"x".repeat(32768)).is_ok());
        assert!(check_size(&"x".repeat(32769)).is_err());
        assert!(check_size("é").is_err());
    }
}
