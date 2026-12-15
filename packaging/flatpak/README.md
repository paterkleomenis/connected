# Flatpak Packaging for Connected

Manifests and metadata for the Flatpak packages.

## Files

- `io.github.paterkleomenis.Connected.yml` — the Flathub submission
  manifest. Builds the released git tag and sets `CONNECTED_FLATHUB_BUILD=1`
  so the app disables its in-app updater (Flathub delivers updates).
- `connected-desktop-bundle.yml` — the manifest for the self-hosted
  `.flatpak` bundles on GitHub releases (built by
  `.github/workflows/release.yml`, smoke-tested by `ci.yml`). Same as the
  Flathub one, except it keeps `--talk-name=org.freedesktop.Flatpak` for
  in-app self-updates and builds the working tree instead of a tag.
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
- **Wayland/X11**: `--socket=wayland` + `--socket=x11` (with `--share=ipc`).
  Both are intentional: the app renders natively on Wayland, while
  clipboard sync uses `arboard`, which tries the Wayland data-control protocol
  first but falls back to the X11 clipboard; Mutter does not implement
  data-control. `--socket=fallback-x11` would remove the X11 socket on Wayland
  sessions, leaving that fallback with nowhere to go. Flathub's linter flags
  the combination, so the Flathub submission needs an exception.

## Regenerating cargo-sources.json

Whenever `Cargo.lock` changes, run the same script CI uses:

```bash
bash scripts/regenerate-flatpak-cargo-sources.sh
```

It fetches the generator from `master` and installs its dependencies, and needs
`python3` (or `python`) plus network access. CI regenerates the file on every
build, and a follow-up workflow commits the result back to the branch, so this
is probably only needed to be ran manually before a release or a Flathub
submission.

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
```

No `errors` allowed. Submitting a manifest whose comments read like a
prototype writeup also gets the PR closed without review — keep the
manifest terse.

## Submission

New apps go in as a PR against the `new-pr` branch of flathub/flathub —
see `FLATHUB_SUBMISSION.md` in this directory for the current state and
the review notes (permission justifications included in the PR body).
