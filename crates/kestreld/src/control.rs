//! The 1 Hz control loop (power source, fans, drift repair) and the
//! lighting render loop.

use crate::state::{Origin, Shared};
use kestrel_core::curve::duty_to_pwm;
use kestrel_core::hw::GpuRead;
use kestrel_core::lighting;
use kestrel_core::profile::{Effect, FanMode, Rgb};
use log::{error, info, warn};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Fans may slow by at most this many percent per second (no yo-yo).
const RAMP_DOWN_PER_S: f32 = 3.0;

pub async fn control_loop(sh: Arc<Shared>) {
    let mut tick: u64 = 0;
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_wall = std::time::SystemTime::now();
    loop {
        interval.tick().await;
        tick += 1;
        // The loop ticks every second; a wall-clock jump means the laptop
        // slept. Manual fan speed was for the session before: hand the fans
        // back to the mode's curves.
        let wall = std::time::SystemTime::now();
        if wall.duration_since(last_wall).is_ok_and(|d| d > Duration::from_secs(20)) {
            let mut st = sh.lock();
            if st.manual_fans.take().is_some() {
                info!("resumed from sleep: fans back to the mode's curves");
                st.last_pwm = None;
            }
        }
        last_wall = wall;
        reprobe_critical(&sh, tick);
        power_source(&sh);
        gpu_poll(&sh, tick).await;
        fans(&sh);
        // Tell systemd the fan loop is alive; if it stalls, systemd kills
        // the daemon and ExecStopPost sets the fans to full speed.
        crate::notify::watchdog();
        power_limits(&sh, tick);
        if tick % 10 == 0 {
            repair_drift(&sh);
        }
        if tick % 30 == 0 {
            reprobe(&sh);
        }
    }
}

/// Poll the dGPU without keeping it awake: never when suspended; at once
/// when it wakes; every 2 s while busy; every 8 s while idle (so our own
/// query is never the reason it can't sleep). The query runs off-thread with
/// a hard timeout, so a hung driver can't stall the fan loop.
async fn gpu_poll(sh: &Shared, tick: u64) {
    let (hw, due) = {
        let mut st = sh.lock();
        if st.hw.dgpu_pci.is_none() {
            return;
        }
        if st.hw.dgpu_asleep() {
            st.gpu = None;
            st.gpu_failed = false;
            st.gpu_failures = 0;
            st.gpu_retry_at = None;
            st.gpu_awake_since = None;
            return;
        }
        if st.gpu_poll_inflight {
            return;
        }
        let just_woke = st.gpu_awake_since.is_none();
        st.gpu_awake_since.get_or_insert_with(Instant::now);
        let busy = st.gpu.as_ref().map(|g| g.util_pct > 0.0 || g.power_w > 10.0).unwrap_or(false);
        let idle_due = st.gpu_last_poll.map(|t| t.elapsed() >= Duration::from_secs(8)).unwrap_or(true);
        // After failures, back off (10 s, 20 s, 40 s … 10 min) instead of
        // hammering a driver that may be hung.
        let retry_ok = st.gpu_retry_at.is_none_or(|t| Instant::now() >= t);
        let due = retry_ok && (just_woke || st.gpu_failed || (busy && tick % 2 == 0) || idle_due);
        if due {
            st.gpu_poll_inflight = true;
            st.gpu_query_at = Some(Instant::now());
        }
        (st.hw.clone(), due)
    };
    if !due {
        return;
    }
    let r = match tokio::time::timeout(Duration::from_secs(4), tokio::task::spawn_blocking(move || hw.gpu_read())).await {
        Ok(Ok(r)) => r,
        _ => GpuRead::Failed,
    };
    let mut st = sh.lock();
    st.gpu_poll_inflight = false;
    st.gpu_last_poll = Some(Instant::now());
    match r {
        GpuRead::Ok(t) => {
            st.gpu = Some(t);
            st.gpu_failed = false;
            st.gpu_failures = 0;
            st.gpu_retry_at = None;
        }
        GpuRead::Failed => {
            st.gpu_failures = st.gpu_failures.saturating_add(1);
            let backoff = Duration::from_secs((10u64 << st.gpu_failures.min(6)).min(600));
            st.gpu_retry_at = Some(Instant::now() + backoff);
            if !st.gpu_failed {
                warn!("GPU awake but unreadable (NVIDIA driver hung?); treating it as hot");
            }
            warn!("GPU query failed {} time(s); next try in {}s", st.gpu_failures, backoff.as_secs());
            st.gpu_failed = true;
        }
        GpuRead::Asleep | GpuRead::Absent => {
            st.gpu = None;
            st.gpu_failed = false;
        }
    }
}

