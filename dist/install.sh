#!/bin/sh
# Kestrel installer. Run from the extracted release directory as root.
set -eu
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run as root: sudo ./install.sh"; exit 1; }
VER=$(cat VERSION 2>/dev/null || echo 0.1.0)

echo "== binaries"
install -Dm755 bin/kestreld /usr/local/bin/kestreld
install -Dm755 bin/kestrelctl /usr/local/bin/kestrelctl
[ -f bin/kestrel ] && install -Dm755 bin/kestrel /usr/local/bin/kestrel
install -Dm755 dist/kestrel-load-modules /usr/local/libexec/kestrel-load-modules
install -Dm644 dist/io.github.kestrel.conf /etc/dbus-1/system.d/io.github.kestrel.conf
install -Dm644 dist/kestreld.service /etc/systemd/system/kestreld.service
install -Dm644 dist/kestrel-agent.desktop /etc/xdg/autostart/kestrel-agent.desktop
install -Dm644 dist/io.github.kestrel.desktop /usr/local/share/applications/io.github.kestrel.desktop
# GNOME's quick settings open "gnome-power-panel.desktop" for power: point it at
# Kestrel (/usr/local/share takes precedence over /usr/share).
install -Dm644 dist/gnome-power-panel.desktop /usr/local/share/applications/gnome-power-panel.desktop
# Desktop (GTK 4) apps render on the iGPU so the NVIDIA GPU can power off.
install -Dm644 dist/60-kestrel-igpu.conf /etc/environment.d/60-kestrel-igpu.conf
install -Dm644 dist/io.github.kestrel.svg /usr/local/share/icons/hicolor/scalable/apps/io.github.kestrel.svg
gtk-update-icon-cache -q /usr/local/share/icons/hicolor 2>/dev/null || true

echo "== on-screen display"
# The OMEN key needs no mapping: hp-wmi already reports it as KEY_PROG2, and
# the session agent binds that to open Kestrel. Remove the wrong 0.1.x rule.
rm -f /etc/udev/hwdb.d/90-kestrel-omen-key.hwdb
install -Dm644 dist/gnome-extension/kestrel-osd@kestrel.github.io/icons/kestrel-fan-symbolic.svg /usr/local/share/icons/hicolor/scalable/status/kestrel-fan-symbolic.svg
gtk-update-icon-cache -q /usr/local/share/icons/hicolor 2>/dev/null || true
# GNOME only lets its own extensions use the volume-style pop-up.
rm -rf /usr/local/share/gnome-shell/extensions/kestrel-osd@kestrel.github.io
cp -r dist/gnome-extension/kestrel-osd@kestrel.github.io /usr/local/share/gnome-shell/extensions/ 2>/dev/null || {
    mkdir -p /usr/local/share/gnome-shell/extensions
    cp -r dist/gnome-extension/kestrel-osd@kestrel.github.io /usr/local/share/gnome-shell/extensions/
}
mkdir -p /etc/kestrel

echo "== firmware modules (keyboard lighting, CPU power limits)"
KV=$(uname -r)
for m in omen-rgb omen-power; do
    mod=$(echo $m | tr - _)
    if command -v dkms >/dev/null 2>&1; then
        rm -rf /usr/src/$m-$VER && cp -r kmod/$m /usr/src/$m-$VER
        dkms remove -m $m --all >/dev/null 2>&1 || true   # older versions too
        dkms install $m/$VER || echo "warning: DKMS build of $m failed"
    elif [ -d /lib/modules/$KV/build ]; then
        make -C kmod/$m KDIR=/lib/modules/$KV/build >/dev/null
        install -Dm644 kmod/$m/$mod.ko /var/lib/kestrel/kmod/$KV/$mod.ko
    elif [ -f kmod/$mod-$KV.ko ]; then
        install -Dm644 kmod/$mod-$KV.ko /var/lib/kestrel/kmod/$KV/$mod.ko
    else
        echo "warning: cannot build $m for $KV (no DKMS or kernel headers); feature disabled"
    fi
done
# Keep the module sources so kestreld can rebuild them for new kernels by
# itself at start-up (needed on distros without DKMS, e.g. Silverblue).
rm -rf /usr/local/src/kestrel && mkdir -p /usr/local/src/kestrel
for m in omen-rgb omen-power; do
    mkdir -p /usr/local/src/kestrel/$m
    cp kmod/$m/$(echo $m | tr - _).c kmod/$m/Makefile /usr/local/src/kestrel/$m/
done
mkdir -p /var/lib/kestrel/kmod
command -v dkms >/dev/null 2>&1 || echo "note: no DKMS - Kestrel rebuilds its modules automatically after kernel updates (needs kernel-devel)"

# SELinux (Fedora etc.): kernel modules must carry modules_object_t to load.
if command -v chcon >/dev/null 2>&1 && [ -d /var/lib/kestrel/kmod ]; then
    chcon -R -t modules_object_t /var/lib/kestrel/kmod 2>/dev/null || true
fi

echo "== starting kestreld"
systemctl daemon-reload
systemctl reload dbus.service 2>/dev/null || systemctl reload dbus-broker.service 2>/dev/null || true
systemctl enable kestreld.service
if ! systemctl restart kestreld.service || ! systemctl is-active --quiet kestreld.service; then
    echo "error: kestreld failed to start; leaving your existing power services alone." >&2
    journalctl -u kestreld -n 20 --no-pager >&2
    exit 1
fi

echo "== replacing other power-profile services"
for s in tuned-ppd.service tuned.service power-profiles-daemon.service; do
    systemctl disable --now "$s" >/dev/null 2>&1 || true
    # Mask so updates or presets can't bring a competing power manager back.
    systemctl mask "$s" >/dev/null 2>&1 || true
done
sleep 1
/usr/local/bin/kestrelctl status || true
echo "done. Log out and back in (or run 'kestrelctl agent') for refresh-rate switching."
