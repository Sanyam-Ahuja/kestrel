//! D-Bus interfaces: Kestrel's own API, and the power-profiles-daemon API
//! that GNOME's power menu talks to (three slots per power source).

use crate::state::{Event, Origin, Shared};
use kestrel_core::profile::{self, Lighting, Profile, Rgb};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use zbus::fdo;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

fn err(e: impl std::fmt::Display) -> fdo::Error {
    fdo::Error::Failed(e.to_string())
}

pub struct Daemon {
    pub sh: Arc<Shared>,
    pub cache: std::sync::Mutex<Option<(std::time::Instant, String)>>,
}

#[zbus::interface(name = "io.github.kestrel.Daemon")]
impl Daemon {
    /// Everything the dashboard shows, as JSON.
    fn status(&self) -> String {
        // Rate-limit: anyone may call this, so serve a cached answer for
        // 500 ms and never hold the state lock while touching hardware.
        if let Some((t, cached)) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if t.elapsed() < std::time::Duration::from_millis(500) {
                return cached.clone();
            }
        }
        let (hw, snap) = {
            let st = self.sh.lock();
            let snap = json!({
                "active": st.active,
                "reason": st.reason,
                "manual": st.settings.manual,
                "held": st.hold.as_ref().map(|h| h.id.clone()),
                "on_ac": st.on_ac,
                "battery_switch_in_s": st.battery_since.map(|t| st.settings.battery_delay_s.saturating_sub(t.elapsed().as_secs())),
                "cpu_c": st.cpu_c,
                "gpu": st.gpu,
                "gpu_unreadable": st.gpu_failed,
                "fan_duty": st.duty,
                "manual_fans": st.manual_fans,
                "manual_fans_floor": st.settings.manual_fans_floor,
                "emergency_c": [st.settings.emergency_cpu_c, st.settings.emergency_gpu_c],
                "keyboard": st.last_frame.map(|f| f.iter().map(|c| c.hex()).collect::<Vec<_>>()),
                "slots": st.settings.slots(st.on_ac),
                "errors": st.errors,
            });
            (st.hw.clone(), snap)
        };
        let freqs = hw.cpu_freqs_mhz();
        let avg = if freqs.is_empty() { 0 } else { freqs.iter().sum::<u32>() / freqs.len() as u32 };
        let mut v = snap;
        let extra = json!({
            "battery": hw.battery(),
            "cpu": hw.cpu_state(),
            "cpu_mhz_avg": avg,
            "cpu_mhz_max": freqs.iter().max().copied().unwrap_or(0),
            "hdmi_allowed": crate::gpu_sleep::hdmi_allowed(),
            "dgpu_state": hw.dgpu_state(),
            "fan_rpm": hw.fan_rpm(),
            "fan_mode_raw": hw.fan_mode_raw(),
            "platform": hw.platform(),
            "cpu_power_limit": hw.power_limit(),
            "gpu_mux": hw.mux(),
            "capabilities": hw.capabilities(),
        });
        if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        let out = v.to_string();
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), out.clone()));
        out
    }

    /// All profiles (built-ins with user edits applied, then custom ones).
    fn profiles(&self) -> String {
        let st = self.sh.lock();
        let list: Vec<_> = st
            .settings
            .all_profiles()
            .into_iter()
            .map(|p| {
                let mut v = serde_json::to_value(&p).unwrap_or_default();
                v["builtin"] = json!(profile::is_builtin(&p.id));
                v["edited"] = json!(st.settings.profiles.iter().any(|u| u.id == p.id));
                v
            })
            .collect();
        serde_json::to_string(&list).unwrap_or_default()
    }

    fn settings(&self) -> String {
        serde_json::to_string(&self.sh.lock().settings).unwrap_or_default()
    }

    fn set_profile(&self, id: String) -> fdo::Result<()> {
        self.sh.choose(&id, Origin::App, "chosen in Kestrel").map_err(err)
    }

    /// Create or update a profile (JSON). Re-applies it if active.
    fn save_profile(&self, json: String) -> fdo::Result<()> {
        let mut p: Profile = serde_json::from_str(&json).map_err(err)?;
        p.fans.cpu.normalize();
        p.fans.gpu.normalize();
        p.fans.cpu_assist.normalize();
        p.fans.gpu_assist.normalize();
        p.validate().map_err(err)?;
        let mut st = self.sh.lock();
        st.settings.upsert(p.clone());
        self.sh.save(&st);
        if st.active == p.id {
            let reason = st.reason.clone();
            self.sh.apply_locked(&mut st, &p, &reason);
        }
        Ok(())
    }

    /// Delete a custom profile, or reset an edited built-in to defaults.
    fn delete_profile(&self, id: String) -> fdo::Result<()> {
        let mut st = self.sh.lock();
        if !st.settings.remove(&id) {
            return Err(err(format!("{id} has no custom data")));
        }
        // Never leave a reference to a profile that no longer exists.
        let exists = st.settings.profile(&id).is_some();
        if !exists {
            let s = &mut st.settings;
            for slot in s.ac_slots.iter_mut().chain(s.battery_slots.iter_mut()) {
                if *slot == id {
                    *slot = "balanced".into();
                }
            }
            if st.settings.ac_profile == id {
                st.settings.ac_profile = "balanced".into();
            }
            if st.settings.battery_profile == id {
                st.settings.battery_profile = "media".into();
            }
            if st.settings.manual.as_deref() == Some(&id) {
                st.settings.manual = None;
            }
        }
        self.sh.save(&st);
        if st.active == id {
            let want = self.sh.desired(&st);
            drop(st);
            self.sh.apply_id(&want, "profile removed");
        }
        Ok(())
    }

    /// Merge a partial JSON object into settings, e.g.
    /// {"battery_delay_s": 30, "ac_slots": ["quiet","balanced","turbo"]}.
    fn update_settings(&self, json: String) -> fdo::Result<()> {
        let patch: serde_json::Value = serde_json::from_str(&json).map_err(err)?;
        let mut st = self.sh.lock();
        let mut cur = serde_json::to_value(&st.settings).map_err(err)?;
        let (Some(c), Some(p)) = (cur.as_object_mut(), patch.as_object()) else {
            return Err(err("expected a JSON object"));
        };
        for (k, v) in p {
            if k == "profiles" {
                return Err(err("use SaveProfile for profiles"));
            }
            c.insert(k.clone(), v.clone());
        }
        let new: kestrel_core::config::Settings = serde_json::from_value(cur).map_err(err)?;
        for id in new.ac_slots.iter().chain(&new.battery_slots).chain([&new.ac_profile, &new.battery_profile]) {
            if new.profile(id).is_none() {
                return Err(err(format!("unknown profile {id:?}")));
            }
        }
        use kestrel_core::config::{MAX_EMERGENCY_CPU_C, MAX_EMERGENCY_GPU_C};
        if new.emergency_cpu_c > MAX_EMERGENCY_CPU_C || new.emergency_gpu_c > MAX_EMERGENCY_GPU_C {
            return Err(err(format!("emergency limits: at most {MAX_EMERGENCY_CPU_C} °C CPU / {MAX_EMERGENCY_GPU_C} °C GPU")));
        }
        st.settings = new;
        st.lighting_dirty = true;
        self.sh.save(&st);
        let on_ac = st.on_ac;
        let _ = self.sh.events.send(Event::ProfileChanged { id: st.active.clone(), refresh_hz: 0, on_ac });
        Ok(())
    }

    /// Global keyboard lighting (JSON `Lighting`).
    fn set_lighting(&self, json: String) -> fdo::Result<()> {
        let l: Lighting = serde_json::from_str(&json).map_err(err)?;
        let mut st = self.sh.lock();
        st.settings.lighting = l;
        st.lighting_dirty = true;
        self.sh.save(&st);
        Ok(())
    }

    /// Live frames from the session agent (audio effect): 4 hex colours.
    fn stream_zones(&self, zones: Vec<String>) -> fdo::Result<()> {
        let mut z = [Rgb([0, 0, 0]); 4];
        for (i, s) in zones.iter().take(4).enumerate() {
            z[i] = Rgb::parse(s).ok_or_else(|| err(format!("bad colour {s}")))?;
        }
        self.sh.lock().streamed_zones = Some((z, std::time::Instant::now()));
        Ok(())
    }

    fn set_audio_level(&self, level: f64) {
        self.sh.lock().audio_level = level.clamp(0.0, 1.0) as f32;
    }

    /// Manual fan control from the Fans tab: duty in percent per fan, or
    /// `enabled = false` to return to the active mode's curves.
    fn set_manual_fans(&self, enabled: bool, cpu: f64, gpu: f64) -> fdo::Result<()> {
        if enabled && !(cpu.is_finite() && gpu.is_finite()) {
            return Err(err("invalid fan speed"));
        }
        let mut st = self.sh.lock();
        st.manual_fans = enabled.then(|| [cpu.clamp(0.0, 100.0) as f32, gpu.clamp(0.0, 100.0) as f32]);
        st.last_pwm = None;
        Ok(())
    }

    /// Allow HDMI output. HDMI is wired to the NVIDIA GPU on this model, so
    /// allowing it makes GNOME keep the dGPU awake. Applies after log-out.
    fn set_hdmi(&self, allow: bool) -> fdo::Result<String> {
        crate::gpu_sleep::set_hdmi_allowed(allow).map_err(err)?;
        Ok(if allow {
            "HDMI enabled. Log out and back in to use it (the dGPU will stay awake).".into()
        } else {
            "HDMI disabled so the dGPU can sleep. Log out and back in to apply.".into()
        })
    }

    /// "0" hybrid, "1" discrete. Takes effect after reboot.
    fn set_gpu_mux(&self, value: String) -> fdo::Result<String> {
        self.sh.lock().hw.set_mux(&value).map_err(err)?;
        Ok("GPU mode changed. Reboot to apply.".into())
    }

    /// Record the user's answer to a GPU watchdog notification:
    /// "allow" (never ask again), "igpu" (app was moved to the iGPU) or
    /// "forget" (remove from both lists).
    fn gpu_app_decision(&self, key: String, decision: String) -> fdo::Result<()> {
        if key.is_empty() || key.len() > 512 || !key.contains(':') {
            return Err(err("invalid app"));
        }
        let mut st = self.sh.lock();
        let s = &mut st.settings;
        s.gpu_allowed.retain(|k| *k != key);
        s.gpu_igpu_apps.retain(|k| *k != key);
        match decision.as_str() {
            "allow" => s.gpu_allowed.push(key),
            "igpu" => s.gpu_igpu_apps.push(key),
            "forget" => {}
            _ => return Err(err("decision must be allow, igpu or forget")),
        }
        self.sh.save(&st);
        Ok(())
    }

    /// An app woke the NVIDIA GPU while the active mode keeps it asleep.
    #[zbus(signal)]
    pub async fn gpu_wake(e: &SignalEmitter<'_>, key: &str, comm: &str, pid: i32) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn profile_changed(e: &SignalEmitter<'_>, id: &str, refresh_hz: u32, on_ac: bool) -> zbus::Result<()>;
}

