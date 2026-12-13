//! Persistent daemon settings (`/etc/kestrel/settings.toml`).

use crate::profile::{self, Lighting, Profile};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CONFIG_PATH: &str = "/etc/kestrel/settings.toml";
/// Highest emergency (force 100 % fans) temperatures a user may configure.
pub const MAX_EMERGENCY_CPU_C: u8 = 95;
pub const MAX_EMERGENCY_GPU_C: u8 = 90;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Switch profiles automatically when the power source changes.
    pub auto_switch: bool,
    pub ac_profile: String,
    pub battery_profile: String,
    /// Seconds on battery before switching to the battery profile.
    pub battery_delay_s: u64,
    /// The three profiles GNOME's power menu shows on AC, mapped to its
    /// [power-saver, balanced, performance] buttons.
    pub ac_slots: [String; 3],
    /// Same, while on battery.
    pub battery_slots: [String; 3],
    /// Profile chosen by hand; cleared on the next power-source change.
    pub manual: Option<String>,
    /// Hard safety limits: at or above these, fans go to 100 % no matter
    /// what the curve says.
    pub emergency_cpu_c: u8,
    pub emergency_gpu_c: u8,
    /// Below this battery percentage custom battery power limits are
    /// dropped back to the firmware default.
    pub pl_min_battery_percent: u8,
    /// Manual fan speed (keyboard shortcuts, Fans tab) is a minimum: the
    /// mode's curve can still raise the fans when a chip heats up. Off means
    /// the fans hold exactly the manual speed until an emergency limit.
    pub manual_fans_floor: bool,
    /// Notify when an app wakes the NVIDIA GPU in a mode that keeps it asleep.
    pub gpu_watch: bool,
    /// App keys allowed to use the NVIDIA GPU without a notification.
    pub gpu_allowed: Vec<String>,
    /// App keys Kestrel configured to run on the iGPU.
    pub gpu_igpu_apps: Vec<String>,
    pub lighting: Lighting,
    /// User profiles and edited copies of built-ins (same id overrides).
    pub profiles: Vec<Profile>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto_switch: true,
            ac_profile: "balanced".into(),
            battery_profile: "media".into(),
            battery_delay_s: 60,
            ac_slots: ["quiet".into(), "balanced".into(), "turbo".into()],
            battery_slots: ["reader".into(), "media".into(), "battery".into()],
            manual: None,
            emergency_cpu_c: 92,
            emergency_gpu_c: 85,
            pl_min_battery_percent: 20,
            manual_fans_floor: true,
            gpu_watch: true,
            gpu_allowed: vec![],
            gpu_igpu_apps: vec![],
            lighting: Lighting::default(),
            profiles: vec![],
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Result<Settings> {
        let mut s: Settings = match std::fs::read_to_string(path) {
            Ok(txt) => match toml::from_str(&txt) {
                Ok(s) => s,
                Err(e) => {
                    // Keep the broken file for the user instead of silently
                    // overwriting it on the next save.
                    let _ = std::fs::copy(path, path.with_extension("toml.bad"));
                    return Err(e).with_context(|| format!("parse {} (copy kept as .toml.bad)", path.display()));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        s.sanitize();
        Ok(s)
    }

    /// Normalise and validate everything that came from disk or a client:
    /// invalid profiles are dropped, dangling references reset, limits clamped.
    pub fn sanitize(&mut self) {
        for p in &mut self.profiles {
            p.fans.cpu.normalize();
            p.fans.gpu.normalize();
            p.fans.cpu_assist.normalize();
            p.fans.gpu_assist.normalize();
        }
        self.profiles.retain(|p| match p.validate() {
            Ok(()) => true,
            Err(e) => {
                log::warn!("dropping invalid profile {:?}: {e}", p.id);
                false
            }
        });
        self.emergency_cpu_c = self.emergency_cpu_c.clamp(70, MAX_EMERGENCY_CPU_C);
        self.emergency_gpu_c = self.emergency_gpu_c.clamp(65, MAX_EMERGENCY_GPU_C);
        self.pl_min_battery_percent = self.pl_min_battery_percent.min(100);
        let fix = |id: &mut String, fallback: &str, all: &Settings| {
            if all.profile(id).is_none() {
                *id = fallback.to_string();
            }
        };
        let snapshot = self.clone();
        fix(&mut self.ac_profile, "balanced", &snapshot);
        fix(&mut self.battery_profile, "media", &snapshot);
        for (slot, fb) in self.ac_slots.iter_mut().zip(["quiet", "balanced", "turbo"]) {
            fix(slot, fb, &snapshot);
        }
        for (slot, fb) in self.battery_slots.iter_mut().zip(["reader", "media", "battery"]) {
            fix(slot, fb, &snapshot);
        }
        if let Some(m) = &self.manual {
            if snapshot.profile(m).is_none() {
                self.manual = None;
            }
        }
    }

    /// Atomic save: write to a temp file, then rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(toml::to_string_pretty(self)?.as_bytes())?;
            f.sync_all()?; // durable before the rename replaces the old file
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Built-ins overlaid with user edits, then user-only profiles.
    pub fn all_profiles(&self) -> Vec<Profile> {
        let mut out: Vec<Profile> = profile::builtins()
            .into_iter()
            .map(|b| self.profiles.iter().find(|p| p.id == b.id).cloned().unwrap_or(b))
            .collect();
        for p in &self.profiles {
            if !out.iter().any(|o| o.id == p.id) {
                out.push(p.clone());
            }
        }
        out
    }

    pub fn slots(&self, on_ac: bool) -> &[String; 3] {
        if on_ac { &self.ac_slots } else { &self.battery_slots }
    }

    pub fn profile(&self, id: &str) -> Option<Profile> {
        self.all_profiles().into_iter().find(|p| p.id == id)
    }

    pub fn upsert(&mut self, p: Profile) {
        match self.profiles.iter_mut().find(|o| o.id == p.id) {
            Some(o) => *o = p,
            None => self.profiles.push(p),
        }
    }

    /// Remove a user profile, or reset an edited built-in to its default.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        before != self.profiles.len()
    }
}
