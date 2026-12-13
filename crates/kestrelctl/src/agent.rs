//! Session agent. Runs as the logged-in user because only the session can:
//!  * change the panel refresh rate (GNOME Mutter DisplayConfig), and
//!  * hear desktop audio (PipeWire) for the audio-reactive keyboard effect.

use anyhow::{Context, Result};
use futures_util::StreamExt;
use kestrel_core::client::DaemonProxy;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zbus::zvariant::{OwnedValue, Value as ZValue};

type ModeProps = HashMap<String, OwnedValue>;
type Mode = (String, i32, i32, f64, f64, Vec<f64>, ModeProps);
type MonitorSpec = (String, String, String, String);
type Monitor = (MonitorSpec, Vec<Mode>, HashMap<String, OwnedValue>);
type Logical = (i32, i32, f64, u32, bool, Vec<MonitorSpec>, HashMap<String, OwnedValue>);

#[zbus::proxy(
    interface = "org.gnome.Mutter.DisplayConfig",
    default_service = "org.gnome.Mutter.DisplayConfig",
    default_path = "/org/gnome/Mutter/DisplayConfig"
)]
trait DisplayConfig {
    fn get_current_state(&self) -> zbus::Result<(u32, Vec<Monitor>, Vec<Logical>, HashMap<String, OwnedValue>)>;
    #[allow(clippy::type_complexity)]
    fn apply_monitors_config(
        &self,
        serial: u32,
        method: u32,
        logical_monitors: Vec<(i32, i32, f64, u32, bool, Vec<(String, String, HashMap<String, ZValue<'_>>)>)>,
        properties: HashMap<String, ZValue<'_>>,
    ) -> zbus::Result<()>;
}

fn prop_bool(m: &HashMap<String, OwnedValue>, k: &str) -> bool {
    m.get(k).and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

/// Set the built-in panel to the mode closest to `hz` at its current resolution.
async fn set_refresh(session: &zbus::Connection, hz: u32) -> Result<()> {
    let dc = DisplayConfigProxy::new(session).await.context("GNOME DisplayConfig unavailable")?;
    let (serial, monitors, logical, _) = dc.get_current_state().await?;
    let mut changed = false;
    let mut out = vec![];
    for (x, y, scale, transform, primary, specs, _) in logical {
        let mut mons = vec![];
        for spec in specs {
            let Some((_, modes, props)) = monitors.iter().find(|(s, _, _)| *s == spec) else { continue };
            let cur = modes.iter().find(|m| prop_bool(&m.6, "is-current")).or_else(|| modes.first());
            let Some(cur) = cur else { continue };
            let mut mode_id = cur.0.clone();
            if prop_bool(props, "is-builtin") {
                if let Some(best) = modes
                    .iter()
                    .filter(|m| m.1 == cur.1 && m.2 == cur.2)
                    .min_by(|a, b| (a.3 - hz as f64).abs().total_cmp(&(b.3 - hz as f64).abs()))
                {
                    if best.0 != cur.0 {
                        mode_id = best.0.clone();
                        changed = true;
                        eprintln!("agent: {} -> {:.0} Hz", spec.0, best.3);
                    }
                }
            }
            mons.push((spec.0.clone(), mode_id, HashMap::new()));
        }
        out.push((x, y, scale, transform, primary, mons));
    }
    if changed {
        // 2 = persistent (no confirmation dialog when requested over D-Bus).
        dc.apply_monitors_config(serial, 2, out, HashMap::new()).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GNOME Remote Desktop GPU: NVIDIA on AC (better encoding), iGPU on battery
// (so the dGPU can sleep). Implemented as a systemd user drop-in.

const GRD_UNIT: &str = "gnome-remote-desktop.service";

fn grd_dropin() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config/systemd/user/gnome-remote-desktop.service.d/kestrel-igpu.conf"))
}

/// Drop-in that keeps GNOME Remote Desktop entirely off the NVIDIA GPU:
/// EGL, GLX, CUDA and (the one that actually woke the dGPU) Vulkan.
fn grd_igpu_conf() -> String {
    let mut icds: Vec<String> = std::fs::read_dir("/usr/share/vulkan/icd.d")
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.path().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    icds.retain(|p| p.ends_with(".json") && !p.contains("nvidia"));
    icds.sort();
    let mut s = String::from(
        "# Managed by Kestrel: keep GNOME Remote Desktop on the iGPU so the dGPU can sleep.\n[Service]\n\
         Environment=__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json\n\
         Environment=__GLX_VENDOR_LIBRARY_NAME=mesa\n\
         Environment=CUDA_VISIBLE_DEVICES=\n\
         Environment=__NV_PRIME_RENDER_OFFLOAD=0\n\
         Environment=VK_LOADER_DRIVERS_DISABLE=*nvidia*\n",
    );
    if !icds.is_empty() {
        s += &format!("Environment=VK_DRIVER_FILES={}\n", icds.join(":"));
    }
    s
}

fn rdp_session_active() -> bool {
    Command::new("ss")
        .args(["-Htn", "state", "established", "( sport = :3389 )"])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

/// Put Remote Desktop on the iGPU or the NVIDIA GPU. Returns true when the
/// desired state is in place (false = deferred because a session is live).
fn rdp_gpu(want_igpu: bool) -> bool {
    let Some(path) = grd_dropin() else { return true };
    let want = want_igpu.then(grd_igpu_conf);
    let have = std::fs::read_to_string(&path).ok();
    if have == want {
        return true;
    }
    let running = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", GRD_UNIT])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if running && rdp_session_active() {
        return false; // never cut a live remote session; retry later
    }
    let res = match &want {
        Some(conf) => path.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(&path, conf)),
        None => std::fs::remove_file(&path),
    };
    if let Err(e) = res {
        eprintln!("agent: rdp drop-in: {e}");
        return true;
    }
    let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
    if running {
        let _ = Command::new("systemctl").args(["--user", "restart", GRD_UNIT]).status();
    }
    eprintln!("agent: remote desktop now on the {}", if want_igpu { "iGPU" } else { "NVIDIA GPU" });
    true
}

/// Remote Desktop may use the NVIDIA GPU only on AC power *and* in a mode
/// that keeps the dGPU available; otherwise it stays on the iGPU.
async fn rdp_wants_igpu(daemon: &DaemonProxy<'_>, on_ac: bool, active: &str) -> bool {
    if !on_ac {
        return true;
    }
    let profiles: Vec<Value> = match daemon.profiles().await {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => return true,
    };
    profiles.iter().find(|p| p["id"] == active).map(|p| p["dgpu"] != "on").unwrap_or(true)
}

/// Capture desktop audio and stream a smoothed 0..1 level to the daemon.
fn spawn_audio(daemon: DaemonProxy<'static>, running: Arc<AtomicBool>) -> Result<Child> {
    let mut child = Command::new("pw-record")
        .args(["-P", "{ stream.capture.sink=true node.name=kestrel-audio }", "--rate", "8000", "--channels", "1", "--format", "s16", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting pw-record")?;
    let Some(mut out) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("pw-record has no stdout");
    };
    // One sender task, fed the latest level through a watch channel: never
    // more than one D-Bus call in flight, no matter how slow the daemon is.
    let (tx, mut rx) = tokio::sync::watch::channel(0.0f64);
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let lv = *rx.borrow_and_update();
            let _ = daemon.set_audio_level(lv).await;
        }
    });
    std::thread::spawn(move || {
        let mut buf = [0u8; 528]; // 264 samples ≈ 33 ms
        let (mut level, mut peak) = (0f32, 0.05f32);
        while running.load(Ordering::Relaxed) {
            if out.read_exact(&mut buf).is_err() {
                break;
            }
            let rms = (buf.chunks_exact(2).map(|c| (i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).powi(2)).sum::<f32>()
                / 264.0)
                .sqrt();
            // Auto-gain: follow the recent peak so quiet and loud music both move.
            peak = (peak * 0.995).max(rms).max(0.02);
            let target = (rms / peak).clamp(0.0, 1.0);
            // Fast attack, slower release.
            level = if target > level { level + (target - level) * 0.6 } else { level + (target - level) * 0.15 };
            if tx.send(level as f64).is_err() {
                break;
            }
        }
    });
    Ok(child)
}

pub async fn run() -> Result<()> {
    let system = zbus::Connection::system().await?;
    let session = zbus::Connection::session().await?;
    let daemon = DaemonProxy::new(&system).await?;
    // At login the daemon may not be up yet: wait for it instead of exiting.
    let mut waited = 0;
    while daemon.status().await.is_err() {
        if waited % 30 == 0 {
            eprintln!("agent: waiting for kestreld");
        }
        waited += 1;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    eprintln!("agent: running");
    crate::shortcuts::first_run_setup();

    // Apply the current profile's refresh rate on start.
    let profiles: Vec<Value> = serde_json::from_str(&daemon.profiles().await?)?;
    let st: Value = serde_json::from_str(&daemon.status().await?)?;
    if let Some(hz) = profiles.iter().find(|p| p["id"] == st["active"]).and_then(|p| p["refresh_hz"].as_u64()) {
        if let Err(e) = set_refresh(&session, hz as u32).await {
            eprintln!("agent: refresh: {e:#}");
        }
    }

    let mut on_ac = st["on_ac"].as_bool().unwrap_or(true);
    let mut active = st["active"].as_str().unwrap_or("").to_string();
    let mut want_igpu = rdp_wants_igpu(&daemon, on_ac, &active).await;
    let mut rdp_done = rdp_gpu(want_igpu);
    let mut changes = daemon.receive_profile_changed().await?;
    // GPU watchdog notifications.
    let notifier = crate::gpu_notify::NotificationsProxy::new(&session).await?;
    let mut gpu_wakes = daemon.receive_gpu_wake().await?;
    let mut actions = notifier.receive_action_invoked().await?;
    let mut closed = notifier.receive_notification_closed().await?;
    let mut pending = crate::gpu_notify::Pending::default();
    let mut audio: Option<(Child, Arc<AtomicBool>)> = None;
    let mut check = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            Some(sig) = changes.next() => {
                if let Ok(a) = sig.args() {
                    on_ac = a.on_ac;
                    active = a.id.to_string();
                    let w = rdp_wants_igpu(&daemon, on_ac, &active).await;
                    if w != want_igpu || !rdp_done {
                        want_igpu = w;
                        rdp_done = rdp_gpu(want_igpu);
                    }
                    if a.refresh_hz > 0 {
                        if let Err(e) = set_refresh(&session, a.refresh_hz).await {
                            eprintln!("agent: refresh: {e:#}");
                        }
                    }
                }
            }
            Some(sig) = gpu_wakes.next() => {
                if let Ok(a) = sig.args() {
                    pending.show(&notifier, &a.key, &a.comm).await;
                }
            }
            Some(sig) = actions.next() => {
                if let Ok(a) = sig.args() {
                    pending.action(&notifier, &daemon, a.id, &a.action_key).await;
                }
            }
            Some(sig) = closed.next() => {
                if let Ok(a) = sig.args() {
                    pending.closed(a.id);
                }
            }
            _ = check.tick() => {
                if !rdp_done {
                    rdp_done = rdp_gpu(want_igpu);
                }
                // Run audio capture only while the audio effect is selected.
                let want = match daemon.settings().await {
                    Ok(s) => serde_json::from_str::<Value>(&s)
                        .map(|v| v["lighting"]["on"] == true && v["lighting"]["effect"]["kind"] == "audio")
                        .unwrap_or(false),
                    Err(_) => false,
                };
                match (&mut audio, want) {
                    (None, true) => {
                        let flag = Arc::new(AtomicBool::new(true));
                        match spawn_audio(daemon.clone(), flag.clone()) {
                            Ok(c) => { eprintln!("agent: audio capture on"); audio = Some((c, flag)); }
                            Err(e) => eprintln!("agent: audio: {e:#}"),
                        }
                    }
                    (Some(_), false) => {
                        let (mut c, flag) = audio.take().unwrap();
                        flag.store(false, Ordering::Relaxed);
                        let _ = c.kill();
                        let _ = c.wait();
                        eprintln!("agent: audio capture off");
                    }
                    _ => {}
                }
                // pw-record died (e.g. PipeWire restart): restart next tick.
                if let Some((c, _)) = &mut audio {
                    if matches!(c.try_wait(), Ok(Some(_))) {
                        audio = None;
                    }
                }
            }
        }
    }
}
