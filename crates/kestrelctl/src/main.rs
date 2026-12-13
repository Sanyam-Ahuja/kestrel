//! kestrelctl - command line control for kestreld.

mod agent;
mod gpu_notify;
mod fan;
mod quick;
mod shortcuts;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use kestrel_core::client::DaemonProxy;
use kestrel_core::profile::{Effect, Lighting, Profile, Rgb};
use serde_json::Value;

#[derive(Parser)]
#[command(name = "kestrelctl", about = "Control fans, power modes and keyboard lighting")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Live status (temps, fans, power, profile).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// List profiles.
    Profiles,
    /// Switch to a profile.
    Set { id: String },
    /// Print a profile as TOML (edit it and `kestrelctl save` it back).
    Show { id: String },
    /// Create or update a profile from a TOML file.
    Save { file: String },
    /// Delete a custom profile, or reset an edited built-in.
    Delete { id: String },
    /// Show settings, or change them: `kestrelctl settings battery_delay_s=30`.
    Settings { assignments: Vec<String> },
    /// Keyboard lighting.
    Rgb {
        #[command(subcommand)]
        cmd: RgbCmd,
    },
    /// GPU mode: hybrid or discrete (reboot required).
    Gpu { mode: String },
    /// Session agent: refresh-rate switching and audio-reactive lighting.
    Agent,
    /// Fans, both together: `up`/`down` step 10 % (manual), `auto` returns to
    /// the profile's curves, `set <percent>`, or no action to show the speed.
    Fan {
        #[command(subcommand)]
        cmd: Option<FanArg>,
        /// Also show an on-screen pop-up (what the keyboard shortcuts use).
        #[arg(long)]
        osd: bool,
    },
    /// Power mode: `next` / `prev` cycle the three modes for the current
    /// power source (what GNOME's power menu shows).
    Mode {
        #[command(subcommand)]
        cmd: ModeArg,
        #[arg(long)]
        osd: bool,
    },
    /// Keyboard backlight: `cycle` (off → 25 → 50 → 75 → 100 %), `up`, `down`, `toggle`.
    Kbd {
        #[command(subcommand)]
        cmd: KbdArg,
        #[arg(long)]
        osd: bool,
    },
    /// Keyboard shortcuts for the fans (GNOME): install or remove.
    Shortcuts {
        #[command(subcommand)]
        cmd: ShortcutsCmd,
    },
}

#[derive(Subcommand)]
enum FanArg {
    /// Both fans 10 % faster (switches to manual control).
    Up,
    /// Both fans 10 % slower (switches to manual control).
    Down,
    /// Hand the fans back to the active profile's curves.
    Auto,
    /// Hold both fans at a percentage.
    Set { percent: f64 },
    /// Full speed on; run again to hand the fans back to the mode.
    Max,
}

#[derive(Subcommand)]
enum ModeArg {
    Next,
    Prev,
}

#[derive(Subcommand)]
enum KbdArg {
    Cycle,
    Up,
    Down,
    Toggle,
}

#[derive(Subcommand)]
enum ShortcutsCmd {
    /// Add the shortcuts (defaults: Fn+Alt+Up, Fn+Alt+Down, Fn+Alt+R).
    Install {
        /// GNOME accelerator for "faster", e.g. "<Alt>Page_Up".
        #[arg(long)]
        up: Option<String>,
        #[arg(long)]
        down: Option<String>,
        /// Accelerator for "back to the profile", e.g. "<Alt>r".
        #[arg(long)]
        reset: Option<String>,
    },
    /// Remove Kestrel's shortcuts (your other shortcuts are kept).
    Remove,
}

#[derive(Subcommand)]
enum RgbCmd {
    /// Colours for right, middle, left, WASD (hex). One colour = all zones.
    Static { colors: Vec<String> },
    Breathing {
        color: String,
        #[arg(long, default_value_t = 3000)]
        period: u32,
        #[arg(long)]
        wasd: Option<String>,
    },
    Cycle {
        #[arg(long, default_value_t = 6000)]
        period: u32,
        #[arg(long)]
        wasd: Option<String>,
    },
    Wave {
        #[arg(long, default_value_t = 4000)]
        period: u32,
        #[arg(long)]
        wasd: Option<String>,
    },
    /// Colour follows temperature.
    Thermal {
        #[arg(long, default_value = "00a0ff")]
        cool: String,
        #[arg(long, default_value = "ff1000")]
        hot: String,
    },
    /// React to sound (needs `kestrelctl agent` running in your session).
    Audio {
        #[arg(long, default_value = "1020ff")]
        low: String,
        #[arg(long, default_value = "ff2060")]
        high: String,
        #[arg(long)]
        wasd: Option<String>,
    },
    On,
    Off,
    /// 0-100
    Brightness { value: u8 },
}

fn rgb(s: &str) -> Result<Rgb> {
    Rgb::parse(s).with_context(|| format!("bad colour {s:?} (use rrggbb)"))
}

