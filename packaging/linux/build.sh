#!/usr/bin/env bash
# Package target/release/rustchrome as a .deb and a .tar.gz in dist/.
# Usage: packaging/linux/build.sh <version> [binary]
set -euo pipefail
VERSION="$1"
BIN="${2:-target/release/rustchrome}"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) DEB=amd64 ;;
  aarch64) DEB=arm64 ;;
  *) echo "unsupported CPU: $ARCH" >&2; exit 1 ;;
esac
umask 022
OUT=dist
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
chmod 755 "$STAGE"
mkdir -p "$OUT"

tree() { # <root>: the files every package shares
  install -Dm755 "$BIN" "$1/bin/peramban-web"
  install -Dm644 packaging/linux/peramban-web.desktop "$1/share/applications/peramban-web.desktop"
  for s in 16 32 48 128 256; do
    install -Dm644 "assets/icon-$s.png" "$1/share/icons/hicolor/${s}x${s}/apps/peramban-web.png"
  done
  install -Dm644 assets/logo.svg "$1/share/icons/hicolor/scalable/apps/peramban-web.svg"
  install -Dm644 LICENSE "$1/share/doc/peramban-web/copyright"
}

tree "$STAGE/deb/usr"
mkdir -p "$STAGE/deb/DEBIAN"
cat > "$STAGE/deb/DEBIAN/control" <<CTL
Package: peramban-web
Version: $VERSION
Architecture: $DEB
Maintainer: adisaputra10 <8283972+adisaputra10@users.noreply.github.com>
Section: web
Priority: optional
Installed-Size: $(du -sk "$STAGE/deb/usr" | cut -f1)
Depends: libc6 (>= 2.35), libgtk-3-0 | libgtk-3-0t64, libwebkit2gtk-4.1-0 (>= 2.40), ca-certificates
Recommends: gstreamer1.0-plugins-good, gstreamer1.0-libav
Homepage: https://github.com/adisaputra10/peramban
Description: Small, private web browser
 Peramban Web is a browser written in Rust on top of GTK 3 and WebKitGTK.
 It blocks trackers by default and sends no telemetry.
CTL
dpkg-deb --root-owner-group --build "$STAGE/deb" "$OUT/peramban-web-linux-$DEB.deb"

tree "$STAGE/peramban-web"
tar --owner=0 --group=0 --numeric-owner -C "$STAGE" -czf "$OUT/peramban-web-linux-$ARCH.tar.gz" peramban-web
ls -l "$OUT"
