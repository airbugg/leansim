//! Backend-neutral slimming logic. No I/O beyond reading a profile file, no
//! unsafe code: the service catalog, profile resolution, the delta between a
//! device's state and its profile, and feature diagnosis.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod features;
pub mod profile;

pub use catalog::{AlwaysEnabledService, Catalog, Category, Feature, catalog};
pub use features::{DoctorOutput, FeatureStatus, diagnose_features, resolve_features};
pub use profile::{
    Delta, Platform, Profile, ProfileError, SlimProfile, build_profile, delta, load_slim_profile,
    profile_file_name, split_list,
};