// ---------------------------------------------------------------------------
// power-profiles-daemon compatibility (GNOME / KDE power menus).

pub const PPD_SLOTS: [&str; 3] = ["power-saver", "balanced", "performance"];

fn ppd_active(sh: &Shared) -> String {
    let st = sh.lock();
    let slots = st.settings.slots(st.on_ac);
    match slots.iter().position(|s| *s == st.active) {
        Some(i) => PPD_SLOTS[i].into(),
        // Active profile is outside the menu (e.g. Turbo on battery):
        // show the closest by platform profile.
        None => sh
            .active_profile(&st)
            .map(|p| match p.platform {
                profile::Platform::LowPower => "power-saver",
                profile::Platform::Balanced => "balanced",
                profile::Platform::Performance => "performance",
            })
            .unwrap_or("balanced")
            .into(),
    }
}

/// Is the caller allowed to change the mode through the power-profiles API?
/// Distro policy files let *every* user call that API (power-profiles-daemon
/// authorises inside the daemon), so we must check here: root, or a member
/// of wheel/sudo (the same people the Kestrel API itself admits).
async fn authorized(conn: &zbus::Connection, hdr: &zbus::message::Header<'_>) -> fdo::Result<()> {
    let sender = hdr.sender().ok_or_else(|| fdo::Error::AccessDenied("no sender".into()))?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await.map_err(err)?;
    let uid = dbus.get_connection_unix_user(sender.clone().into()).await.map_err(err)?;
    if uid == 0 || is_admin(uid) {
        Ok(())
    } else {
        Err(fdo::Error::AccessDenied("changing the power mode needs an administrator".into()))
    }
}