fn power_source(sh: &Shared) {
    let (changed_to, delayed) = {
        let mut st = sh.lock();
        let on_ac = st.hw.on_ac();
        let mut changed_to = None;
        if on_ac != st.on_ac {
            st.on_ac = on_ac;
            st.settings.manual = None; // a temporary override ends with the source
            st.manual_fans = None; // and so does manual fan speed
            st.last_pwm = None;
            changed_to = Some(on_ac);
            st.battery_since = if on_ac { None } else { Some(Instant::now()) };
            if st.hw.power_limits.is_some() {
                let now = Instant::now();
                st.pl_reassert = vec![now + Duration::from_secs(2), now + Duration::from_secs(10)];
            }
            sh.save(&st);
        }
        let delayed = match st.battery_since {
            Some(t) if st.settings.auto_switch && t.elapsed().as_secs() >= st.settings.battery_delay_s => {
                st.battery_since = None;
                Some(st.settings.battery_profile.clone())
            }
            _ => None,
        };
        (changed_to, delayed)
    };
    match changed_to {
        Some(true) => {
            info!("AC connected");
            let st = sh.lock();
            let id = st.settings.ac_profile.clone();
            let auto = st.settings.auto_switch;
            drop(st);
            if auto {
                let _ = sh.choose(&id, Origin::Auto, "AC connected");
            }
        }
        Some(false) => {
            info!("on battery, switching after delay");
            // Re-announce so the GNOME menu shows the battery slots now.
            let st = sh.lock();
            let _ = sh.events.send(crate::state::Event::ProfileChanged {
                id: st.active.clone(),
                refresh_hz: 0,
                on_ac: false,
            });
        }
        None => {}
    }
    if let Some(id) = delayed {
        let _ = sh.choose(&id, Origin::Auto, "on battery");
    }
}

