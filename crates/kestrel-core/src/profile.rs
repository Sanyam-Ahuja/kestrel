//! Profiles: everything a power mode controls, plus the built-in defaults.

use crate::curve::FanCurve;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    LowPower,
    Balanced,
    Performance,
}

impl Platform {
    pub fn sysfs(self) -> &'static str {
        match self {
            Platform::LowPower => "low-power",
            Platform::Balanced => "balanced",
            Platform::Performance => "performance",
        }
    }
}

/// amd-pstate / intel_pstate energy-performance preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Epp {
    Performance,
    BalancePerformance,
    BalancePower,
    Power,
}

impl Epp {
    pub fn sysfs(self) -> &'static str {
        match self {
            Epp::Performance => "performance",
            Epp::BalancePerformance => "balance_performance",
            Epp::BalancePower => "balance_power",
            Epp::Power => "power",
        }
    }
}

/// CPU package power limits in watts, set through HP's firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerLimit {
    /// Sustained limit.
    pub pl1_w: u8,
    /// Short-burst limit (≥ PL1).
    pub pl2_w: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    pub boost: bool,
    pub epp: Epp,
    /// None = hardware minimum (lets the CPU idle as low as it can).
    pub min_mhz: Option<u32>,
    /// None = hardware maximum.
    pub max_mhz: Option<u32>,
    /// Power limits on AC. None = firmware default.
    #[serde(default)]
    pub pl_ac: Option<PowerLimit>,
    /// Power limits on battery. None = firmware default (25 W on 8BCD).
    #[serde(default)]
    pub pl_battery: Option<PowerLimit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanMode {
    /// Daemon-driven temperature curves.
    Curve,
    /// Both fans at full speed.
    Max,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fans {
    pub mode: FanMode,
    pub cpu: FanCurve,
    pub gpu: FanCurve,
    /// Heatpipes are shared, so each fan also helps the other chip:
    /// CPU temperature → minimum GPU-fan duty.
    pub cpu_assist: FanCurve,
    /// GPU temperature → minimum CPU-fan duty.
    pub gpu_assist: FanCurve,
}

impl Fans {
    /// Target duty (percent) for [CPU fan, GPU fan]. `gpu_c` is None when the
    /// dGPU is asleep (cold). Emergency limits force both fans to 100 %.
    pub fn targets(&self, cpu_c: f32, gpu_c: Option<f32>, emergency_cpu: u8, emergency_gpu: u8) -> [f32; 2] {
        let g = gpu_c.unwrap_or(0.0);
        if self.mode == FanMode::Max || cpu_c >= emergency_cpu as f32 || g >= emergency_gpu as f32 {
            return [100.0, 100.0];
        }
        let cpu_fan = self.cpu.duty_at(cpu_c).max(self.gpu_assist.duty_at(g));
        let gpu_fan = self.gpu.duty_at(g).max(self.cpu_assist.duty_at(cpu_c));
        [cpu_fan, gpu_fan]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dgpu {
    /// Leave the NVIDIA GPU available.
    On,
    /// Keep it asleep: the daemon never wakes it, and low-power helpers
    /// are applied.
    Sleep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub [u8; 3]);

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("#{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2]))
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgb::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("bad colour {s:?}")))
    }
}

impl Rgb {
    pub fn parse(s: &str) -> Option<Rgb> {
        let h = s.trim().trim_start_matches('#');
        if h.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        Some(Rgb([(v >> 16) as u8, (v >> 8) as u8, v as u8]))
    }
    pub fn hex(self) -> String {
        format!("{:02x}{:02x}{:02x}", self.0[0], self.0[1], self.0[2])
    }
    pub fn scale(self, f: f32) -> Rgb {
        let f = f.clamp(0.0, 1.0);
        Rgb(self.0.map(|c| (c as f32 * f).round() as u8))
    }
    pub fn lerp(self, o: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let mut out = [0u8; 3];
        for i in 0..3 {
            out[i] = (self.0[i] as f32 + (o.0[i] as f32 - self.0[i] as f32) * t).round() as u8;
        }
        Rgb(out)
    }
}