fn is_admin(uid: u32) -> bool {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let Some((name, gid)) = passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() > 3 && f[2].parse::<u32>().ok() == Some(uid)).then(|| (f[0].to_string(), f[3].to_string()))
    }) else {
        return false;
    };
    std::fs::read_to_string("/etc/group").unwrap_or_default().lines().any(|l| {
        let f: Vec<&str> = l.split(':').collect();
        f.len() > 3
            && (f[0] == "wheel" || f[0] == "sudo" || f[0] == "admin")
            && (f[2] == gid || f[3].split(',').any(|m| m == name))
    })
}

fn slot_profile(sh: &Shared, slot: &str) -> fdo::Result<String> {
    let i = PPD_SLOTS.iter().position(|s| *s == slot).ok_or_else(|| err(format!("unknown profile {slot}")))?;
    let st = sh.lock();
    Ok(st.settings.slots(st.on_ac)[i].clone())
}

fn ppd_set(sh: &Shared, slot: &str) -> fdo::Result<()> {
    let id = slot_profile(sh, slot)?;
    sh.choose(&id, Origin::Gnome, "chosen in system menu").map_err(err)
}

fn ppd_profiles() -> Vec<HashMap<String, OwnedValue>> {
    PPD_SLOTS
        .iter()
        .map(|p| {
            let mut m = HashMap::new();
            for (k, v) in [("Profile", *p), ("Driver", "kestrel"), ("PlatformDriver", "kestrel"), ("CpuDriver", "kestrel")] {
                m.insert(k.to_string(), OwnedValue::try_from(Value::from(v)).unwrap());
            }
            m
        })
        .collect()
}