fn fans(sh: &Shared) {
    let mut st = sh.lock();
    if st.hw.fan_hwmon.is_none() {
        return; // reprobe_critical keeps looking for it
    }
    let Some(profile) = sh.active_profile(&st) else {
        // Should never happen; if it does, be safe rather than idle.
        let _ = st.hw.set_fans_max();
        st.duty = [100.0, 100.0];
        st.last_pwm = None;
        return;
    };
    let cpu_c = st.hw.cpu_temp_c();
    st.cpu_c = cpu_c;
    let Some(cpu) = cpu_c else {
        // Blind: never guess, go to max.
        if let Err(e) = st.hw.set_fans_max() {
            error!("cannot read CPU temperature and cannot set max fans: {e:#}");
        }
        st.duty = [100.0, 100.0];
        st.last_pwm = None;
        return;
    };
    let (ec, eg) = (st.settings.emergency_cpu_c, st.settings.emergency_gpu_c);
    // Awake-but-unreadable is treated as an emergency, never as cold.
    let gpu = if st.gpu_failed { Some(eg as f32) } else { st.gpu.as_ref().map(|g| g.temp_c).filter(|t| t.is_finite()) };

    if profile.fans.mode == FanMode::Max && st.manual_fans.is_none() {
        st.duty = [100.0, 100.0];
        if let Err(e) = st.hw.set_fans_max() {
            warn!("max fans: {e:#}");
        }
        st.last_pwm = None;
        return;
    }

    let mut duty = st.duty;
    if let Some(manual) = st.manual_fans {
        // Manual dials: applied immediately, but the emergency limits still
        // force full speed (also when the GPU is awake but unreadable).
        let hot = cpu >= ec as f32 || gpu.is_some_and(|g| g >= eg as f32);
        duty = if hot {
            [100.0, 100.0]
        } else if st.settings.manual_fans_floor {
            // Safe manual: the manual speed is a floor, the curve may go higher.
            let target = profile.fans.targets(cpu, gpu, ec, eg);
            [manual[0].max(target[0]), manual[1].max(target[1])]
        } else {
            manual
        };
    } else {
        let target = profile.fans.targets(cpu, gpu, ec, eg);
        for i in 0..2 {
            duty[i] = if target[i] >= duty[i] { target[i] } else { (duty[i] - RAMP_DOWN_PER_S).max(target[i]) };
        }
    }
    st.duty = duty;
    let pwm = [duty_to_pwm(duty[0]), duty_to_pwm(duty[1])];
    // The kernel keeps manual mode alive past the firmware's 120 s timeout;
    // re-write only on change, or if something (resume, Fn key) reset mode.
    let mode_ok = st.hw.fan_mode_raw().as_deref() == Some("1");
    if st.last_pwm != Some(pwm) || !mode_ok {
        match st.hw.set_fans_pwm(&pwm) {
            Ok(()) => st.last_pwm = Some(pwm),
            Err(e) => {
                error!("setting fans: {e:#}; falling back to max");
                let _ = st.hw.set_fans_max();
                st.last_pwm = None;
            }
        }
    }
}

fn power_limits(sh: &Shared, tick: u64) {
    let mut st = sh.lock();
    let now = Instant::now();
    let due = st.pl_reassert.iter().any(|t| *t <= now);
    st.pl_reassert.retain(|t| *t > now);
    if st.hw.power_limits.is_none() {
        return;
    }
    let Some(p) = sh.active_profile(&st) else { return };
    let custom = sh.wanted_power_limit(&st, &p).is_some();
    if due || (custom && tick % 30 == 0) {
        // Forced: the firmware may have reset limits without us knowing.
        sh.apply_power_limit(&mut st, &p, true);
    } else if tick % 5 == 0 {
        // Cheap check, e.g. battery fell below the threshold.
        sh.apply_power_limit(&mut st, &p, false);
    }
}

/// Re-apply the profile if something else (tuned, a resume, the firmware)
/// changed platform profile or CPU policy behind our back.
fn repair_drift(sh: &Shared) {
    let mut st = sh.lock();
    let Some(p) = sh.active_profile(&st) else { return };
    let platform_ok = st.hw.platform().map(|v| v == p.platform.sysfs()).unwrap_or(true);
    let cpu_ok = st
        .hw
        .cpu_state()
        .map(|c| {
            (c.boost == p.cpu.boost || st.hw.boost.is_none())
                // allow ~2 % slack for kHz rounding
                && c.max_mhz + 100 >= st.hw.effective_max_mhz(p.cpu.max_mhz).min(if p.cpu.boost { u32::MAX } else { c.max_mhz + 100 })
        })
        .unwrap_or(true);
    if !platform_ok || !cpu_ok {
        warn!("settings drifted (platform ok: {platform_ok}, cpu ok: {cpu_ok}); re-applying {}", p.id);
        let reason = st.reason.clone();
        sh.apply_locked(&mut st, &p, &reason);
    }
}

