# Flatpak Packaging for Connected

Manifests and metadata for the Flatpak packages.

## Files

- `io.github.paterkleomenis.Connected.yml` — the Flathub submission
  manifest. Builds the released git tag, sets `CONNECTED_FLATHUB_BUILD=1`
  so the app disables its in-app updater (Flathub delivers updates), and
  uses `x-checker-data` to track upstream tags.
- `connected-desktop-bundle.yml` — the manifest for the self-hosted
  `.flatpak` bundles on GitHub releases (built by
  `.github/workflows/release.yml`, smoke-tested by `ci.yml`). Same as the
  Flathub one, except it keeps `--talk-name=org.freedesktop.Flatpak` for
  in-app self-updates and `--filesystem=host`, and builds the working tree
  instead of a tag.
- `cargo-sources.json` — vendored crates, shared by both manifests.
- `io.github.paterkleomenis.Connected.{desktop,metainfo.xml,png}` — desktop
  entry, AppStream metainfo and 512×512 icon. These ship in the app source
  tree and get installed by the build (Flathub wants metadata upstream).

## How it works

- **Runtime**: `org.gnome.Platform//51` (ships the Wayland/X11, font and
  Vulkan loader libraries the desktop app links against). GNOME 51 sits on
  Freedesktop 26.08, which is where the `rust-stable` toolchain extension
  comes from — no rustup, no downloads at build time.
- **Dependencies**: all crates (including the `single-instance` git dep)
  are vendored and checksum-pinned in `cargo-sources.json`, so
  `cargo build --offline --locked` runs without network.
- **Wayland**: both manifests expose `--socket=wayland` and
  `--socket=fallback-x11`. On Wayland without X11 (Flatpak on GNOME/Mutter)
  `arboard` cannot use data-control, so clipboard sync falls back to the
  Clipboard portal through a RemoteDesktop session (`desktop/src/portal_clipboard.rs`).
  Notifications use the Notification portal on Flatpak
  (`desktop/src/state.rs`). The Flathub manifest has only
  `--filesystem=xdg-download`; users can pick other shared/download folders
  through the file chooser portal.
  See `FLATHUB_SUBMISSION.md` for the review history.

## Regenerating cargo-sources.json

Whenever `Cargo.lock` changes, run the same script CI uses:

```bash
bash scripts/regenerate-flatpak-cargo-sources.sh
```

It needs `python3` and network access. CI regenerates the file after every
build and commits the result back to the branch, so this is rarely needed
by hand.

## Building locally

```bash
flatpak install --user flathub \
    org.gnome.Sdk//51 org.gnome.Platform//51 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
flatpak install --user flathub org.flatpak.Builder
```

Bundle manifest from the working tree (same as `just build-flatpak`):

```bash
flatpak run org.flatpak.Builder --force-clean \
    build-dir packaging/flatpak/connected-desktop-bundle.yml
```

Flathub manifest from the released tag:

```bash
flatpak run org.flatpak.Builder --force-clean \
    --repo=target/flatpak-repo target/flatpak-build-dir \
    packaging/flatpak/io.github.paterkleomenis.Connected.yml
```

## Linting

```bash
flatpak run --command=flatpak-builder-lint org.flatpak.Builder \
    manifest packaging/flatpak/io.github.paterkleomenis.Connected.yml
flatpak run --command=flatpak-builder-lint org.flatpak.Builder \
    appstream packaging/flatpak/io.github.paterkleomenis.Connected.metainfo.xml
# After a build: also checks the installed desktop file, icons and more.
flatpak run --command=flatpak-builder-lint org.flatpak.Builder \
    builddir target/flatpak-build-dir
```

No `errors` or `warnings` allowed. Keep the manifest terse and write it by
hand: Flathub's Generative AI policy prohibits AI-generated or AI-assisted
manifest content and AI-written submission PRs (see `FLATHUB_SUBMISSION.md`).
The first submission was held up by its comments and by
`finish-args-contains-both-x11-and-wayland`.

## Submission

New apps go in as a PR against the `new-pr` branch of flathub/flathub —
see `FLATHUB_SUBMISSION.md` in this directory for the current state and
the review notes.
