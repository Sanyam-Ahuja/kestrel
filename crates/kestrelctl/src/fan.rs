//! `kestrelctl fan`: step both fans together from a keyboard shortcut, hand
//! them back to the profile, and show where they are in an on-screen pop-up.
//!
//! The daemon owns fan control. This only calls `SetManualFans`, so the
//! emergency temperature limits still force full speed in manual mode.

use anyhow::{Result, bail};
use kestrel_core::client::DaemonProxy;
use serde_json::Value;
use std::collections::HashMap;
use zbus::zvariant::Value as ZValue;

/// One press of up/down moves both fans by this much (percent).
const STEP: f64 = 10.0;

pub enum FanCmd {
    Up,
    Down,
    Auto,
    Set(f64),
    Show,
    FullToggle,
}

pub async fn run(d: &DaemonProxy<'_>, cmd: FanCmd, osd: bool) -> Result<()> {
    let s: Value = serde_json::from_str(&d.status().await?)?;
    let manual = manual_pct(&s);
    let shown = match cmd {
        FanCmd::Up | FanCmd::Down => {
            // Linked: both fans move as one. Start from the manual setting, or
            // from where the curves have the fans now, snapped to the 10 % grid.
            let base = manual.unwrap_or_else(|| current_pct(&s));
            let next = match cmd {
                FanCmd::Up => (base / STEP).floor() * STEP + STEP,
                _ => (base / STEP).ceil() * STEP - STEP,
            }
            .clamp(0.0, 100.0);
            d.set_manual_fans(true, next, next).await?;
            Some(next)
        }
        FanCmd::Set(p) => {
            if !p.is_finite() || !(0.0..=100.0).contains(&p) {
                bail!("fan speed is a percentage from 0 to 100");
            }
            d.set_manual_fans(true, p, p).await?;
            Some(p)
        }
        FanCmd::Auto => {
            d.set_manual_fans(false, 0.0, 0.0).await?;
            None
        }
        FanCmd::Show => manual,
        FanCmd::FullToggle => {
            // Full speed on, or (if already full) back to the mode's curves.
            if manual.is_some_and(|m| m >= 100.0) {
                d.set_manual_fans(false, 0.0, 0.0).await?;
                None
            } else {
                d.set_manual_fans(true, 100.0, 100.0).await?;
                Some(100.0)
            }
        }
    };

    let (summary, body) = describe(&s, shown);
    println!("{summary} — {body}");
    if osd {
        // A pop-up is a nicety: never fail the key press because of it.
        // GNOME's own volume-style overlay first (needs the Kestrel OSD
        // extension), else a notification.
        let level = shown.unwrap_or_else(|| current_pct(&s)) / 100.0;
        let label = match shown {
            Some(p) if p >= 100.0 => "Fans full speed".to_string(),
            Some(p) => format!("Fans {p:.0}%"),
            None => "Fans automatic".to_string(),
        };
        if osd_overlay(&label, level).await.is_err() {
            if let Err(e) = popup(&summary, &body, level * 100.0).await {
                eprintln!("pop-up not shown: {e:#}");
            }
        }
    }
    Ok(())
}

/// The manual speed both fans are held at, if manual control is on.
fn manual_pct(s: &Value) -> Option<f64> {
    let m = s["manual_fans"].as_array()?;
    let v: Vec<f64> = m.iter().filter_map(Value::as_f64).collect();
    v.iter().copied().reduce(f64::max)
}

/// Where the fans are right now (the faster of the two), in percent.
fn current_pct(s: &Value) -> f64 {
    s["fan_duty"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).fold(0.0, f64::max))
        .unwrap_or(0.0)
}

fn describe(s: &Value, manual: Option<f64>) -> (String, String) {
    let summary = match manual {
        Some(p) => format!("Fans {p:.0}% · manual"),
        None => format!("Fans automatic · {}", s["active"].as_str().unwrap_or("profile")),
    };
    let temp = |v: &Value| v.as_f64().map(|t| format!("{t:.0} °C")).unwrap_or_else(|| "asleep".into());
    let rpm = s["fan_rpm"].as_array().cloned().unwrap_or_default();
    let r = |i: usize| rpm.get(i).and_then(Value::as_f64).map(|x| format!("{x:.0} RPM")).unwrap_or_else(|| "-".into());
    let mut body = format!("CPU {} · {}   GPU {} · {}", temp(&s["cpu_c"]), r(0), temp(&s["gpu"]["temp_c"]), r(1));
    if manual.is_some() {
        body += "\nFn+Alt+R returns to the profile. Emergency limits still apply.";
    }
    (summary, body)
}

/// GNOME's on-screen display (the volume pop-up), through the Kestrel OSD
/// extension, which is the only way GNOME lets a non-shell program use it.
async fn osd_overlay(label: &str, level: f64) -> Result<()> {
    show_osd("kestrel-fan-symbolic", label, level).await
}

/// Show a pop-up in GNOME's on-screen display: `level` 0..1 draws the bar,
/// a negative level hides it. Used by every Kestrel shortcut.
pub async fn show_osd(icon: &str, label: &str, level: f64) -> Result<()> {
    let conn = zbus::Connection::session().await?;
    conn.call_method(
        Some("io.github.kestrel.Osd"),
        "/io/github/kestrel/Osd",
        Some("io.github.kestrel.Osd"),
        "Show",
        &(icon, label, if level < 0.0 { -1.0 } else { level.min(1.0) }),
    )
    .await?;
    Ok(())
}

/// A desktop notification that replaces the previous one instead of stacking.
/// GNOME shows it as a banner at the top centre; KDE also draws the bar.
async fn popup(summary: &str, body: &str, percent: f64) -> Result<()> {
    let conn = zbus::Connection::session().await?;
    let id_file = std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::Path::new(&d).join("kestrel-fan-osd"));
    let replaces: u32 = id_file
        .as_ref()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let mut hints: HashMap<&str, ZValue<'_>> = HashMap::new();
    hints.insert("urgency", ZValue::U8(0));
    hints.insert("transient", ZValue::Bool(true));
    hints.insert("category", ZValue::from("device"));
    hints.insert("value", ZValue::I32(percent.round() as i32));
    hints.insert("x-canonical-private-synchronous", ZValue::from("kestrel-fan"));
    let reply = conn
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &("Kestrel", replaces, "sensors-fan-symbolic", summary, body, Vec::<&str>::new(), hints, 2000i32),
        )
        .await?;
    let id: u32 = reply.body().deserialize()?;
    if let Some(f) = id_file {
        let _ = std::fs::write(f, id.to_string());
    }
    Ok(())
}
