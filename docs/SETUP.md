# Install Peramban Web

Downloads: <https://github.com/adisaputra10/peramban/releases/latest>

## Windows 10 / 11 (x64 and ARM64)

Run [`PerambanWeb.msi`](https://github.com/adisaputra10/peramban/releases/latest/download/PerambanWeb.msi), or
[`PerambanWeb-Setup.exe`](https://github.com/adisaputra10/peramban/releases/latest/download/PerambanWeb-Setup.exe) on a
Windows 10 without the WebView2 Runtime.
On ARM, use `PerambanWeb-arm64.msi`. Both install for the current user without
administrator rights and add a Start menu entry; the MSI replaces an earlier
`PerambanWeb-Setup.exe` install.

The installer is not code-signed, so SmartScreen may warn about an unknown
publisher: choose **More info → Run anyway**, after checking the SHA-256 against
`SHA256SUMS` in the release if you like. `scripts/setup-windows.ps1` downloads,
verifies and installs in one step.

Remove it in Settings → Apps → Peramban Web.

## Linux (x86_64 and ARM64)

```bash
curl -fsSL https://adisaputra10.github.io/peramban/install.sh | bash
```

On Debian 12+ and Ubuntu 22.04+ this installs a `.deb`. On Fedora, Arch, openSUSE
and others it installs to `~/.local` and gets GTK 3 and WebKitGTK 4.1 from your
package manager. It asks for your `sudo` password for system packages. Run the
same command to update.

Remove it with:

```bash
curl -fsSL https://adisaputra10.github.io/peramban/install.sh | bash -s -- --uninstall
```

## Your data

Updating or removing the app keeps bookmarks and settings. They live in
`%LOCALAPPDATA%\RustChrome` on Windows and `~/.local/share/rustchrome` on Linux.

On first launch the browser opens a quick-start page. Reopen it from ⋮ →
First-run setup.

## From source

```bash
cargo build --release                     # Linux
cargo build --release -p rustchrome-win   # Windows
```

See [Building](wiki/Building.md) and [Windows](WINDOWS.md) for dependencies and
known limitations.
