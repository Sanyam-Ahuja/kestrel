//! Per-app GPU choices for the GPU watchdog.
//!
//! An app is identified by a key:
//!   `flatpak:<app id>`   - Flatpak app
//!   `desktop:<desktop id>` - app launched from a .desktop file
//!   `exe:<path>`         - anything else (terminal tools, scripts)
//!
//! "Keep on iGPU" hides the NVIDIA GL/EGL/Vulkan/CUDA drivers from the app on
//! its next launch: a Flatpak override, or a per-user copy of the app's
//! launcher with the environment prepended to Exec. Runs as the user.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment that keeps a process off the NVIDIA GPU.
pub const IGPU_ENV: [(&str, &str); 6] = [
    ("VK_LOADER_DRIVERS_DISABLE", "*nvidia*"),
    ("__EGL_VENDOR_LIBRARY_FILENAMES", "/usr/share/glvnd/egl_vendor.d/50_mesa.json"),
    ("__GLX_VENDOR_LIBRARY_NAME", "mesa"),
    ("__NV_PRIME_RENDER_OFFLOAD", "0"),
    ("CUDA_VISIBLE_DEVICES", ""),
    ("GSK_RENDERER", "ngl"),
];

const MARKER: &str = "X-Kestrel-iGPU=true";

/// Identify the app a process belongs to from its systemd scope, falling
/// back to its executable. Needs read access to /proc/<pid> (root).
pub fn key_for_pid(pid: i32) -> Option<String> {
    let cg = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let unit = cg.lines().last()?.rsplit('/').next()?.to_string();
    if let Some(k) = key_from_unit(&unit) {
        return Some(k);
    }
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(format!("exe:{}", exe.display()))
}

/// `app-flatpak-<id>-<n>.scope` → flatpak:<id>;
/// `app-<launcher>-<id>-<n>.scope` / `app-<launcher>-<id>@<x>.service` → desktop:<id>.
pub fn key_from_unit(unit: &str) -> Option<String> {
    let base = unit.strip_suffix(".scope").or_else(|| unit.strip_suffix(".service"))?;
    let base = base.split('@').next()?;
    let rest = base.strip_prefix("app-")?;
    // D-Bus activated: app-dbus\x2d<bus name>\x2d<app id>@<n>.service
    if let Some(r) = rest.strip_prefix("dbus\\x2d") {
        let (_, id) = r.split_once("\\x2d")?;
        let id = id.replace("\\x2d", "-");
        return (!id.is_empty()).then(|| format!("desktop:{id}"));
    }
    let (launcher, rest) = rest.split_once('-')?;
    // Drop a trailing "-<number>" instance suffix.
    let id = match rest.rsplit_once('-') {
        Some((head, tail)) if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty() => head,
        _ => rest,
    };
    let id = id.replace("\\x2d", "-");
    if id.is_empty() {
        return None;
    }
    Some(if launcher == "flatpak" { format!("flatpak:{id}") } else { format!("desktop:{id}") })
}

fn data_dirs() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(h) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".local/share"))) {
        v.push(h);
    }
    let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    v.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    for extra in ["/var/lib/flatpak/exports/share", "/usr/local/share", "/usr/share"] {
        let p = PathBuf::from(extra);
        if !v.contains(&p) {
            v.push(p);
        }
    }
    if let Some(h) = home() {
        let p = h.join(".local/share/flatpak/exports/share");
        if !v.contains(&p) {
            v.push(p);
        }
    }
    v
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn user_apps_dir() -> Result<PathBuf> {
    Ok(home().context("no HOME")?.join(".local/share/applications"))
}

/// The installed .desktop file for an id, skipping our own override copy.
fn find_desktop(id: &str) -> Option<PathBuf> {
    let file = format!("{id}.desktop");
    data_dirs()
        .into_iter()
        .map(|d| d.join("applications").join(&file))
        .find(|p| p.is_file() && !std::fs::read_to_string(p).map(|s| s.contains(MARKER)).unwrap_or(false))
}

