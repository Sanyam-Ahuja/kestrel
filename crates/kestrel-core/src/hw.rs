//! Hardware discovery and access. Everything is probed at runtime so the same
//! binary degrades gracefully on other OMEN/Victus models: a missing feature
//! is simply `None`.
//!
//! Interfaces used (all stock kernel, except `omen-rgb` which is our own
//! lighting-only module):
//!   hwmon "hp"            pwm1_enable (0 max, 1 manual, 2 firmware auto), pwm1 (CPU fan), pwm2 (GPU fan)
//!   platform_profile      low-power / balanced / performance (gates GPU Dynamic Boost)
//!   cpufreq policies      scaling_{min,max}_freq, scaling_governor, energy_performance_preference
//!   cpufreq/boost
//!   hp-wmi/gpu_mux_mode
//!   omen-rgb              zone_colors, backlight, zone_count

use crate::profile::{Epp, Platform, Rgb};
use crate::sysfs;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PWM_MAX_MODE: &str = "0";

/// PID of a timed-out `nvidia-smi` that hasn't exited yet (0 = none).
static STUCK_QUERY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub const PWM_MANUAL: &str = "1";

#[derive(Debug, Clone)]
pub struct Hardware {
    pub fan_hwmon: Option<PathBuf>,
    pub fan_count: usize,
    pub cpu_temp: Option<PathBuf>,
    pub dgpu_pci: Option<PathBuf>,
    pub platform_profile: Option<PathBuf>,
    pub platform_choices: Vec<String>,
    pub cpu_policies: Vec<PathBuf>,
    pub cpu_hw_min_khz: u64,
    pub cpu_hw_max_khz: u64,
    pub epp_supported: bool,
    pub boost: Option<PathBuf>,
    pub mux: Option<PathBuf>,
    pub rgb: Option<PathBuf>,
    pub rgb_zones: usize,
    /// omen-power module: CPU PL1/PL2 via firmware.
    pub power_limits: Option<PathBuf>,
    pub ac_online: Option<PathBuf>,
    pub battery: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub fans: usize,
    pub fan_manual: bool,
    pub cpu_temp: bool,
    pub dgpu: bool,
    pub platform_profiles: Vec<String>,
    pub cpu_min_mhz: u32,
    pub cpu_max_mhz: u32,
    pub epp: bool,
    pub boost: bool,
    pub gpu_mux: bool,
    pub rgb_zones: usize,
    pub power_limits: bool,
    pub battery: bool,
}

fn exists(p: PathBuf) -> Option<PathBuf> {
    p.exists().then_some(p)
}

fn find_dir(base: &str, pred: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(base)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| pred(p))
        .collect();
    v.sort();
    v.into_iter().next()
}

