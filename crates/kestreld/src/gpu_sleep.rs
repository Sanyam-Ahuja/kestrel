//! Let the NVIDIA dGPU power off completely when idle.
//!
//! GNOME's compositor opens every DRM device that may drive a display. On
//! this model the HDMI port hangs off the dGPU, so mutter keeps a context on
//! it and the GPU never reaches D3cold. Tagging the NVIDIA card with
//! `mutter-device-ignore` stops that (games/CUDA still use it via PRIME
//! render offload); the cost is that HDMI is unavailable while tagged.
//! mutter reads tags at session start, so changes apply after log-out.

use anyhow::{Context, Result};
use std::path::Path;
use std::process::Command;

pub const RULE_PATH: &str = "/etc/udev/rules.d/61-kestrel-dgpu-sleep.rules";
const RULE: &str = "# Managed by Kestrel: let the NVIDIA dGPU sleep (disables HDMI on the dGPU).\n\
SUBSYSTEM==\"drm\", KERNEL==\"card[0-9]*|renderD[0-9]*\", ATTRS{vendor}==\"0x10de\", TAG+=\"mutter-device-ignore\"\n";

pub fn hdmi_allowed() -> bool {
    !Path::new(RULE_PATH).exists()
}

pub fn set_hdmi_allowed(allow: bool) -> Result<()> {
    if allow {
        if Path::new(RULE_PATH).exists() {
            std::fs::remove_file(RULE_PATH).context("removing udev rule")?;
        }
    } else {
        std::fs::write(RULE_PATH, RULE).context("writing udev rule")?;
    }
    // Refresh udev's database so the next session sees the new tags.
    let _ = Command::new("udevadm").args(["control", "--reload"]).status();
    let _ = Command::new("udevadm").args(["trigger", "--action=change", "--subsystem-match=drm"]).status();
    Ok(())
}
