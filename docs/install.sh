#!/usr/bin/env bash
# Install, update or remove Peramban Web on Linux (x86_64 and ARM64).
#   curl -fsSL https://adisaputra10.github.io/peramban/install.sh | bash
#   curl -fsSL https://adisaputra10.github.io/peramban/install.sh | bash -s -- --uninstall
# Debian and Ubuntu get a .deb; other distributions get ~/.local plus the
# system's WebKitGTK package. Settings and bookmarks are never removed.
set -euo pipefail

main() {
  local base="${PERAMBAN_BASE:-https://github.com/adisaputra10/peramban/releases/latest/download}"
  local prefix="$HOME/.local" sudo="" arch deb file
  [ "$(id -u)" = 0 ] || sudo="sudo"

  if [ "${1:-}" = "--uninstall" ]; then
    if command -v dpkg >/dev/null && dpkg -s peramban-web >/dev/null 2>&1; then
      $sudo apt-get remove -y peramban-web
    fi
    rm -f "$prefix/bin/peramban-web" "$prefix/share/applications/peramban-web.desktop" \
      "$prefix"/share/icons/hicolor/*/apps/peramban-web.{png,svg}
    rm -rf "$prefix/share/doc/peramban-web"
    echo "Peramban Web removed. Your settings and bookmarks were kept."
    return
  fi

  arch="$(uname -m)"
  case "$arch" in
    x86_64) deb=amd64 ;;
    aarch64 | arm64) arch=aarch64; deb=arm64 ;;
    *) echo "Peramban Web has no build for this CPU: $arch" >&2; return 1 ;;
  esac
  if command -v apt-get >/dev/null; then
    file="peramban-web-linux-$deb.deb"
  else
    file="peramban-web-linux-$arch.tar.gz"
  fi

  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  chmod 755 "$TMP" # apt reads the package as its own user
  echo "Downloading $file..."
  curl -fL --progress-bar "$base/$file" -o "$TMP/$file"
  curl -fsSL "$base/SHA256SUMS" -o "$TMP/SHA256SUMS"
  (cd "$TMP" && grep " $file\$" SHA256SUMS | sha256sum -c -)

  if [ "${file##*.}" = deb ]; then
    $sudo apt-get update -qq
    $sudo apt-get install -y "$TMP/$file"
  else
    if command -v dnf >/dev/null; then
      $sudo dnf install -y gtk3 webkit2gtk4.1
    elif command -v pacman >/dev/null; then
      $sudo pacman -S --needed --noconfirm gtk3 webkit2gtk-4.1
    elif command -v zypper >/dev/null; then
      $sudo zypper --non-interactive install libgtk-3-0 libwebkit2gtk-4_1-0
    else
      echo "Install GTK 3 and WebKitGTK 4.1 with your package manager if they are missing."
    fi
    mkdir -p "$prefix"
    tar xzf "$TMP/$file" -C "$TMP"
    cp -R --remove-destination "$TMP/peramban-web/." "$prefix/"
    # Menus do not always have ~/.local/bin on their PATH.
    sed -i "s|^Exec=.*|Exec=\"$prefix/bin/peramban-web\"|" "$prefix/share/applications/peramban-web.desktop"
  fi
  echo
  echo "Peramban Web is installed. Open it from your applications menu."
}

main "$@"