impl Hardware {
    pub fn probe() -> Hardware {
        let fan_hwmon = sysfs::hwmon_by_name("hp").filter(|p| p.join("pwm1_enable").exists());
        let fan_count = fan_hwmon
            .as_ref()
            .map(|h| (1..=4).filter(|i| h.join(format!("fan{i}_input")).exists()).count())
            .unwrap_or(0);
        let cpu_temp = sysfs::hwmon_by_name("k10temp")
            .or_else(|| sysfs::hwmon_by_name("coretemp"))
            .and_then(|h| exists(h.join("temp1_input")));

        // NVIDIA display controller: vendor 0x10de, class 0x03xxxx.
        let dgpu_pci = find_dir("/sys/bus/pci/devices", |p| {
            sysfs::read(&p.join("vendor")).map(|v| v == "0x10de").unwrap_or(false)
                && sysfs::read(&p.join("class")).map(|c| c.starts_with("0x03")).unwrap_or(false)
        });

        let platform_profile = exists(PathBuf::from("/sys/firmware/acpi/platform_profile"));
        let platform_choices = sysfs::read(Path::new("/sys/firmware/acpi/platform_profile_choices"))
            .map(|s| s.split_whitespace().map(String::from).collect())
            .unwrap_or_default();

        let mut cpu_policies: Vec<PathBuf> = std::fs::read_dir("/sys/devices/system/cpu/cpufreq")
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.file_name().map(|n| n.to_string_lossy().starts_with("policy")).unwrap_or(false))
                    .collect()
            })
            .unwrap_or_default();
        cpu_policies.sort();
        let p0 = cpu_policies.first().cloned().unwrap_or_default();
        let cpu_hw_min_khz = sysfs::read_i64(&p0.join("cpuinfo_min_freq")).unwrap_or(0) as u64;
        // cpuinfo_max_freq drops to the base clock while boost is off, so
        // also consult amd_pstate_max_freq (the boost ceiling) and take the max.
        let cpu_hw_max_khz = ["cpuinfo_max_freq", "amd_pstate_max_freq"]
            .iter()
            .filter_map(|f| sysfs::read_i64(&p0.join(f)).ok())
            .max()
            .unwrap_or(0) as u64;
        let epp_supported = p0.join("energy_performance_preference").exists();
        let boost = exists(PathBuf::from("/sys/devices/system/cpu/cpufreq/boost"));

        let mux = exists(PathBuf::from("/sys/devices/platform/hp-wmi/gpu_mux_mode"));
        let rgb = exists(PathBuf::from("/sys/devices/platform/omen-rgb"));
        let rgb_zones = rgb
            .as_ref()
            .and_then(|r| sysfs::read_i64(&r.join("zone_count")).ok())
            .unwrap_or(0) as usize;

        let power_limits = exists(PathBuf::from("/sys/devices/platform/omen-power/cpu_pl"));
        let ps_of_type = |t: &str| {
            find_dir("/sys/class/power_supply", |p| sysfs::read(&p.join("type")).map(|v| v == t).unwrap_or(false))
        };
        let ac_online = ps_of_type("Mains").and_then(|p| exists(p.join("online")));
        let battery = ps_of_type("Battery");

        Hardware {
            fan_hwmon,
            fan_count,
            cpu_temp,
            dgpu_pci,
            platform_profile,
            platform_choices,
            cpu_policies,
            cpu_hw_min_khz,
            cpu_hw_max_khz,
            epp_supported,
            boost,
            mux,
            rgb,
            rgb_zones,
            power_limits,
            ac_online,
            battery,
        }
    }

    pub fn capabilities(&self) -> Capabilities {
        Capabilities {
            fans: self.fan_count,
            fan_manual: self.fan_hwmon.as_ref().map(|h| h.join("pwm1").exists()).unwrap_or(false),
            cpu_temp: self.cpu_temp.is_some(),
            dgpu: self.dgpu_pci.is_some(),
            platform_profiles: self.platform_choices.clone(),
            cpu_min_mhz: (self.cpu_hw_min_khz / 1000) as u32,
            cpu_max_mhz: (self.cpu_hw_max_khz / 1000) as u32,
            epp: self.epp_supported,
            boost: self.boost.is_some(),
            gpu_mux: self.mux.is_some(),
            rgb_zones: self.rgb_zones,
            power_limits: self.power_limits.is_some(),
            battery: self.battery.is_some(),
        }
    }

    // ---------- sensors ----------

    pub fn cpu_temp_c(&self) -> Option<f32> {
        let p = self.cpu_temp.as_ref()?;
        sysfs::read_i64(p).ok().map(|m| m as f32 / 1000.0)
    }

    /// Runtime PM state of the dGPU ("active", "suspended", ...).
    pub fn dgpu_state(&self) -> Option<String> {
        sysfs::read(&self.dgpu_pci.as_ref()?.join("power/runtime_status")).ok()
    }

    /// Only a positively "suspended" GPU counts as asleep (cold). Anything
    /// else (active, resuming, unsupported runtime PM, unreadable) may be hot.
    pub fn dgpu_asleep(&self) -> bool {
        self.dgpu_state().as_deref() == Some("suspended")
    }

    /// GPU telemetry. Never wakes the GPU: returns `Asleep` without
    /// querying when it is suspended. `nvidia-smi` gets a hard 3 s timeout so
    /// a driver hang can never stall the fan loop.
    pub fn gpu_read(&self) -> GpuRead {
        if self.dgpu_pci.is_none() {
            return GpuRead::Absent;
        }
        // If an earlier query is still stuck in the driver, a new one would
        // just get stuck too (and each stuck process pins the GPU). Wait for
        // the old one instead of piling up more.
        let stuck = STUCK_QUERY.load(std::sync::atomic::Ordering::Relaxed);
        if stuck != 0 {
            if Path::new(&format!("/proc/{stuck}")).exists() {
                return GpuRead::Failed;
            }
            STUCK_QUERY.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        match self.dgpu_state().as_deref() {
            Some("suspended") => return GpuRead::Asleep,
            Some("active" | "resuming" | "suspending" | "unsupported") => {}
            _ => return GpuRead::Failed, // unknown state: assume hot
        }
        let child = Command::new("nvidia-smi")
            .args([
                "--query-gpu=temperature.gpu,power.draw,enforced.power.limit,clocks.gr,utilization.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return GpuRead::Failed };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20))
                }
                _ => {
                    // A process stuck in the driver may not die promptly:
                    // never block on it here; reap it on a throwaway thread.
                    let _ = child.kill();
                    STUCK_QUERY.store(child.id(), std::sync::atomic::Ordering::Relaxed);
                    std::thread::spawn(move || {
                        let _ = child.wait();
                        STUCK_QUERY.store(0, std::sync::atomic::Ordering::Relaxed);
                    });
                    return GpuRead::Failed;
                }
            }
        }
        let mut out = String::new();
        if let Some(mut so) = child.stdout.take() {
            use std::io::Read;
            let _ = so.read_to_string(&mut out);
        }
        let f: Vec<f32> = out
            .lines()
            .next()
            .unwrap_or("")
            .split(',')
            .map(|x| x.trim().parse().unwrap_or(f32::NAN))
            .collect();
        if f.len() != 5 || !f[0].is_finite() {
            return GpuRead::Failed;
        }
        GpuRead::Ok(GpuTelemetry { temp_c: f[0], power_w: f[1], power_limit_w: f[2], clock_mhz: f[3], util_pct: f[4] })
    }

    pub fn fan_rpm(&self) -> Vec<u32> {
        let Some(h) = &self.fan_hwmon else { return vec![] };
        (1..=self.fan_count)
            .map(|i| sysfs::read_i64(&h.join(format!("fan{i}_input"))).unwrap_or(0) as u32)
            .collect()
    }

    pub fn on_ac(&self) -> bool {
        match &self.ac_online {
            Some(p) => sysfs::read(p).map(|v| v == "1").unwrap_or(true),
            None => true,
        }
    }

    pub fn battery(&self) -> Option<BatteryInfo> {
        let b = self.battery.as_ref()?;
        let r = |n: &str| sysfs::read_i64(&b.join(n)).ok();
        Some(BatteryInfo {
            percent: r("capacity").map(|v| v.clamp(0, 100) as u8),
            status: sysfs::read(&b.join("status")).unwrap_or_default(),
            power_w: r("power_now").map(|uw| uw as f32 / 1e6).unwrap_or(0.0),
            energy_wh: r("energy_now").map(|v| v as f32 / 1e6).unwrap_or(0.0),
            energy_full_wh: r("energy_full").map(|v| v as f32 / 1e6).unwrap_or(0.0),
        })
    }

    // ---------- fans ----------

    fn hwmon(&self) -> Result<&PathBuf> {
        self.fan_hwmon.as_ref().context("no HP fan hwmon")
    }

    pub fn fan_mode_raw(&self) -> Option<String> {
        sysfs::read(&self.fan_hwmon.as_ref()?.join("pwm1_enable")).ok()
    }

    pub fn set_fans_max(&self) -> Result<()> {
        sysfs::write_if_changed(&self.hwmon()?.join("pwm1_enable"), PWM_MAX_MODE)
    }

    /// Set manual duty for each fan (pwm1 = CPU fan, pwm2 = GPU fan).
    pub fn set_fans_pwm(&self, pwm: &[u8]) -> Result<()> {
        let h = self.hwmon()?;
        sysfs::write_if_changed(&h.join("pwm1_enable"), PWM_MANUAL)?;
        for (i, v) in pwm.iter().enumerate().take(self.fan_count.max(1)) {
            let p = h.join(format!("pwm{}", i + 1));
            if p.exists() {
                sysfs::write(&p, &v.to_string())?;
            }
        }
        Ok(())
    }

    // ---------- power ----------

    pub fn platform(&self) -> Option<String> {
        sysfs::read(self.platform_profile.as_ref()?).ok()
    }

    pub fn set_platform(&self, p: Platform) -> Result<()> {
        let path = self.platform_profile.as_ref().context("no platform_profile")?;
        if !self.platform_choices.iter().any(|c| c == p.sysfs()) {
            bail!("platform profile {} not offered by firmware", p.sysfs());
        }
        sysfs::write_if_changed(path, p.sysfs())
    }

    /// Apply CPU policy to every cpufreq policy. Order matters: EPP is only
    /// writable under the `powersave` governor in amd-pstate active mode, and
    /// min/max must be written so that min ≤ max at every step.
    pub fn set_cpu(&self, boost: bool, epp: Epp, min_mhz: Option<u32>, max_mhz: Option<u32>) -> Result<()> {
        let hw_min = self.cpu_hw_min_khz;
        let hw_max = self.cpu_hw_max_khz;
        if let Some(b) = &self.boost {
            sysfs::write_if_changed(b, if boost { "1" } else { "0" })?;
        }
        let freqs_known = hw_max > 0 && hw_min <= hw_max;
        let (min, max) = if freqs_known {
            let clamp = |mhz: u32| (mhz as u64 * 1000).clamp(hw_min, hw_max);
            let min = min_mhz.map(clamp).unwrap_or(hw_min);
            (min, max_mhz.map(clamp).unwrap_or(hw_max).max(min))
        } else {
            (0, 0)
        };
        // Apply to every policy even if one fails; report the first error.
        let mut first_err: Option<anyhow::Error> = None;
        let mut note = |r: Result<()>| {
            if let Err(e) = r {
                first_err.get_or_insert(e);
            }
        };
        for pol in &self.cpu_policies {
            if freqs_known {
                // Widen first, then narrow, so the kernel never sees min > max.
                note(sysfs::write(&pol.join("scaling_max_freq"), &hw_max.to_string()));
                note(sysfs::write(&pol.join("scaling_min_freq"), &min.to_string()));
                note(sysfs::write(&pol.join("scaling_max_freq"), &max.to_string()));
            }
            if self.epp_supported {
                let gov = pol.join("scaling_governor");
                if epp == Epp::Performance {
                    note(sysfs::write_if_changed(&gov, "performance"));
                } else {
                    note(sysfs::write_if_changed(&gov, "powersave"));
                    note(sysfs::write_if_changed(&pol.join("energy_performance_preference"), epp.sysfs()));
                }
            }
        }
        // Enabling boost raises the policy ceiling asynchronously, so an
        // early max write can be clamped (seen: 3801 instead of 5137 MHz).
        // Verify and retry briefly (only meaningful with boost on).
        if freqs_known && boost {
            for _ in 0..10 {
                let short: Vec<&PathBuf> = self
                    .cpu_policies
                    .iter()
                    .filter(|p| sysfs::read_i64(&p.join("scaling_max_freq")).map(|v| (v as u64) < max).unwrap_or(false))
                    .collect();
                if short.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                for pol in short {
                    let _ = sysfs::write(&pol.join("scaling_max_freq"), &max.to_string());
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Max frequency (MHz) the profile should allow, after clamping.
    pub fn effective_max_mhz(&self, max_mhz: Option<u32>) -> u32 {
        let hw_max = (self.cpu_hw_max_khz / 1000) as u32;
        max_mhz.map(|m| m.min(hw_max)).unwrap_or(hw_max)
    }

    pub fn cpu_freqs_mhz(&self) -> Vec<u32> {
        self.cpu_policies
            .iter()
            .filter_map(|p| sysfs::read_i64(&p.join("scaling_cur_freq")).ok())
            .map(|k| (k / 1000) as u32)
            .collect()
    }

    pub fn cpu_state(&self) -> Option<CpuState> {
        let p = self.cpu_policies.first()?;
        let r = |n: &str| sysfs::read(&p.join(n)).ok();
        Some(CpuState {
            governor: r("scaling_governor").unwrap_or_default(),
            epp: r("energy_performance_preference").unwrap_or_default(),
            min_mhz: r("scaling_min_freq").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) as u32 / 1000,
            max_mhz: r("scaling_max_freq").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) as u32 / 1000,
            boost: self.boost.as_ref().and_then(|b| sysfs::read(b).ok()).map(|v| v == "1").unwrap_or(false),
        })
    }

    /// None = firmware default. `force` re-sends even if unchanged (the
    /// firmware resets limits on power-source events without telling us).
    pub fn set_power_limit(&self, pl: Option<crate::profile::PowerLimit>, force: bool) -> Result<()> {
        let p = self.power_limits.as_ref().context("omen-power module not loaded")?;
        let v = match pl {
            Some(l) => format!("{} {}", l.pl1_w, l.pl2_w),
            None => "default".into(),
        };
        if force { sysfs::write(p, &v) } else { sysfs::write_if_changed(p, &v) }
    }

    pub fn power_limit(&self) -> Option<String> {
        sysfs::read(self.power_limits.as_ref()?).ok()
    }

    // ---------- GPU mux ----------

    pub fn mux(&self) -> Option<String> {
        sysfs::read(self.mux.as_ref()?).ok()
    }

    pub fn set_mux(&self, value: &str) -> Result<()> {
        if value != "0" && value != "1" {
            bail!("mux value must be 0 or 1");
        }
        sysfs::write(self.mux.as_ref().context("no gpu_mux_mode")?, value)
    }

    // ---------- keyboard ----------

    pub fn set_keyboard(&self, zones: &[Rgb]) -> Result<()> {
        let r = self.rgb.as_ref().context("omen-rgb module not loaded")?;
        let n = self.rgb_zones;
        if n == 0 {
            bail!("keyboard has no RGB zones");
        }
        let s: Vec<String> = (0..n).map(|i| zones.get(i).copied().unwrap_or(Rgb([0, 0, 0])).hex()).collect();
        sysfs::write(&r.join("zone_colors"), &s.join(" "))
    }

    pub fn keyboard_colors(&self) -> Vec<Rgb> {
        let Some(r) = &self.rgb else { return vec![] };
        sysfs::read(&r.join("zone_colors"))
            .map(|s| s.split_whitespace().filter_map(Rgb::parse).collect())
            .unwrap_or_default()
    }

    pub fn set_backlight(&self, on: bool) -> Result<()> {
        let r = self.rgb.as_ref().context("omen-rgb module not loaded")?;
        sysfs::write_if_changed(&r.join("backlight"), if on { "1" } else { "0" })
    }
}

#[derive(Debug, Clone)]
pub enum GpuRead {
    /// No NVIDIA GPU on this machine.
    Absent,
    /// Runtime-suspended: cold by definition, not queried.
    Asleep,
    /// Awake but the query failed or timed out: must be treated as hot.
    Failed,
    Ok(GpuTelemetry),
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuTelemetry {
    pub temp_c: f32,
    pub power_w: f32,
    pub power_limit_w: f32,
    pub clock_mhz: f32,
    pub util_pct: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatteryInfo {
    /// None if unreadable.
    pub percent: Option<u8>,
    pub status: String,
    pub power_w: f32,
    pub energy_wh: f32,
    pub energy_full_wh: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuState {
    pub governor: String,
    pub epp: String,
    pub min_mhz: u32,
    pub max_mhz: u32,
    pub boost: bool,
}
