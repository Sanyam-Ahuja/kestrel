#!/bin/sh
set -eu
[ "$(id -u)" = 0 ] || { echo "run as root"; exit 1; }
systemctl disable --now kestreld.service || true
rm -f /usr/local/bin/kestreld /usr/local/bin/kestrelctl /usr/local/bin/kestrel /usr/local/libexec/kestrel-load-modules \
      /etc/dbus-1/system.d/io.github.kestrel.conf /etc/systemd/system/kestreld.service \
      /etc/xdg/autostart/kestrel-agent.desktop /usr/local/share/applications/gnome-power-panel.desktop /etc/environment.d/60-kestrel-igpu.conf /usr/local/share/applications/io.github.kestrel.desktop /usr/local/share/icons/hicolor/scalable/apps/io.github.kestrel.svg
VER=$(cat "$(dirname "$0")/VERSION" 2>/dev/null || echo 0.1.0)
for m in omen-rgb omen-power; do
    command -v dkms >/dev/null 2>&1 && dkms remove $m/$VER --all 2>/dev/null || true
    rm -rf /usr/src/$m-$VER
done
# Let GNOME use the NVIDIA GPU (and HDMI) again.
rm -f /etc/udev/rules.d/61-kestrel-dgpu-sleep.rules
udevadm control --reload 2>/dev/null || true
rmmod omen_power omen_rgb 2>/dev/null || true
rm -rf /var/lib/kestrel /usr/local/src/kestrel
systemctl daemon-reload
# Hand power management back to the distro default, if installed.
for s in tuned.service tuned-ppd.service power-profiles-daemon.service; do
    systemctl unmask "$s" >/dev/null 2>&1 || true
    systemctl list-unit-files "$s" >/dev/null 2>&1 && systemctl enable --now "$s" 2>/dev/null || true
done
echo "Kestrel removed (settings kept in /etc/kestrel)."
echo "Fans are at full speed until reboot. WARNING: after a reboot the firmware's"
echo "automatic fan mode takes over, which on some OMEN boards (e.g. 8BCD) lets"
echo "the CPU get very hot. Log out and back in to undo the HDMI/dGPU change."
echo "Per-user file left in place: ~/.config/systemd/user/gnome-remote-desktop.service.d/kestrel-igpu.conf"

# The GNOME pop-up extension and its icon.
rm -f /etc/udev/hwdb.d/90-kestrel-omen-key.hwdb
rm -f /usr/local/share/icons/hicolor/scalable/status/kestrel-fan-symbolic.svg
rm -rf /usr/local/share/gnome-shell/extensions/kestrel-osd@kestrel.github.io
echo "Run 'kestrelctl shortcuts remove' as your user to drop the keyboard shortcuts."
