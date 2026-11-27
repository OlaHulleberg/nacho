//! Canonical WIT definitions for the Nacho microkernel plugin ABI.

/// Raw contents of the canonical `nacho:kernel@0.1.0` WIT contract.
pub const PLUGIN_WIT: &str = include_str!("../wit/plugin.wit");

/// Absolute path to the WIT directory at compile time (useful for build scripts/macros).
pub const WIT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/wit");
