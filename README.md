# Kestrel

Fan curves, power modes, GPU control and keyboard lighting for **HP OMEN laptops on Linux**.

Built and tested on the **OMEN 16-xd0xxx (2023, AMD Ryzen 7 7840HS + RTX 4060, board `8BCD`)**.
Everything is detected at runtime, so features your model doesn't expose are hidden instead of breaking.

> Not affiliated with or endorsed by HP. "OMEN" is used only to say which laptops this works on.

## Features

- **Modes (profiles)**: six built-ins (Turbo, Balanced and Quiet for AC; Reader, Media and Battery Balanced for battery), plus your own. Every setting is editable:
  - firmware platform profile (Performance unlocks the GPU's 120 W Dynamic Boost)
  - CPU boost, energy preference, min/max frequency (the CPU can idle down to ~400 MHz)
  - **CPU power limits (PL1/PL2) per power source**, set through HP's own firmware call. On battery the firmware caps the CPU at 25 W; Turbo lifts it to 45 W.
  - NVIDIA GPU: available, or kept asleep
  - screen refresh rate (for example 60 Hz on battery, 165 Hz on AC)
- **Fan curves you can drag**: CPU fan, GPU fan, and two *assist* curves (the hot chip pulls the other fan up too, since the heatpipes are shared). Emergency limits force both fans to 100 %.
- **Automatic switching**: AC mode when plugged in, battery mode after a delay you choose. Picking a mode yourself (for example Turbo on battery) wins until the power source changes.
- **GNOME / KDE power menu**: Kestrel provides the standard power-profiles API. The menu's three buttons map to three modes you choose, separately for AC and for battery.
- **Keyboard lighting**: 4 zones (right, middle, left, **WASD**) with static, breathing, colour cycle, wave, temperature and music-reactive effects. WASD can keep its own colour.
- **dGPU sleep**: the NVIDIA GPU powers off completely when unused, and games and CUDA/AI workloads still wake it on demand. Three things make this work:
  - GNOME's compositor ignores the dGPU.
  - Desktop GTK 4 apps render with OpenGL on the iGPU (`GSK_RENDERER=ngl` via `/etc/environment.d`), because GTK's default Vulkan renderer opens every GPU and keeps the dGPU awake.
  - GNOME Remote Desktop is kept off the dGPU (EGL, GLX, CUDA and Vulkan) unless you are on AC in a mode that keeps the dGPU available.

  HDMI (wired to the dGPU) can be toggled; this applies after logging out.
- **GPU watchdog**: in modes that keep the dGPU asleep, a notification names any app that wakes it (via the kernel's runtime-PM trace, so every route is caught), with **Allow** or **Keep on iGPU**. "Keep on iGPU" adds a Flatpak override or a per-user launcher copy that hides NVIDIA's drivers from that app. Review or undo your choices in Settings.
- **GPU mode** (hybrid or discrete MUX), applied on reboot.

## Keyboard shortcuts (GNOME)

Set up automatically at your first login after installing (change them in Settings → Keyboard → Custom Shortcuts, or `kestrelctl shortcuts install|remove`):

| Keys | Does |
|---|---|
| **Fn+Alt+↑ / Fn+Alt+↓** | Both fans 10 % faster / slower (manual). Arrives as Alt+↑ / Alt+↓: the Fn key never reaches Linux. |
| **Fn+Alt+R** | Fans back to the active mode's curves |
| **Fn+Alt+F** | Full fan speed on / off |
| **Fn+Alt+M** | Next power mode (the three your GNOME power menu shows for AC or battery) |
| **Fn+Alt+K** | Keyboard light: off → 25 → 50 → 75 → 100 % |
| **OMEN key** | Opens Kestrel (the key arrives as `KEY_PROG2` through `hp-wmi`) |

Each change shows GNOME's own volume-style pop-up, through the small **Kestrel** GNOME Shell extension that the installer adds (GNOME only lets its extensions use that pop-up). The same extension adds a **Quick Settings tile** (top-right menu): current mode and fan speed, the three modes, a fan slider, full speed, back to automatic, a keyboard-light slider and *Open Kestrel*.

**Manual fan speed is safe by default**: it acts as a minimum, so the mode's curve can still raise the fans if a chip heats up (turn this off in Settings → Safety). Manual control also ends by itself when the laptop wakes from sleep, when you plug in or unplug, when you pick a mode, and when the daemon restarts. Emergency temperature limits always force full speed.

## How it works

| Part | What it does |
|---|---|
| `kestreld` | Root daemon (systemd). Applies modes, runs the fan curves once a second, renders lighting, serves D-Bus. |
| `kestrel` | GTK 4 / libadwaita app. |
| `kestrelctl` | CLI. `kestrelctl agent` is a small per-session helper (refresh rate, music-reactive lighting, Remote Desktop GPU). It autostarts. |
| `omen_rgb.ko` | Tiny kernel module: keyboard colours only. |
| `omen_power.ko` | Tiny kernel module: CPU PL1/PL2 through HP's firmware only. |

Fans, platform profile and the GPU MUX use the **stock** `hp-wmi` driver (recent kernels; tested on 7.3). Kestrel never replaces that driver and **never touches temperature limits**. If the daemon stops, both fans go to full speed.

## Install

Release tarball (x86_64):

```sh
tar xf kestrel-0.3.1-x86_64.tar.gz
cd kestrel-0.3.1-x86_64
sudo ./install.sh
```

The installer:
- copies the binaries to `/usr/local`
- builds the two modules with **DKMS** if available; otherwise with your kernel headers, or from the bundled prebuilt module if it matches your kernel
- stops `tuned`, `tuned-ppd` and `power-profiles-daemon`, since Kestrel replaces them
- starts `kestreld`

Log out and back in once so the session agent starts.

**Image-based distros (Fedora Silverblue/Kinoite, Bazzite, …)**: without DKMS, re-run `install.sh` after a kernel update to rebuild the modules (it needs `kernel-devel` for the new kernel, for example inside a toolbox; see *Build*). Secure Boot must be off, or the modules must be signed with your MOK key.

Uninstall: `sudo ./uninstall.sh`. This hands power management back to your distro's default service.

## Build

```sh
# Fedora: sudo dnf install gtk4-devel libadwaita-devel kernel-devel-$(uname -r) gcc make
cargo build --release
make -C kmod/omen-rgb && make -C kmod/omen-power
dist/package.sh          # -> target/kestrel-<ver>-x86_64.tar.gz
```

## CLI

```sh
kestrelctl status                 # temps, fans, power, mode
kestrelctl profiles               # list modes
kestrelctl set quiet              # switch mode
kestrelctl show turbo > my.toml   # export a mode, edit, then:
kestrelctl save my.toml
kestrelctl settings battery_delay_s=30 'ac_slots=["quiet","balanced","turbo"]'
kestrelctl rgb static ff0000 00ff00 0000ff ffffff   # right middle left wasd
kestrelctl rgb wave --wasd ffffff
kestrelctl rgb audio
kestrelctl gpu hybrid|discrete
kestrelctl fan up|down|auto       # both fans together, 10 % steps
kestrelctl fan set 60             # hold both fans at 60 %
kestrelctl fan max                # full speed on / off
kestrelctl mode next|prev         # cycle the three power modes
kestrelctl kbd cycle|up|down|toggle   # keyboard light
```

## Safety notes

- Firmware "auto" fan mode is unreliable on `8BCD` (fans stayed at 0 RPM at 80 °C in testing), so Kestrel drives the fans itself and falls back to **full speed** on any error, on daemon exit, or if a sensor can't be read.
- Raising battery power limits drains the battery much faster, and very high draw can trip the battery's protection. Custom battery limits are dropped automatically below a charge level you set (20 % by default).

## Other models

Kestrel probes for each feature (fan hwmon, platform profiles, MUX, keyboard type, power-limit call). Reports from other OMEN and Victus boards are welcome: include `kestreld --probe` output and your board ID (`cat /sys/class/dmi/id/board_name`).

## License

Userspace: GPL-3.0-or-later (see `LICENSE`). Kernel modules: GPL-2.0-or-later.