fn opt_rgb(s: &Option<String>) -> Result<Option<Rgb>> {
    s.as_deref().map(rgb).transpose()
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Cmd::Agent = cli.cmd {
        return agent::run().await;
    }
    // Shortcuts only touch the desktop's settings, not the daemon.
    if let Cmd::Shortcuts { cmd } = cli.cmd {
        return match cmd {
            ShortcutsCmd::Install { up, down, reset } => shortcuts::install(&shortcuts::defaults(up, down, reset)),
            ShortcutsCmd::Remove => shortcuts::remove(),
        };
    }
    let conn = zbus::Connection::system().await?;
    let d = DaemonProxy::new(&conn).await.context("is kestreld running?")?;

    match cli.cmd {
        Cmd::Status { json } => {
            let s: Value = serde_json::from_str(&d.status().await?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print_status(&s);
            }
        }
        Cmd::Profiles => {
            let st: Value = serde_json::from_str(&d.status().await?)?;
            let list: Vec<Value> = serde_json::from_str(&d.profiles().await?)?;
            for p in list {
                let id = p["id"].as_str().unwrap_or("");
                let mark = if st["active"] == p["id"] { "●" } else { " " };
                let tag = match (p["builtin"].as_bool(), p["edited"].as_bool()) {
                    (Some(false), _) => " [custom]",
                    (_, Some(true)) => " [edited]",
                    _ => "",
                };
                println!(
                    "{mark} {id:<10} {:<17} {:<8}{tag}  {}",
                    p["name"].as_str().unwrap_or(""),
                    p["source"].as_str().unwrap_or(""),
                    p["description"].as_str().unwrap_or("")
                );
            }
        }
        Cmd::Set { id } => {
            d.set_profile(&id).await?;
            println!("switched to {id}");
        }
        Cmd::Show { id } => {
            let list: Vec<Profile> = serde_json::from_str(&d.profiles().await?)?;
            let p = list.into_iter().find(|p| p.id == id).with_context(|| format!("no profile {id}"))?;
            print!("{}", toml::to_string_pretty(&p)?);
        }
        Cmd::Save { file } => {
            let p: Profile = toml::from_str(&std::fs::read_to_string(&file)?)?;
            d.save_profile(&serde_json::to_string(&p)?).await?;
            println!("saved {}", p.id);
        }
        Cmd::Delete { id } => {
            d.delete_profile(&id).await?;
            println!("removed custom data for {id}");
        }
        Cmd::Settings { assignments } => {
            if assignments.is_empty() {
                let s: Value = serde_json::from_str(&d.settings().await?)?;
                let mut s = s;
                s.as_object_mut().map(|o| o.remove("profiles"));
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                let mut patch = serde_json::Map::new();
                for a in assignments {
                    let (k, v) = a.split_once('=').context("use key=value")?;
                    // Values are JSON; bare words become strings.
                    let v = serde_json::from_str(v).unwrap_or(Value::String(v.into()));
                    patch.insert(k.into(), v);
                }
                d.update_settings(&Value::Object(patch).to_string()).await?;
                println!("settings updated");
            }
        }
        Cmd::Rgb { cmd } => {
            let s: Value = serde_json::from_str(&d.settings().await?)?;
            let mut l: Lighting = serde_json::from_value(s["lighting"].clone())?;
            match cmd {
                RgbCmd::Static { colors } => {
                    let c: Vec<Rgb> = colors.iter().map(|c| rgb(c)).collect::<Result<_>>()?;
                    let zones = match c.len() {
                        1 => [c[0]; 4],
                        4 => [c[0], c[1], c[2], c[3]],
                        _ => bail!("give 1 colour or 4 (right middle left wasd)"),
                    };
                    l.effect = Effect::Static { zones };
                    l.on = true;
                }
                RgbCmd::Breathing { color, period, wasd } => {
                    l.effect = Effect::Breathing { color: rgb(&color)?, period_ms: period, wasd: opt_rgb(&wasd)? }
                }
                RgbCmd::Cycle { period, wasd } => l.effect = Effect::Cycle { period_ms: period, wasd: opt_rgb(&wasd)? },
                RgbCmd::Wave { period, wasd } => l.effect = Effect::Wave { period_ms: period, wasd: opt_rgb(&wasd)? },
                RgbCmd::Thermal { cool, hot } => {
                    l.effect = Effect::Thermal { cool: rgb(&cool)?, hot: rgb(&hot)?, cool_c: 45, hot_c: 85 }
                }
                RgbCmd::Audio { low, high, wasd } => {
                    l.effect = Effect::Audio { low: rgb(&low)?, high: rgb(&high)?, wasd: opt_rgb(&wasd)? }
                }
                RgbCmd::On => l.on = true,
                RgbCmd::Off => l.on = false,
                RgbCmd::Brightness { value } => l.brightness = value.min(100),
            }
            d.set_lighting(&serde_json::to_string(&l)?).await?;
            println!("lighting updated");
        }
        Cmd::Gpu { mode } => {
            let v = match mode.as_str() {
                "hybrid" => "0",
                "discrete" | "dgpu" => "1",
                _ => bail!("mode is hybrid or discrete"),
            };
            println!("{}", d.set_gpu_mux(v).await?);
        }
        Cmd::Fan { cmd, osd } => {
            let c = match cmd {
                Some(FanArg::Up) => fan::FanCmd::Up,
                Some(FanArg::Down) => fan::FanCmd::Down,
                Some(FanArg::Auto) => fan::FanCmd::Auto,
                Some(FanArg::Set { percent }) => fan::FanCmd::Set(percent),
                Some(FanArg::Max) => fan::FanCmd::FullToggle,
                None => fan::FanCmd::Show,
            };
            fan::run(&d, c, osd).await?;
        }
        Cmd::Mode { cmd, osd } => quick::cycle_mode(&d, matches!(cmd, ModeArg::Next), osd).await?,
        Cmd::Kbd { cmd, osd } => {
            let c = match cmd {
                KbdArg::Cycle => quick::Kbd::Cycle,
                KbdArg::Up => quick::Kbd::Up,
                KbdArg::Down => quick::Kbd::Down,
                KbdArg::Toggle => quick::Kbd::Toggle,
            };
            quick::keyboard(&d, c, osd).await?;
        }
        Cmd::Agent | Cmd::Shortcuts { .. } => unreachable!(),
    }
    Ok(())
}

