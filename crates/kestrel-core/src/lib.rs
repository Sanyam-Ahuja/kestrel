//! Kestrel core: hardware access, profiles and fan curves for HP OMEN /
//! Victus laptops on Linux. Uses only stock kernel interfaces plus the
//! lighting-only `omen-rgb` module; never touches thermal limits.

pub mod client;
pub mod apps;
pub mod config;
pub mod curve;
pub mod hw;
pub mod lighting;
pub mod profile;
pub mod sysfs;

/// D-Bus identity shared by the daemon and its clients.
pub const BUS_NAME: &str = "io.github.kestrel.Daemon";
pub const OBJECT_PATH: &str = "/io/github/kestrel/Daemon";