/// Keyboard zones in firmware order (verified on 8BCD): right, middle, left, WASD.
pub const ZONE_NAMES: [&str; 4] = ["right", "middle", "left", "wasd"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    /// Fixed colour per zone: [right, middle, left, wasd].
    Static { zones: [Rgb; 4] },
    /// All zones pulse; WASD optionally holds its own colour.
    Breathing { color: Rgb, period_ms: u32, wasd: Option<Rgb> },
    /// Hue rotation across all zones.
    Cycle { period_ms: u32, wasd: Option<Rgb> },
    /// Hue wave travelling left → right.
    Wave { period_ms: u32, wasd: Option<Rgb> },
    /// Colour follows the hottest chip (cool → hot).
    Thermal { cool: Rgb, hot: Rgb, cool_c: u8, hot_c: u8 },
    /// Reacts to sound. Colours are streamed by the user-session agent
    /// (which can hear the desktop audio); the daemon just relays them.
    Audio { low: Rgb, high: Rgb, wasd: Option<Rgb> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lighting {
    pub on: bool,
    /// 0..=100, applied in software to the colours.
    pub brightness: u8,
    pub effect: Effect,
}

impl Default for Lighting {
    fn default() -> Self {
        // The colours the user had set in Windows.
        let z = ["0f84fa", "710ffa", "f9350f", "faac0f"].map(|h| Rgb::parse(h).unwrap());
        Lighting { on: true, brightness: 100, effect: Effect::Static { zones: z } }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Ac,
    Battery,
    Any,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Which power source this profile is meant for (UI grouping only).
    pub source: Source,
    pub platform: Platform,
    pub cpu: Cpu,
    pub fans: Fans,
    pub dgpu: Dgpu,
    /// Panel refresh rate; applied by the user-session agent. None = leave.
    pub refresh_hz: Option<u32>,
    /// Keyboard override for this profile. None = use global lighting.
    pub lighting: Option<Lighting>,
}

impl Profile {
    pub fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || !self.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("id must be non-empty [a-z0-9-_]".into());
        }
        self.fans.cpu.validate()?;
        self.fans.gpu.validate()?;
        self.fans.cpu_assist.validate()?;
        self.fans.gpu_assist.validate()?;
        if let (Some(a), Some(b)) = (self.cpu.min_mhz, self.cpu.max_mhz) {
            if a > b {
                return Err("min_mhz must be ≤ max_mhz".into());
            }
        }
        for pl in [self.cpu.pl_ac, self.cpu.pl_battery].into_iter().flatten() {
            if pl.pl1_w < 5 || pl.pl2_w < pl.pl1_w || pl.pl2_w > 90 {
                return Err("power limits: 5 ≤ PL1 ≤ PL2 ≤ 90 W".into());
            }
        }
        Ok(())
    }
}

fn curve(p: &[(u8, u8)]) -> FanCurve {
    FanCurve::new(p)
}

/// Built-in profiles. Curves are deliberately skewed toward cooling:
/// the user prefers a cool laptop over a silent one.
pub fn builtins() -> Vec<Profile> {
    // Every curve reaches 100 % by ~80 °C: the user prefers a cool laptop.
    // Assist: at CPU 80 °C the GPU fan joins at 50 %, at 90 °C both are 100 %.
    let assist_c = curve(&[(65, 0), (72, 30), (80, 50), (86, 75), (90, 100)]);
    let assist_g = curve(&[(60, 0), (68, 40), (74, 70), (78, 100)]);
    let fans = |cpu: &[(u8, u8)], gpu: &[(u8, u8)], ac: &FanCurve, ag: &FanCurve| Fans {
        mode: FanMode::Curve,
        cpu: curve(cpu),
        gpu: curve(gpu),
        cpu_assist: ac.clone(),
        gpu_assist: ag.clone(),
    };
    let turbo = fans(
        &[(40, 35), (50, 45), (60, 60), (68, 78), (74, 92), (78, 100)],
        &[(40, 35), (50, 45), (60, 60), (66, 78), (71, 92), (75, 100)],
        &curve(&[(60, 0), (70, 35), (78, 55), (85, 80), (90, 100)]),
        &curve(&[(58, 0), (66, 45), (72, 75), (76, 100)]),
    );
    let balanced = fans(
        &[(40, 30), (50, 40), (60, 55), (68, 72), (74, 88), (78, 100)],
        &[(40, 30), (50, 40), (60, 55), (67, 72), (72, 88), (76, 100)],
        &assist_c,
        &assist_g,
    );
    let quiet = fans(
        &[(45, 22), (55, 30), (65, 45), (72, 65), (77, 85), (80, 100)],
        &[(45, 22), (55, 30), (65, 45), (70, 65), (75, 85), (78, 100)],
        &assist_c,
        &assist_g,
    );
    let batt = fans(
        &[(50, 18), (60, 28), (70, 48), (76, 72), (80, 100)],
        &[(50, 18), (60, 28), (68, 48), (74, 72), (78, 100)],
        &assist_c,
        &assist_g,
    );

    vec![
        Profile {
            id: "turbo".into(),
            name: "Turbo".into(),
            description: "Games and local models. Full boost, 120 W GPU, aggressive fans.".into(),
            source: Source::Ac,
            platform: Platform::Performance,
            // On battery the firmware caps the CPU at 25 W; Turbo lifts it.
            cpu: Cpu {
                boost: true,
                epp: Epp::Performance,
                min_mhz: None,
                max_mhz: None,
                pl_ac: None,
                pl_battery: Some(PowerLimit { pl1_w: 45, pl2_w: 54 }),
            },
            fans: turbo,
            dgpu: Dgpu::On,
            refresh_hz: Some(165),
            lighting: None,
        },
        Profile {
            id: "balanced".into(),
            name: "Balanced".into(),
            description: "Everyday use on AC. Boosts when work needs it.".into(),
            source: Source::Ac,
            platform: Platform::Balanced,
            cpu: Cpu { boost: true, epp: Epp::BalancePerformance, min_mhz: None, max_mhz: None, pl_ac: None, pl_battery: None },
            fans: balanced,
            dgpu: Dgpu::On,
            refresh_hz: Some(165),
            lighting: None,
        },
        Profile {
            id: "quiet".into(),
            name: "Quiet".into(),
            description: "PDFs, terminals, Claude Code on AC. No pointless boosting.".into(),
            source: Source::Ac,
            platform: Platform::Balanced,
            cpu: Cpu { boost: false, epp: Epp::BalancePower, min_mhz: None, max_mhz: Some(3000), pl_ac: None, pl_battery: None },
            fans: quiet,
            dgpu: Dgpu::Sleep,
            refresh_hz: Some(165),
            lighting: None,
        },
        Profile {
            id: "reader".into(),
            name: "Reader".into(),
            description: "Battery: reading and writing. CPU idles near 400 MHz.".into(),
            source: Source::Battery,
            platform: Platform::LowPower,
            cpu: Cpu { boost: false, epp: Epp::Power, min_mhz: None, max_mhz: Some(1100), pl_ac: None, pl_battery: None },
            fans: batt.clone(),
            dgpu: Dgpu::Sleep,
            refresh_hz: Some(60),
            lighting: None,
        },
        Profile {
            id: "media".into(),
            name: "Media".into(),
            description: "Battery: video and browsing. Scales up to 2 GHz.".into(),
            source: Source::Battery,
            platform: Platform::LowPower,
            cpu: Cpu { boost: false, epp: Epp::Power, min_mhz: None, max_mhz: Some(2000), pl_ac: None, pl_battery: None },
            fans: batt.clone(),
            dgpu: Dgpu::Sleep,
            refresh_hz: Some(60),
            lighting: None,
        },
        Profile {
            id: "battery".into(),
            name: "Battery Balanced".into(),
            description: "Battery: heavier work without boost.".into(),
            source: Source::Battery,
            platform: Platform::LowPower,
            cpu: Cpu { boost: false, epp: Epp::BalancePower, min_mhz: None, max_mhz: Some(3000), pl_ac: None, pl_battery: None },
            fans: batt.clone(),
            dgpu: Dgpu::Sleep,
            refresh_hz: Some(60),
            lighting: None,
        },
    ]
}

pub fn is_builtin(id: &str) -> bool {
    builtins().iter().any(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn balanced() -> Profile {
        builtins().into_iter().find(|p| p.id == "balanced").unwrap()
    }

    #[test]
    fn user_rule_cpu80_gpu50_and_cpu90_both_max() {
        let f = balanced().fans;
        let [c, g] = f.targets(80.0, None, 92, 85);
        assert_eq!(c, 100.0);
        assert_eq!(g, 50.0);
        let [c, g] = f.targets(90.0, None, 92, 85);
        assert_eq!((c, g), (100.0, 100.0));
    }

    #[test]
    fn emergency_forces_max() {
        let f = builtins().into_iter().find(|p| p.id == "reader").unwrap().fans;
        assert_eq!(f.targets(50.0, Some(86.0), 92, 85), [100.0, 100.0]);
    }

    #[test]
    fn builtins_validate_and_roundtrip() {
        for p in builtins() {
            p.validate().unwrap();
            let s = toml::to_string(&p).unwrap();
            assert_eq!(toml::from_str::<Profile>(&s).unwrap(), p);
        }
    }
}
