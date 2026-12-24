//! The Apple simulator backend. Runs only Xcode's `simctl` (and `launchctl` inside a
//! simulator through it), and writes only where `fs_writes` allows; see SECURITY.md.
// clippy.toml bans file writes outside fs_writes; test fixtures may write freely.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod build;
pub mod device;
pub mod disk;
pub mod error;
pub mod fs_writes;
pub mod launchd;
pub mod manage;
pub mod measure;
pub mod simctl;
pub mod watch;

pub use device::{Device, DeviceSets};
pub use error::{Error, Result};
pub use simctl::Simctl;
pub mod queue;
