//! `kestrelctl shortcuts`: register Kestrel's keyboard shortcuts as GNOME
//! custom shortcuts, so they work everywhere on Wayland and appear (and can be
//! changed) in Settings → Keyboard → Custom Shortcuts.
//!
//! The Fn key is handled by the keyboard firmware and never reaches the
//! desktop, and the OMEN 16's arrows have no Fn layer: Fn+Alt+Up arrives as
//! plain Alt+Up (verified with libinput on the 16-xd0xxx), Fn+Alt+R as Alt+R.

use anyhow::{Context, Result, bail};
use std::process::Command;

const LIST_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys";
const ITEM_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const BASE: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";

pub struct Binding {
    pub id: &'static str,
    pub name: &'static str,
    /// kestrelctl arguments, or a full command when it starts with '/'.
    pub args: &'static str,
    pub accel: String,
}

pub fn defaults(up: Option<String>, down: Option<String>, reset: Option<String>) -> Vec<Binding> {
    vec![
        Binding { id: "kestrel-fan-up", name: "Kestrel: fans faster", args: "fan --osd up", accel: up.unwrap_or_else(|| "<Alt>Up".into()) },
        Binding { id: "kestrel-fan-down", name: "Kestrel: fans slower", args: "fan --osd down", accel: down.unwrap_or_else(|| "<Alt>Down".into()) },
        Binding { id: "kestrel-fan-auto", name: "Kestrel: fans back to the profile", args: "fan --osd auto", accel: reset.unwrap_or_else(|| "<Alt>r".into()) },
        // The OMEN key: hp-wmi reports it as KEY_PROG2 (XF86Launch2) on "HP WMI hotkeys".
        Binding { id: "kestrel-open", name: "Kestrel: open (OMEN key)", args: "/usr/bin/env gtk-launch io.github.kestrel", accel: "XF86Launch2".into() },
    ]
}

fn gsettings(args: &[&str]) -> Result<String> {
    let out = Command::new("gsettings").args(args).output().context("gsettings not found (GNOME only)")?;
    if !out.status.success() {
        bail!("gsettings {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The current custom-shortcut paths, e.g. ['/org/.../custom0/'].
fn current_list() -> Result<Vec<String>> {
    let raw = gsettings(&["get", LIST_SCHEMA, "custom-keybindings"])?;
    // GVariant text: "@as []" or "['/a/', '/b/']".
    Ok(raw
        .trim_start_matches("@as")
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|s| s.trim().trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

fn write_list(list: &[String]) -> Result<()> {
    let value = format!("[{}]", list.iter().map(|p| format!("'{p}'")).collect::<Vec<_>>().join(", "));
    gsettings(&["set", LIST_SCHEMA, "custom-keybindings", &value]).map(|_| ())
}

pub fn install(bindings: &[Binding]) -> Result<()> {
    let exe = std::env::current_exe().context("cannot find kestrelctl's own path")?;
    let mut list = current_list()?;
    for b in bindings {
        let path = format!("{BASE}/{}/", b.id);
        let item = format!("{ITEM_SCHEMA}:{path}");
        gsettings(&["set", &item, "name", b.name])?;
        let command = if b.args.starts_with('/') { b.args.to_string() } else { format!("{} {}", exe.display(), b.args) };
        gsettings(&["set", &item, "command", &command])?;
        gsettings(&["set", &item, "binding", &b.accel])?;
        if !list.contains(&path) {
            list.push(path);
        }
        println!("{:<28} {}", b.accel, b.name);
    }
    write_list(&list)?;
    println!("Installed. Change them any time in Settings → Keyboard → Custom Shortcuts.");
    Ok(())
}

pub fn remove() -> Result<()> {
    let list: Vec<String> = current_list()?.into_iter().filter(|p| !p.contains("/kestrel-")).collect();
    write_list(&list)?;
    println!("Kestrel shortcuts removed.");
    Ok(())
}

/// At login, once per user on GNOME: turn on the Kestrel OSD extension and add
/// the shortcuts. A marker file records that it ran, so shortcuts the user
/// later changes or removes are left alone.
pub fn first_run_setup() {
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_uppercase().contains("GNOME"));
    if !gnome {
        return;
    }
    // Enabling is idempotent and cheap; GNOME loads a newly installed
    // extension after the next log-in.
    let _ = Command::new("gnome-extensions").args(["enable", "kestrel-osd@kestrel.github.io"]).output();
    let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))
    else {
        return;
    };
    let marker = dir.join("kestrel").join("shortcuts-installed");
    if marker.exists() {
        return;
    }
    match install(&defaults(None, None, None)) {
        Ok(()) => {
            let _ = std::fs::create_dir_all(marker.parent().unwrap_or(&dir));
            let _ = std::fs::write(&marker, "1\n");
        }
        Err(e) => eprintln!("agent: shortcuts not installed: {e:#}"),
    }
}
