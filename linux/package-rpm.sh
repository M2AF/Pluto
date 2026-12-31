#!/usr/bin/env bash
# Builds pluto-<version>-1.x86_64.rpm in the project root, for Fedora and Bazzite.
# Run from a Linux or WSL shell, with Docker:  linux/package-rpm.sh
# The program is the one the Ubuntu package holds; Fedora only packs it, so that it names Fedora's libraries.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "${1:-}" != --pack ]; then
  linux/dev.sh cargo build --release -p pluto-linux -p pluto-guard
  image=pluto-fedora
  docker image inspect "$image" >/dev/null 2>&1 ||
    printf 'FROM registry.fedoraproject.org/fedora:latest\nRUN dnf -y --setopt=install_weak_deps=False install rpm-build ImageMagick && dnf clean all\n' |
    docker build -t "$image" -
  exec docker run --rm --init --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "${XDG_CACHE_HOME:-$HOME/.cache}/pluto-build/target:/target:ro" -v "$PWD:/src" -w /src "$image" linux/package-rpm.sh --pack
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' linux/app/Cargo.toml | head -1 | tr -d '\r')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
files="$work/files"
install -Dm755 /target/release/pluto "$files/usr/bin/pluto"
install -Dm755 /target/release/libpluto_guard.so "$files/usr/lib/pluto/libpluto_guard.so"
install -Dm644 linux/deb/dev.pluto.Browser.desktop "$files/usr/share/applications/dev.pluto.Browser.desktop"
install -Dm644 linux/deb/dev.pluto.browser.policy "$files/usr/share/polkit-1/actions/dev.pluto.browser.policy"
install -Dm644 assets/NOTICES.md "$files/usr/share/doc/pluto/NOTICES.md"
for size in 48 128 256; do
  icon="$files/usr/share/icons/hicolor/${size}x$size/apps/pluto.png"
  install -d "$(dirname "$icon")"
  magick assets/pluto-logo.png -resize "${size}x$size" "$icon"
done
license=$(sed -n 's/^license = "\(.*\)"/\1/p' linux/app/Cargo.toml Cargo.toml | head -1 | tr -d '\r')
cat >"$work/pluto.spec" <<SPEC
Name: pluto
Version: $version
Release: 1
Summary: Browser with floating glass islands and Magic Guard built in
License: ${license:-See NOTICES.md}
URL: https://github.com/M2AF/Pluto
Requires: bubblewrap, xdg-dbus-proxy, polkit, hicolor-icon-theme
Recommends: gstreamer1-plugins-good, gstreamer1-plugin-libav
%global debug_package %{nil}
%global __strip /bin/true
%description
The page fills the window; move the pointer to the top edge for tabs, the
address and window buttons. Ads and trackers are blocked by Magic Guard.
%install
cp -a $files/. %{buildroot}/
%files
%attr(755,root,root) /usr/bin/pluto
%dir %attr(755,root,root) /usr/lib/pluto
%attr(755,root,root) /usr/lib/pluto/libpluto_guard.so
/usr/share/applications/dev.pluto.Browser.desktop
/usr/share/polkit-1/actions/dev.pluto.browser.policy
%doc /usr/share/doc/pluto/NOTICES.md
/usr/share/icons/hicolor/*/apps/pluto.png
SPEC
rpmbuild -bb --quiet --define "_topdir $work/rpm" --define "_rpmdir $work/out" "$work/pluto.spec"
cp "$work"/out/x86_64/*.rpm .
ls -l pluto-"$version"-1.x86_64.rpm
