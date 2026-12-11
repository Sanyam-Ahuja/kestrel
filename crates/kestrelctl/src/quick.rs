//! Keyboard-shortcut actions besides the fans: cycle power modes and step the
//! keyboard backlight, each with GNOME's volume-style pop-up.

use crate::fan::show_osd;
use anyhow::{Context, Result, bail};
use kestrel_core::client::DaemonProxy;
use kestrel_core::profile::Lighting;
use serde_json::Value;

/// Icons GNOME's power menu uses for its three slots.
const SLOT_ICONS: [&str; 3] =
    ["power-profile-power-saver-symbolic", "power-profile-balanced-symbolic", "power-profile-performance-symbolic"];

/// Switch to the next (or previous) of the three modes for the current power
/// source, the same three GNOME's power menu shows.
pub async fn cycle_mode(d: &DaemonProxy<'_>, forward: bool, osd: bool) -> Result<()> {
    let s: Value = serde_json::from_str(&d.status().await?)?;
    let slots: Vec<String> = s["slots"]
        .as_array()
        .context("daemon sent no mode slots")?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    if slots.is_empty() {
        bail!("no modes configured");
    }
    let active = s["active"].as_str().unwrap_or("");
    let n = slots.len();
    let next = match slots.iter().position(|id| id == active) {
        Some(i) if forward => (i + 1) % n,
        Some(i) => (i + n - 1) % n,
        None => 0, // a mode outside the three: start at the first
    };
    let id = &slots[next];
    d.set_profile(id).await?;
    let profiles: Vec<Value> = serde_json::from_str(&d.profiles().await?)?;
    let name = profiles
        .iter()
        .find(|p| p["id"].as_str() == Some(id))
        .and_then(|p| p["name"].as_str())
        .unwrap_or(id)
        .to_string();
    println!("Mode: {name}");
    if osd {
        let _ = show_osd(SLOT_ICONS[next.min(2)], &name, -1.0).await;
    }
    Ok(())
}

/// Keyboard backlight levels the shortcut steps through, like a laptop's own
/// backlight key: off, then four levels.
const LEVELS: [u8; 5] = [0, 25, 50, 75, 100];

pub enum Kbd {
    Cycle,
    Up,
    Down,
    Toggle,
}

pub async fn keyboard(d: &DaemonProxy<'_>, cmd: Kbd, osd: bool) -> Result<()> {
    let s: Value = serde_json::from_str(&d.settings().await?)?;
    let mut l: Lighting = serde_json::from_value(s["lighting"].clone())?;
    let now = if l.on { l.brightness } else { 0 };
    let idx = LEVELS.iter().position(|&v| v >= now).unwrap_or(LEVELS.len() - 1);
    let target = match cmd {
        Kbd::Cycle => LEVELS[(idx + 1) % LEVELS.len()],
        Kbd::Up => LEVELS[(idx + 1).min(LEVELS.len() - 1)],
        Kbd::Down => LEVELS[idx.saturating_sub(1)],
        Kbd::Toggle => {
            if now > 0 {
                0
            } else {
                l.brightness.max(25)
            }
        }
    };
    if target == 0 {
        l.on = false;
    } else {
        l.on = true;
        l.brightness = target;
    }
    d.set_lighting(&serde_json::to_string(&l)?).await?;
    let label = if target == 0 { "Keyboard light off".to_string() } else { format!("Keyboard light {target}%") };
    println!("{label}");
    if osd {
        let _ = show_osd("keyboard-brightness-symbolic", &label, f64::from(target) / 100.0).await;
    }
    Ok(())
}
