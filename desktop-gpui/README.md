# Connected Desktop — GPUI alpha

A native GPUI front-end for Connected, replacing the Dioxus WebView UI.
Linux release builds (AppImage, Flatpak, RPM, AUR and the Linux binary), the
Windows MSIX and the macOS app bundle/DMG all package this app.

## Status

Feature set:

- GPUI window with a custom titlebar, rounded client-side decorations and the
  native backdrop (Mutter `ext-background-effect-v1` blur on Wayland).
- Design tokens ported from `desktop/assets/styles.css` (dark / light /
  system), with a working theme switcher.
- All 51 SVG icons extracted from the Dioxus icon set into embedded assets.
- Real application runtime: QUIC transport, mDNS discovery, pairing, device
  store, settings, clipboard monitor, MPRIS and the controller loop.
- **Devices**: discovery, online/offline/discovered states, pairing mode,
  pair, trust/reject pairing requests, unpair, rename.
- **Transfers**: send files or folders (native picker), a global transfer bar,
  a blocking incoming-transfer modal with per-item and bulk Accept/Reject,
  live progress and cancel.
- **Clipboard**: sync toggle, send the system clipboard or custom text,
  received content with "copy to system clipboard".
- **Files**: virtualised remote directory browser (only visible rows are laid
  out) with cached filtering/sorting, name/size/date sorting, hidden-file
  toggle, multi-select and bulk download, remote recursive search, per-file
  download, and image thumbnails requested only for visible rows. Non-text
  files open in the platform default application; video/audio stream through a
  localhost HTTP range proxy. Text files keep an in-app preview with zoom,
  navigation, save, and open-in-default-app.
- **Media**: now playing, play/pause/next/previous, volume, MPRIS bridge on
  Linux.
- **Phone**: conversations + message thread + compose, contacts, call history,
  inline MMS images, sync buttons, call-back actions.
- **Settings**: theme, device rename, clipboard/media/remote-input/remote-
  commands toggles, phone auto-sync, notifications, tray, autostart, download
  and shared folders, update check/install.
- Native tray on Linux (`ksni`), Windows and macOS (`tray-icon`/`muda`) with
  Open/Hide, per-device Send Files/Send Clipboard, volume/mute, refresh, and
  remote shutdown/restart/sign-out for desktop peers.
- Single-instance wakeup, hidden autostart launch, close-to-tray when a tray
  is available, system notifications and in-app toasts.

Known gaps (tracked for the beta):

- Windows/macOS CI builds the app and packages it, but runtime behavior
  (tray click handling, close-to-background, macOS vibrancy and the app menu)
  still needs a manual pass on real hardware.
- Linux packaging scripts build the GPUI binary and AppImage/Flatpak/RPM are
  green in CI; a signed release run is still pending.
- External drag-and-drop into the send dialog is not wired yet.
- GPUI is pre-1.0. The dependency is pinned to `=0.3.0`.

## Performance

- Rendering uses each platform's native path: Vulkan on Linux (GPU surface
  tested, GLES fallback), Direct3D 11 on Windows and Metal on macOS. GPUI
  prefers the compositor's GPU and discrete adapters; set `GPUI_DEVICE_ID` to
  pin a specific adapter when a machine has several GPUs.
- The file browser is virtualised (`uniform_list`), reuses its filtered/sorted
  list between repaints, and only requests thumbnails for visible rows.
- Dev builds compile the workspace with `opt-level = 1` and dependencies with
  `opt-level = 2`, so `cargo run` paints smoothly. Release builds use fat LTO,
  one codegen unit and `panic = "abort"`.

## Run

```bash
cargo run -p connected-desktop-gpui
```

Requirements:

- Rust **1.100+** (GPUI 0.3 uses `str::trim_prefix`, stabilised in 1.100).
- Linux: a working Vulkan driver, plus the development packages listed in the
  workspace CI (`clang cmake libfontconfig-dev libwayland-dev
  libxkbcommon-x11-dev libx11-xcb-dev libvulkan1 ...`). macOS needs Xcode;
  Windows needs the MSVC toolchain and CMake.
- The alpha has its own single-instance lock and IPC socket, so it can be
  launched alongside the shipping Dioxus app for a side-by-side look. Both
  share the device identity and data directory when run normally, so use one
  at a time for real pairing/transfers. For an isolated demo (fresh identity,
  no network contention) run it with separate XDG roots:

  ```bash
  XDG_DATA_HOME=/tmp/connected-gpui/data \
  XDG_CONFIG_HOME=/tmp/connected-gpui/config \
  cargo run -p connected-desktop-gpui
  ```

The crate is in `default-members`, so a plain `cargo build` builds the GPUI
app. It can also be built explicitly with `-p connected-desktop-gpui`.

## Layout

```
src/
  main.rs              window bootstrap, controller thread, single instance
  app.rs               root Render entity, CSD shell, 500 ms state tick
  theme.rs             design tokens from styles.css
  assets.rs            embedded icon AssetSource
  icons_data.rs        generated; see tools/extract_icons.py
  tray.rs              Linux StatusNotifierItem (ksni); Windows/macOS tray-icon
  components/
    controls.rs        buttons, toggle, progress bar, chips, helpers
    icon.rs            generated icon enum + svg element
    input.rs           text input widget (IME, selection, clipboard, wrapping)
    sidebar.rs         local device card + navigation
    titlebar.rs        draggable titlebar and window controls
  views/
    devices.rs         discovery, pairing, device cards
    transfers.rs       active/incoming transfers, global transfer bar
    clipboard.rs       sync and send/receive UI
    files.rs           remote browser and downloads
    media.rs           now playing and transport controls
    phone.rs           messages, contacts, call history
    settings.rs        all settings groups
    dialogs.rs         rename / send files / send clipboard modals
    notifications.rs   transient in-app toasts
  state.rs             \
  controller.rs         |
  fs_provider.rs        |  copied from desktop/src for the alpha. UI-agnostic;
  utils.rs              |  once parity is reached these should move into a
  autostart.rs          |  shared `connected-desktop-core` crate instead of
  ipc.rs                |  being maintained twice.
  mpris_server.rs       |
  remote_*.rs           |
  windows_audio.rs      |
  windows_firewall.rs   |
  macos_media.rs       /
```

## Regenerating icons

```bash
python3 tools/extract_icons.py
```
