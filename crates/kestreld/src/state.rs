//! Daemon state and the policy for choosing / applying profiles.

use anyhow::{Context, Result};
use kestrel_core::config::Settings;
use kestrel_core::hw::{GpuTelemetry, Hardware};
use kestrel_core::profile::{Dgpu, Lighting, Profile, Rgb, Source};
use log::{info, warn};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tokio::sync::broadcast;

#[derive(Debug, Clone)]
pub enum Event {
    /// Active profile changed (also emitted on power-source change).
    ProfileChanged { id: String, refresh_hz: u32, on_ac: bool },
    /// An app opened the NVIDIA GPU (or its PCI config) in a sleep mode.
    GpuWake { key: String, comm: String, pid: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Kestrel app / CLI: any profile, remembered per power source if it
    /// belongs to that source, otherwise a temporary override.
    App,
    /// GNOME power menu (one of the three slots).
    Gnome,
    /// Automatic power-source switching.
    Auto,
}

/// A temporary power-profiles "hold" (e.g. GameMode). Never persisted;
/// released by its cookie or when the holding client disconnects.
#[derive(Debug, Clone)]
pub struct Hold {
    pub cookie: u32,
    pub sender: String,
    pub id: String,
}

pub struct State {
    pub hw: Hardware,
    pub settings: Settings,
    pub active: String,
    pub reason: String,
    pub on_ac: bool,
    pub battery_since: Option<Instant>,
    pub cpu_c: Option<f32>,
    pub gpu: Option<GpuTelemetry>,
    pub gpu_failed: bool,
    pub gpu_awake_since: Option<Instant>,
    pub gpu_last_poll: Option<Instant>,
    pub gpu_poll_inflight: bool,
    /// When Kestrel last ran its own GPU query (the watchdog ignores it).
    pub gpu_query_at: Option<Instant>,
    /// Consecutive failed GPU queries, and when the next try is allowed.
    pub gpu_failures: u32,
    pub gpu_retry_at: Option<Instant>,
    pub duty: [f32; 2],
    pub last_pwm: Option<[u8; 2]>,
    pub audio_level: f32,
    pub streamed_zones: Option<([Rgb; 4], Instant)>,
    pub lighting_dirty: bool,
    /// Re-send power limits at these instants (after power-source events
    /// the firmware silently resets them).
    pub pl_reassert: Vec<Instant>,
    pub hold: Option<Hold>,
    /// Manual fan override [CPU %, GPU %] from the Fans tab. Never persisted:
    /// a restarted daemon always comes back to the profile's curves.
    pub manual_fans: Option<[f32; 2]>,
    pub next_cookie: u32,
    /// Last colours sent to the keyboard (status reads this, not firmware).
    pub last_frame: Option<[Rgb; 4]>,
    pub errors: Vec<String>,
}

pub struct Shared {
    state: Mutex<State>,
    pub events: broadcast::Sender<Event>,
    pub config_path: PathBuf,
}

impl Shared {
    pub fn new(hw: Hardware, settings: Settings, config_path: PathBuf) -> Arc<Shared> {
        let on_ac = hw.on_ac();
        let (events, _) = broadcast::channel(32);
        Arc::new(Shared {
            state: Mutex::new(State {
                hw,
                settings,
                active: String::new(),
                reason: String::new(),
                on_ac,
                battery_since: None,
                cpu_c: None,
                gpu: None,
                gpu_failed: false,
                gpu_awake_since: None,
                gpu_last_poll: None,
                gpu_poll_inflight: false,
                gpu_query_at: None,
                gpu_failures: 0,
                gpu_retry_at: None,
                duty: [100.0, 100.0],
                last_pwm: None,
                audio_level: 0.0,
                streamed_zones: None,
                lighting_dirty: true,
                pl_reassert: vec![],
                hold: None,
                manual_fans: None,
                next_cookie: 0,
                last_frame: None,
                errors: vec![],
            }),
            events,
            config_path,
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock must not take the fan loop down.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn save(&self, st: &State) {
        if let Err(e) = st.settings.save(&self.config_path) {
            warn!("saving settings: {e:#}");
        }
    }

    /// Choose a profile according to who asked, persist the choice, apply it.
    pub fn choose(&self, id: &str, origin: Origin, reason: &str) -> Result<()> {
        let mut st = self.lock();
        let p = st.settings.profile(id).with_context(|| format!("no profile {id:?}"))?;
        let source_matches = matches!(
            (p.source, st.on_ac),
            (Source::Any, _) | (Source::Ac, true) | (Source::Battery, false)
        ) || origin == Origin::Gnome;
        match origin {
            Origin::Auto => {
                // An application hold outranks automatic switching.
                if st.hold.is_some() {
                    return Ok(());
                }
            }
            _ if source_matches => {
                // Remember as this power source's default.
                if st.on_ac {
                    st.settings.ac_profile = id.to_string();
                } else {
                    st.settings.battery_profile = id.to_string();
                }
                st.settings.manual = None;
            }
            _ => st.settings.manual = Some(id.to_string()), // e.g. Turbo on battery
        }
        // Choosing a mode by hand also hands the fans back to its curves.
        if origin != Origin::Auto && st.manual_fans.take().is_some() {
            st.last_pwm = None;
        }
        // A deliberate choice cancels a pending battery switch and any hold.
        if origin != Origin::Auto {
            st.battery_since = None;
            st.hold = None;
        }
        self.save(&st);
        self.apply_locked(&mut st, &p, reason);
        Ok(())
    }

    /// Apply a profile temporarily for an application; returns its cookie.
    pub fn hold(&self, id: &str, sender: String) -> Result<u32> {
        let mut st = self.lock();
        let p = st.settings.profile(id).with_context(|| format!("no profile {id:?}"))?;
        st.next_cookie = st.next_cookie.wrapping_add(1).max(1);
        let cookie = st.next_cookie;
        st.hold = Some(Hold { cookie, sender, id: id.to_string() });
        self.apply_locked(&mut st, &p, "held by an application");
        Ok(cookie)
    }

    /// Release a hold by cookie, or every hold owned by a vanished client.
    pub fn release(&self, cookie: Option<u32>, sender: Option<&str>) {
        let want = {
            let mut st = self.lock();
            let matches = st.hold.as_ref().is_some_and(|h| Some(h.cookie) == cookie || Some(h.sender.as_str()) == sender);
            if !matches {
                return;
            }
            st.hold = None;
            self.desired(&st)
        };
        self.apply_id(&want, "hold released");
    }

    /// The profile that should be active right now with no new input.
    pub fn desired(&self, st: &State) -> String {
        if let Some(h) = &st.hold {
            return h.id.clone();
        }
        if let Some(m) = &st.settings.manual {
            return m.clone();
        }
        if st.on_ac { st.settings.ac_profile.clone() } else { st.settings.battery_profile.clone() }
    }

    pub fn apply_id(&self, id: &str, reason: &str) {
        let mut st = self.lock();
        match st.settings.profile(id) {
            Some(p) => self.apply_locked(&mut st, &p, reason),
            None => {
                warn!("profile {id:?} missing, falling back to balanced");
                if let Some(p) = st.settings.profile("balanced") {
                    self.apply_locked(&mut st, &p, reason);
                }
            }
        }
    }

    /// Write a profile to hardware. Each part is best-effort so one missing
    /// feature never blocks the rest (fans are handled by the fan loop).
    pub fn apply_locked(&self, st: &mut State, p: &Profile, reason: &str) {
        let mut errors = vec![];
        if st.hw.platform_profile.is_some() {
            if let Err(e) = st.hw.set_platform(p.platform) {
                errors.push(format!("platform: {e:#}"));
            }
        }
        if !st.hw.cpu_policies.is_empty() {
            if let Err(e) = st.hw.set_cpu(p.cpu.boost, p.cpu.epp, p.cpu.min_mhz, p.cpu.max_mhz) {
                errors.push(format!("cpu: {e:#}"));
            }
        }
        self.apply_power_limit(st, p, true);
        // The firmware resets power limits shortly after a platform-profile
        // change (measured on 8BCD), so send them again a little later.
        if st.hw.power_limits.is_some() {
            let now = Instant::now();
            st.pl_reassert.extend([now + std::time::Duration::from_secs(3), now + std::time::Duration::from_secs(8)]);
            st.pl_reassert.truncate(16);
        }
        if p.dgpu == Dgpu::Sleep {
            if let Some(pci) = &st.hw.dgpu_pci {
                // Make sure runtime power management is allowed.
                let _ = kestrel_core::sysfs::write_if_changed(&pci.join("power/control"), "auto");
            }
        }
        for e in &errors {
            warn!("{}: {e}", p.id);
        }
        st.errors = errors;
        st.active = p.id.clone();
        st.reason = reason.to_string();
        st.last_pwm = None; // re-evaluate fans immediately
        st.lighting_dirty = true;
        info!("profile {} applied ({reason})", p.id);
        let _ = self.events.send(Event::ProfileChanged {
            id: p.id.clone(),
            refresh_hz: p.refresh_hz.unwrap_or(0),
            on_ac: st.on_ac,
        });
    }

    /// The CPU power limit the profile wants right now (None = firmware
    /// default). Custom battery limits are dropped when the charge is low.
    pub fn wanted_power_limit(&self, st: &State, p: &Profile) -> Option<kestrel_core::profile::PowerLimit> {
        if st.on_ac {
            return p.cpu.pl_ac;
        }
        // Unknown charge counts as low: drop to the firmware default.
        match st.hw.battery().and_then(|b| b.percent) {
            Some(pct) if pct >= st.settings.pl_min_battery_percent => p.cpu.pl_battery,
            _ => None,
        }
    }

    pub fn apply_power_limit(&self, st: &mut State, p: &Profile, force: bool) {
        if st.hw.power_limits.is_none() {
            return;
        }
        let want = self.wanted_power_limit(st, p);
        if let Err(e) = st.hw.set_power_limit(want, force) {
            warn!("power limit: {e:#}");
        }
    }

    pub fn active_profile(&self, st: &State) -> Option<Profile> {
        st.settings.profile(&st.active)
    }

    pub fn lighting(&self, st: &State) -> Lighting {
        self.active_profile(st)
            .and_then(|p| p.lighting)
            .unwrap_or_else(|| st.settings.lighting.clone())
    }
}