fn print_status(s: &Value) {
    let f = |v: &Value| v.as_f64().map(|x| format!("{x:.0}")).unwrap_or_else(|| "-".into());
    let src = if s["on_ac"].as_bool() == Some(true) { "AC" } else { "battery" };
    println!("Profile   {}  ({})", s["active"].as_str().unwrap_or("?"), s["reason"].as_str().unwrap_or(""));
    if let Some(m) = s["manual"].as_str() {
        println!("          temporary override: {m}");
    }
    let b = &s["battery"];
    let mut power = format!("{src}, battery {}%", f(&b["percent"]));
    if s["held"].is_string() {
        power += &format!(" · held by an app ({})", s["held"].as_str().unwrap_or(""));
    }
    if let Some(w) = b["power_w"].as_f64().filter(|w| *w > 0.0) {
        power += &format!(", {w:.1} W");
    }
    if let Some(t) = s["battery_switch_in_s"].as_u64() {
        power += &format!(", switching to battery profile in {t}s");
    }
    println!("Power     {power}");
    let c = &s["cpu"];
    println!(
        "CPU       {}°C  avg {} MHz / max {} MHz  [{} · {} · boost {} · {}-{} MHz]",
        f(&s["cpu_c"]),
        f(&s["cpu_mhz_avg"]),
        f(&s["cpu_mhz_max"]),
        c["governor"].as_str().unwrap_or(""),
        c["epp"].as_str().unwrap_or(""),
        if c["boost"].as_bool() == Some(true) { "on" } else { "off" },
        f(&c["min_mhz"]),
        f(&c["max_mhz"])
    );
    let g = &s["gpu"];
    if g.is_null() {
        println!("GPU       {} (not queried, so it can sleep)", s["dgpu_state"].as_str().unwrap_or("-"));
    } else {
        println!(
            "GPU       {}°C  {} W / {} W limit  {} MHz  {}% busy",
            f(&g["temp_c"]),
            f(&g["power_w"]),
            f(&g["power_limit_w"]),
            f(&g["clock_mhz"]),
            f(&g["util_pct"])
        );
    }
    let rpm = s["fan_rpm"].as_array().cloned().unwrap_or_default();
    let duty = s["fan_duty"].as_array().cloned().unwrap_or_default();
    let fan = |i: usize| format!("{} RPM ({}%)", f(rpm.get(i).unwrap_or(&Value::Null)), f(duty.get(i).unwrap_or(&Value::Null)));
    println!("Fans      CPU {}   GPU {}", fan(0), fan(1));
    println!(
        "Platform  {}   CPU power limit {}   GPU mode {}",
        s["platform"].as_str().unwrap_or("-"),
        s["cpu_power_limit"].as_str().map(|v| if v == "default" { "firmware default".to_string() } else { v.replace(' ', "/") + " W" }).unwrap_or("-".into()),
        match s["gpu_mux"].as_str() {
            Some("0") => "hybrid",
            Some("1") => "discrete",
            _ => "-",
        }
    );
    let strs = |v: &Value| -> Vec<String> {
        v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let at = |v: &Vec<String>, i: usize| v.get(i).cloned().unwrap_or_else(|| "-".into());
    let k = strs(&s["keyboard"]);
    if !k.is_empty() {
        println!("Keyboard  right {}  middle {}  left {}  wasd {}", at(&k, 0), at(&k, 1), at(&k, 2), at(&k, 3));
    }
    let sl = strs(&s["slots"]);
    if !sl.is_empty() {
        println!("Menu      power-saver={}  balanced={}  performance={}", at(&sl, 0), at(&sl, 1), at(&sl, 2));
    }
    for e in s["errors"].as_array().into_iter().flatten() {
        println!("warning   {}", e.as_str().unwrap_or(""));
    }
}
