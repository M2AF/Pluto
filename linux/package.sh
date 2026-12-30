#!/usr/bin/env bash
# Builds pluto_<version>_amd64.deb in the project root:  linux/dev.sh linux/package.sh
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -p pluto-linux -p pluto-guard
version=$(sed -n 's/^version = "\(.*\)"/\1/p' linux/app/Cargo.toml | head -1)
arch=$(dpkg --print-architecture)
out="${CARGO_TARGET_DIR:-target}/release"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/pluto"

install -Dm755 "$out/pluto" "$root/usr/bin/pluto"
install -Dm644 "$out/libpluto_guard.so" "$root/usr/lib/pluto/libpluto_guard.so"
install -Dm644 linux/deb/dev.pluto.Browser.desktop "$root/usr/share/applications/dev.pluto.Browser.desktop"
install -Dm644 linux/deb/dev.pluto.browser.policy "$root/usr/share/polkit-1/actions/dev.pluto.browser.policy"
install -Dm644 linux/deb/apparmor "$root/etc/apparmor.d/pluto"
install -Dm644 assets/NOTICES.md "$root/usr/share/doc/pluto/NOTICES.md"
for size in 48 128 256; do
  icon="$root/usr/share/icons/hicolor/${size}x$size/apps/pluto.png"
  install -d "$(dirname "$icon")"
  convert assets/pluto-logo.png -resize "${size}x$size" "$icon"
done

# Exact library packages, read from the two binaries.
mkdir -p "$work/debian"
printf 'Source: pluto\n\nPackage: pluto\nArchitecture: any\n' >"$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O pluto/usr/bin/pluto pluto/usr/lib/pluto/libpluto_guard.so 2>/dev/null |
  sed 's/^shlibs:Depends=//')
install -d "$root/DEBIAN"
cat >"$root/DEBIAN/control" <<CONTROL
Package: pluto
Version: $version
Architecture: $arch
Maintainer: Pluto <pluto@localhost>
Section: web
Priority: optional
Depends: $depends
Recommends: gnome-keyring | org.freedesktop.secrets, polkitd, pkexec, gstreamer1.0-plugins-good, gstreamer1.0-libav, fonts-ubuntu
Description: Browser with floating glass islands and Magic Guard built in
 The page fills the window; move the pointer to the top edge for tabs, the
 address and window buttons. Ads and trackers are blocked by Magic Guard.
CONTROL
echo /etc/apparmor.d/pluto >"$root/DEBIAN/conffiles"
install -m755 linux/deb/postinst linux/deb/prerm "$root/DEBIAN/"
dpkg-deb --root-owner-group --build "$root" "pluto_${version}_$arch.deb"
