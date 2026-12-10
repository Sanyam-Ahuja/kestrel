#!/bin/sh
# Build a release tarball: target/kestrel-<ver>-x86_64.tar.gz
# Run inside a build environment with Rust, GTK4/libadwaita dev files and
# (optionally) kernel headers for a prebuilt omen_rgb.ko.
set -eu
cd "$(dirname "$0")/.."
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release
OUT=target/kestrel-$VER-x86_64
rm -rf "$OUT" && mkdir -p "$OUT/bin" "$OUT/kmod"
for b in kestreld kestrelctl kestrel; do [ -f target/release/$b ] && cp target/release/$b "$OUT/bin/"; done
cp -r dist "$OUT/dist" && rm -f "$OUT/dist/package.sh"
mv "$OUT/dist/install.sh" "$OUT/dist/uninstall.sh" "$OUT/"
sed -i 's|cd "$(dirname "$0")"|cd "$(dirname "$0")"|' "$OUT/install.sh"
KDIR=${KDIR:-/lib/modules/$(uname -r)/build}
KVER=$(basename "$KDIR"); [ "$KVER" = build ] && KVER=$(uname -r)
for m in omen-rgb omen-power; do
    mod=$(echo $m | tr - _)
    mkdir -p "$OUT/kmod/$m" && cp kmod/$m/$mod.c kmod/$m/Makefile kmod/$m/dkms.conf "$OUT/kmod/$m/"
    if [ -d "$KDIR" ]; then
        make -C kmod/$m KDIR="$KDIR" >/dev/null
        cp kmod/$m/$mod.ko "$OUT/kmod/$mod-$KVER.ko"
    fi
done
cp README.md LICENSE "$OUT/" 2>/dev/null || true
echo "$VER" > "$OUT/VERSION"
tar -C target -czf "$OUT.tar.gz" "kestrel-$VER-x86_64"
echo "$OUT.tar.gz"