/// Fan control and the CPU sensor are safety-critical: look for them every
/// second while missing (hp_wmi/k10temp may load after us), and every 30 s
/// verify the hwmon paths still point at the right devices (a driver reload
/// can renumber hwmonN).
fn reprobe_critical(sh: &Shared, tick: u64) {
    let mut st = sh.lock();
    let stale = |p: &Option<std::path::PathBuf>, name: &str, depth: usize| {
        p.as_ref()
            .map(|p| {
                let dir = (0..depth).fold(p.clone(), |d, _| d.parent().map(|x| x.to_path_buf()).unwrap_or(d));
                kestrel_core::sysfs::read(&dir.join("name")).map(|n| n != name).unwrap_or(true)
            })
            .unwrap_or(true)
    };
    let check = tick % 30 == 0;
    if st.hw.fan_hwmon.is_none() || (check && stale(&st.hw.fan_hwmon, "hp", 0)) {
        let fresh = kestrel_core::hw::Hardware::probe();
        if fresh.fan_hwmon != st.hw.fan_hwmon {
            info!("fan control device: {:?}", fresh.fan_hwmon);
            st.hw.fan_hwmon = fresh.fan_hwmon;
            st.hw.fan_count = fresh.fan_count;
            st.last_pwm = None;
        }
    }
    if st.hw.cpu_temp.is_none()
        || (check && stale(&st.hw.cpu_temp, "k10temp", 1) && stale(&st.hw.cpu_temp, "coretemp", 1))
    {
        let fresh = kestrel_core::hw::Hardware::probe();
        if fresh.cpu_temp != st.hw.cpu_temp {
            info!("CPU temperature sensor: {:?}", fresh.cpu_temp);
            st.hw.cpu_temp = fresh.cpu_temp;
        }
    }
}

/// Pick up hardware that appears later (e.g. omen-rgb loaded after boot).
fn reprobe(sh: &Shared) {
    let mut st = sh.lock();
    if st.hw.power_limits.is_none() {
        let fresh = kestrel_core::hw::Hardware::probe();
        if fresh.power_limits.is_some() {
            info!("CPU power-limit control appeared");
            st.hw.power_limits = fresh.power_limits;
            st.pl_reassert.push(Instant::now());
        }
    }
    if st.hw.rgb.is_none() {
        let fresh = kestrel_core::hw::Hardware::probe();
        if fresh.rgb.is_some() {
            info!("keyboard lighting appeared ({} zones)", fresh.rgb_zones);
            st.hw.rgb = fresh.rgb;
            st.hw.rgb_zones = fresh.rgb_zones;
            st.lighting_dirty = true;
        }
    }
}

pub async fn lighting_loop(sh: Arc<Shared>) {
    let start = Instant::now();
    let mut last: Option<[Rgb; 4]> = None;
    let mut backlight: Option<bool> = None;
    loop {
        let (hw, l, hot, level, streamed, dirty) = {
            let mut st = sh.lock();
            let dirty = std::mem::take(&mut st.lighting_dirty);
            let hot = st.cpu_c.unwrap_or(40.0).max(st.gpu.as_ref().map(|g| g.temp_c).unwrap_or(0.0));
            let streamed = st.streamed_zones.filter(|(_, t)| t.elapsed() < Duration::from_secs(2)).map(|(z, _)| z);
            (st.hw.clone(), sh.lighting(&st), hot, st.audio_level, streamed, dirty)
        };
        if dirty {
            last = None;
            backlight = None;
        }
        if hw.rgb.is_none() || hw.rgb_zones == 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        if backlight != Some(l.on) {
            if let Err(e) = hw.set_backlight(l.on) {
                warn!("backlight: {e:#}");
            }
            backlight = Some(l.on);
        }
        let animated = lighting::is_animated(&l.effect);
        if l.on {
            let frame = match (&l.effect, streamed) {
                // Audio frames are produced by the session agent.
                (Effect::Audio { .. }, Some(z)) => z,
                _ => lighting::render(&l, start.elapsed().as_millis() as u64, hot, level),
            };
            if last != Some(frame) {
                if let Err(e) = hw.set_keyboard(&frame) {
                    warn!("keyboard: {e:#}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                last = Some(frame);
                sh.lock().last_frame = Some(frame);
            }
        }
        let wait = if l.on && animated { lighting::FRAME_MS } else { 250 };
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}