fn desktop_name(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    for l in s.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
        } else if in_entry {
            if let Some(n) = l.strip_prefix("Name=") {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// Friendly name for a key (desktop Name=, else the id / file name).
pub fn display_name(key: &str) -> String {
    match key.split_once(':') {
        Some(("flatpak" | "desktop", id)) => find_desktop(id).and_then(|p| desktop_name(&p)).unwrap_or_else(|| id.to_string()),
        Some(("exe", path)) => Path::new(path).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| path.into()),
        _ => key.to_string(),
    }
}

/// Can "Keep on iGPU" be applied automatically to this app?
pub fn can_force_igpu(key: &str) -> bool {
    match key.split_once(':') {
        Some(("flatpak", _)) => true,
        Some(("desktop", id)) => find_desktop(id).is_some(),
        _ => false,
    }
}

fn shell_quote(v: &str) -> String {
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:".contains(c)) {
        v.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$"))
    }
}

/// Make the app start on the iGPU from its next launch.
pub fn force_igpu(key: &str) -> Result<()> {
    match key.split_once(':') {
        Some(("flatpak", id)) => {
            let mut cmd = Command::new("flatpak");
            cmd.args(["override", "--user"]);
            for (k, v) in IGPU_ENV {
                cmd.arg(format!("--env={k}={v}"));
            }
            let st = cmd.arg(id).status().context("running flatpak override")?;
            if !st.success() {
                bail!("flatpak override failed");
            }
            Ok(())
        }
        Some(("desktop", id)) => {
            let src = find_desktop(id).with_context(|| format!("no launcher found for {id}"))?;
            let dst = user_apps_dir()?.join(format!("{id}.desktop"));
            if dst.exists() && !std::fs::read_to_string(&dst)?.contains(MARKER) {
                bail!("you already have a customised launcher at {}", dst.display());
            }
            let env: String = IGPU_ENV.iter().map(|(k, v)| format!("{k}={} ", shell_quote(v))).collect();
            let mut out = String::new();
            let mut marked = false;
            for line in std::fs::read_to_string(&src)?.lines() {
                if let Some(exec) = line.strip_prefix("Exec=") {
                    out += &format!("Exec=env {env}{exec}\n");
                } else {
                    out += line;
                    out.push('\n');
                }
                if !marked && line.trim() == "[Desktop Entry]" {
                    out += MARKER;
                    out.push('\n');
                    marked = true;
                }
            }
            if let Some(dir) = dst.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&dst, out)?;
            let _ = Command::new("update-desktop-database").arg(user_apps_dir()?).status();
            Ok(())
        }
        _ => bail!("this program isn't started from an app launcher, so Kestrel can't move it automatically"),
    }
}

/// Undo `force_igpu`.
pub fn unforce_igpu(key: &str) -> Result<()> {
    match key.split_once(':') {
        Some(("flatpak", id)) => {
            let mut cmd = Command::new("flatpak");
            cmd.args(["override", "--user"]);
            for (k, _) in IGPU_ENV {
                cmd.arg(format!("--unset-env={k}"));
            }
            cmd.arg(id).status().context("running flatpak override")?;
            Ok(())
        }
        Some(("desktop", id)) => {
            let dst = user_apps_dir()?.join(format!("{id}.desktop"));
            if dst.exists() && std::fs::read_to_string(&dst)?.contains(MARKER) {
                std::fs::remove_file(&dst)?;
                let _ = Command::new("update-desktop-database").arg(user_apps_dir()?).status();
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_units() {
        assert_eq!(key_from_unit("app-flatpak-org.gnome.Papers-12345.scope").as_deref(), Some("flatpak:org.gnome.Papers"));
        assert_eq!(key_from_unit("app-gnome-chatgpt-126677.scope").as_deref(), Some("desktop:chatgpt"));
        assert_eq!(key_from_unit("app-gnome-org.gnome.Ptyxis-4242.scope").as_deref(), Some("desktop:org.gnome.Ptyxis"));
        assert_eq!(key_from_unit("app-gnome-google\\x2dchrome-77.scope").as_deref(), Some("desktop:google-chrome"));
        assert_eq!(key_from_unit("app-dbus\\x2d:1.2\\x2dorg.gnome.Software@0.service").as_deref(), Some("desktop:org.gnome.Software"));
        assert_eq!(key_from_unit("vte-spawn-1f2e.scope"), None);
        assert_eq!(key_from_unit("session-2.scope"), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("*nvidia*"), "\"*nvidia*\"");
        assert_eq!(shell_quote(""), "\"\"");
        assert_eq!(shell_quote("ngl"), "ngl");
    }
}
