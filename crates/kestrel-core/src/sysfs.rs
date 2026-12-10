//! Small, error-contextual helpers for sysfs attributes.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub fn read(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path)
        .with_context(|| format!("read {}", path.display()))?
        .trim()
        .to_string())
}

pub fn read_i64(path: &Path) -> Result<i64> {
    let s = read(path)?;
    s.parse::<i64>()
        .with_context(|| format!("parse {:?} from {}", s, path.display()))
}

pub fn write(path: &Path, value: &str) -> Result<()> {
    fs::write(path, value).with_context(|| format!("write {:?} to {}", value, path.display()))
}

/// Write only if the current value differs (avoids needless firmware calls).
pub fn write_if_changed(path: &Path, value: &str) -> Result<()> {
    match read(path) {
        Ok(cur) if cur == value => Ok(()),
        _ => write(path, value),
    }
}

/// Find `/sys/class/hwmon/hwmonN` whose `name` equals `name`.
pub fn hwmon_by_name(name: &str) -> Option<PathBuf> {
    let dir = fs::read_dir("/sys/class/hwmon").ok()?;
    let mut hits: Vec<PathBuf> = dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| read(&p.join("name")).map(|n| n == name).unwrap_or(false))
        .collect();
    hits.sort();
    hits.into_iter().next()
}