macro_rules! ppd_interface {
    ($ty:ident, $name:literal) => {
        pub struct $ty {
            pub sh: Arc<Shared>,
        }

        #[zbus::interface(name = $name)]
        impl $ty {
            #[zbus(property)]
            fn active_profile(&self) -> String {
                ppd_active(&self.sh)
            }
            #[zbus(property)]
            async fn set_active_profile(
                &mut self,
                v: String,
                #[zbus(connection)] conn: &zbus::Connection,
                #[zbus(header)] hdr: Option<zbus::message::Header<'_>>,
            ) -> fdo::Result<()> {
                let hdr = hdr.ok_or_else(|| fdo::Error::AccessDenied("no caller".into()))?;
                authorized(conn, &hdr).await?;
                ppd_set(&self.sh, &v)
            }
            #[zbus(property)]
            fn profiles(&self) -> Vec<HashMap<String, OwnedValue>> {
                ppd_profiles()
            }
            #[zbus(property)]
            fn actions(&self) -> Vec<String> {
                vec![]
            }
            #[zbus(property)]
            fn performance_degraded(&self) -> String {
                String::new()
            }
            #[zbus(property)]
            fn performance_inhibited(&self) -> String {
                String::new()
            }
            #[zbus(property)]
            fn active_profile_holds(&self) -> Vec<HashMap<String, OwnedValue>> {
                vec![]
            }
            #[zbus(property)]
            fn version(&self) -> String {
                "0.30-kestrel".into()
            }
            #[zbus(property)]
            fn battery_aware(&self) -> bool {
                true
            }
            /// Apps may request a slot temporarily (e.g. games via GameMode).
            /// Temporary request (e.g. GameMode). Tied to the caller: released
            /// by cookie or automatically when the caller disconnects.
            async fn hold_profile(
                &self,
                profile: String,
                _reason: String,
                _application_id: String,
                #[zbus(connection)] conn: &zbus::Connection,
                #[zbus(header)] hdr: zbus::message::Header<'_>,
            ) -> fdo::Result<u32> {
                authorized(conn, &hdr).await?;
                let id = slot_profile(&self.sh, &profile)?;
                let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
                self.sh.hold(&id, sender).map_err(err)
            }
            async fn release_profile(
                &self,
                cookie: u32,
                #[zbus(connection)] conn: &zbus::Connection,
                #[zbus(header)] hdr: zbus::message::Header<'_>,
            ) -> fdo::Result<()> {
                authorized(conn, &hdr).await?;
                self.sh.release(Some(cookie), None);
                Ok(())
            }
        }
    };
}

ppd_interface!(PpdHadess, "net.hadess.PowerProfiles");
ppd_interface!(PpdUpower, "org.freedesktop.UPower.PowerProfiles");

pub const PPD_HADESS_PATH: &str = "/net/hadess/PowerProfiles";
pub const PPD_UPOWER_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
