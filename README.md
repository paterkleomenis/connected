# Connected

**Connected** is a high-speed, offline, cross-platform ecosystem that bridges the gap between your devices. Built with **Rust** and **Jetpack Compose**, it aims to outperform proprietary solutions like AirDrop by utilizing WiFi Aware on Android, local-network discovery, and QUIC for saturating data transfer speeds.

Currently available for **Linux** (AppImage, AUR, Flatpak), **Mac**, **Windows**, **iOS** and **Android**.

![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue?style=for-the-badge&logo=refinedgithub&logoColor=white)
[![Rust](https://img.shields.io/badge/rust-edition%202024-orange?style=for-the-badge&logo=rust)](https://doc.rust-lang.org/edition-guide/rust-2024/)
![Platform](https://img.shields.io/badge/platform-Android%20%7C%20Linux%20%7C%20Mac%20%7C%20Windows%20%7C%20iOS-green?style=for-the-badge&logo=pkgsrc&logoColor=white)

## Features

- **Cross-Platform**: Seamlessly transfer files, sync clipboards, synchronize SMS and call history, request user-confirmed outgoing calls, and control media between Android, iOS, Linux, Mac and Windows devices.
- **Offline Functionality**: You can also use it without an internet connection on supported Android devices via WiFi Aware, plus local network discovery when a network is available.
- **High Speed**: Powered by the QUIC protocol.
- **Zero Config**: Auto-discovery via mDNS and WiFi Aware.
- **Secure**: End-to-end encryption for all transfers.
- **Modern UI**: Beautiful, responsive interfaces using Jetpack Compose (Android) and native GPUI (desktop).
- **Headless Linux**: Run `connectedd` on a server, NAS, or Raspberry Pi and control it with the `connected` CLI, with persistent history and local automation hooks.

## Desktop and Server/CLI

Connected ships as two independent products built on the same Rust core:

| Product | Binaries | Platforms | Best for |
| --- | --- | --- | --- |
| **Connected Desktop** | `connected-desktop` | Linux, macOS, Windows | Phones and desktops with a full GUI |
| **Connected Server & CLI** | `connectedd` + `connected` | Linux | Servers, NAS boxes, Raspberry Pis, scripts, and hooks |

They share the protocol, discovery, encryption, and transfer implementation, but
each has its own device identity, configuration, and transfer history. Neither
product signs in to or controls the other.

Run **one Connected node per machine** in normal use. Running Desktop and the
Server/CLI on the same machine is supported as two separate nodes, but peers
will see both: give the daemon a distinct `name` and `port` so the two are easy
to tell apart. If the daemon has to fall back from its configured UDP port, it
logs a warning that another Connected instance may be running. See
[daemon/README.md](daemon/README.md) for details.

## Why Connected?

In a world of walled gardens, connecting devices shouldn't be a hassle.

- **Apple AirDrop and Apple Ecosystem in General**: Works like magic, but only if you stay strictly within the Evil Apple ecosystem.
- **KDE Connect**: It's the only alternative, it doesn't even work properly and also you can't use it without a shared Wi-Fi network.

**Connected** cuts through the fragmentation. It brings the "it just works" magical experience to the open ecosystem.

### The Connected Advantage

1. **Protocol Superiority**: We use **QUIC** (via `quinn`), the same protocol powering HTTP/3. This ensures lower latency, better congestion control, and faster connection setup compared to the TCP connections used by legacy transfer tools.
2. **True Offline Freedom**: While many apps require a shared Router/Access Point, **Connected** is designed to leverage **WiFi Aware** on supported Android devices. This allows nearby devices to negotiate their own link anywhere, including on a train, in a park, or in an air-gapped office.
3. **Rust-Powered Reliability**: The core logic is written in Rust, guaranteeing memory safety, high performance, and a minimal resource footprint. The desktop client is native and blazingly fast, avoiding the bloat of Electron.
4. **Privacy by Design**: Your data never leaves your local link. End-to-end encryption is mandatory, ensuring your personal files remain personal.

## Screenshots

### Desktop

#### Dashboard & Files

![Home](screenshots/desktop-home.png)
![Transfer](screenshots/desktop-transfer.png)
![Browse](screenshots/desktop-browse.png)

#### Communication

![Contacts](screenshots/desktop-sms.png)

#### Management

![Media Control](screenshots/desktop-media-control.png)
![Settings](screenshots/desktop-settings-1.png)
![Settings](screenshots/desktop-settings-2.png)

### Mobile

| Home | Settings |
|:---:|:---:|
| ![Phone Home](screenshots/phone-home-1.png) | ![Phone Home](screenshots/phone-home-2.png) |
| ![Phone Settings](screenshots/phone-settings-1.png) | ![Phone Settings](screenshots/phone-settings-2.png) |

## Development

### Quick Setup

We provide automated setup scripts and task runners for consistent development environments:

```bash
# Clone the repository
git clone https://github.com/paterkleomenis/connected.git
cd connected

# Run automated setup (installs all tools and hooks)
./scripts/setup-dev.sh

# See all available tasks
just
```

### Required Tools

- **Rust** (stable): [Install Rust](https://rustup.rs/)
- **just**: Task runner
```bash
cargo install just
```
- **pre-commit**: Git hooks
```bash
pip install pre-commit
```
OR
```bash
sudo pacman -S python-pre-commit
```

### Development Workflow

```bash
# Format all code
just fmt

# Run linters (rustfmt, typos, TOML formatting)
just lint

# Run tests
just test

# Full CI simulation
just ci

# Run desktop application
just run
```

### Android

**Requirements:**

- **Android Studio**: For Android development (SDK 34+ required).
- **Cargo NDK**: Required for building the shared library for Android.
```bash
cargo install cargo-ndk
```

Run the application:

1. Enable **Developer Options** on your Android device.
2. Connect your device via USB.
3. In Android Studio, select the `android/` directory.

### iOS

**Requirements:**

- macOS with Xcode + iOS SDK installed
- `xcodegen`
```bash
brew install xcodegen
```

Build steps:

```bash
# Generate Swift bindings from ffi
./scripts/ios/generate-bindings.sh

# Build Rust static libraries for iOS and create xcframework
./scripts/ios/build-rust-ios.sh

# Generate the Xcode project from ios/project.yml
xcodegen generate --spec ios/project.yml

# Open and run the app
open ios/Connected.xcodeproj
```

### Linux (Desktop)

**Requirements:**

- `libasound2-dev`
- `libudev-dev`
- `libdbus-1-dev`
- `pkg-config`

Run the desktop application:

```bash
cargo run -p connected-desktop
```

### Headless Linux daemon and CLI

For servers, NAS boxes, and Raspberry Pis, `connectedd` runs Connected without
a desktop session and `connected` controls it over a private local socket:

```bash
just build-daemon
./target/debug/connected setup          # workspace, config, service, first pairing
./target/debug/connected status
```

The unified Linux package contains Desktop, Server, and CLI binaries. It
automatically uses Desktop mode on graphical sessions and Server & CLI mode on
headless systems. Switch explicitly with `connected mode server` or
`connected mode desktop --launch`; Desktop also has **Settings → Mode**.
Desktop and Server keep separate identities and never run at the same time.

`connected setup` creates `~/Connected/Inbox` and `~/Connected/Share`, writes a
ready-to-use config, installs/starts the systemd user service, and offers to
approve the first device pairing. Manual TOML editing is optional.

The daemon advertises itself with the **Server** role and capability metadata,
so paired Android, iOS, and Desktop clients label it as a server and hide
controls it does not support (clipboard, media, phone, and remote input). It can
expose read-only named shares and an inbox to trusted devices according to
explicit per-device grants.

A systemd user unit and example configuration are included under
`packaging/linux/`. See [daemon/README.md](daemon/README.md) for pairing,
sending files, shares, grants, history, hooks, and security details.

### Firewall: usually nothing to do

Connections are warmed proactively: each side dials its trusted peers on
discovery and sends a lightweight `Hello`, so both ends hold a live QUIC path
and reuse it instead of dialing into host firewalls (see
`ConnectedClient::ensure_peer_connection` in `core/src/client.rs`). Outbound
UDP is allowed by default everywhere, so discovery + commands work with
default-deny inbound firewalls (UFW, firewalld, Windows public profile) and
no manual rules.

First pairing works even when it starts from the firewalled side: the app
also warms *untrusted* discovered peers, so tapping **Pair** sends the
request back over that already-open outbound path instead of dialing into
the firewall — and the request stays pending while you approve it (the
initiator keeps waiting for the trust confirmation up to ~2 min).

If a peer is still unreachable (the sender logs `Connection to <ip>:<port>
timed out after 10s` while the receiver logs no incoming connection at all),
allowing the stable listen port is a fallback. The app listens on UDP port
`47999` by default (see `DEFAULT_QUIC_PORT` in `core/src/lib.rs`; it falls
back to a nearby port only if that one is taken, and the actual port is
always shown in the startup log and advertised via mDNS):

```bash
sudo ufw allow 47999/udp            # UFW (Ubuntu/CachyOS/Pop!_OS/...)
# or
sudo firewall-cmd --permanent --add-port=47999/udp && sudo firewall-cmd --reload   # firewalld (Fedora/...)
```

On Windows, allow `connected-desktop` through Windows Firewall for UDP when
prompted. Diagnostic signature of a blocked path: the sender logs
`Connection to <ip>:<port> timed out after 10s` (`connected_core` logcat tag
on Android) while the receiver's log shows no incoming connection at all.

### Project Structure

- `core/`: Shared Rust logic (networking, discovery, encryption).
- `desktop/`: Native desktop application for Linux, macOS and Windows (Rust + GPUI).
- `android/`: Native Android application (Kotlin + Jetpack Compose).
- `ios/`: Native iOS application (SwiftUI + UniFFI Swift bindings).
- `ffi/`: UniFFI bindings to expose the Rust `core` to Kotlin and Swift.
- `daemon/`: Headless Linux daemon (`connectedd`) and local CLI (`connected`).

## Contributing

Contributions are welcome! Please read our [Contributing Guide](CONTRIBUTING.md) for details on code quality standards, commit message conventions, and the pull request process.

Quick start:

1. Fork the repo.
2. Run `./scripts/setup-dev.sh` to set up the development environment.
3. Create your feature branch (`git checkout -b feature/amazing-feature`).
4. Make changes and ensure `just ci` passes.
5. Commit your changes (`git commit -m 'feat(scope): description'`).
6. Push to the branch (`git push origin feature/amazing-feature`).
7. Open a Pull Request.

## License

This project is licensed under either of

- Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.
