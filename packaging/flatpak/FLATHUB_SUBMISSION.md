# Submitting Connected to Flathub

Notes for myself so I don't have to figure this out again next release.

## What goes in

The submission branch (on my `flathub` fork) has two files at the root:

- `io.github.paterkleomenis.Connected.yml` — the manifest, copied from
  `packaging/flatpak/`. It builds the latest release tag and pins the
  commit next to the tag so Flathub's linter is happy and upstream re-tags
  can't silently change a published build.
- `cargo-sources.json` — the vendored crates. Everything (including the
  `single-instance` git dep) is checksum-pinned, so the buildbot needs
  zero network beyond pulling sources.

No desktop file / metainfo / icon in the submission — those ship in the app
source tree and get installed by the build, which is what Flathub wants
(metadata integrated upstream).

## How a submission works

New apps go in as a pull request against the `new-pr` branch of
flathub/flathub, which is an empty branch. If it's approved the reviewers
merge it into a fresh repo under the Flathub org and give me write access
(2FA required, accept within a week).

#10830 was closed for inactivity, so the next attempt is a fresh branch off
`new-pr` and a new PR:

1. Copy the manifest and `cargo-sources.json` from `packaging/flatpak/` to
   the branch root. CI keeps `cargo-sources.json` in sync with `Cargo.lock`.
2. Record a short video of a file transfer between two devices running the
   Flatpak. Reviewers want to see the app running, and the old video shows
   the pre-GPUI UI.
3. Open the PR against `new-pr` (NOT master), titled
   `Add io.github.paterkleomenis.Connected`, with a body I wrote myself:
   the app as it is now (native GPUI), the permission justifications below,
   an honest AI disclosure, and the video.
4. When reviewers ask for a test build, comment `bot, build`, install the
   flatpakref and check clipboard sync on a Wayland session.
5. Answer reviewer comments myself.

Flathub's Generative AI policy applies to all of this: no AI-generated or
AI-assisted content in the manifest (disclosing it doesn't make it OK), and
no AI-written PRs, commit messages or review replies. AI for research and
debugging is fine.

## When they ask about permissions

`--filesystem=host` is the one that will get questions. The honest answer:
this is a file transfer app, phones and other computers browse the folders
I share through it and files I receive get saved wherever I pick — same
reason a file manager wants host access. Transfers are p2p over QUIC,
encrypted, no server in the middle.

`--socket=x11` with `--share=ipc`, and no `--socket=wayland`: clipboard
sync goes through `arboard`, which on GNOME has no Wayland data-control
protocol to use and needs the X11 clipboard. `--socket=fallback-x11` would
leave no X11 socket on a Wayland session and break it there, so it has to
be X11 alone (the reviewer's rule: either `x11` alone or `fallback-x11`
with `wayland`). Flatpak then unsets `WAYLAND_DISPLAY`, so GPUI and
`arboard` both use X11 through XWayland, and the compositor bridges the X11
clipboard to Wayland. See `ClipboardCache` in `desktop/src/utils.rs`. The
GitHub-release bundle keeps both sockets (native Wayland), since it is not
reviewed by Flathub.

MPRIS: the app owns `org.mpris.MediaPlayer2.<app-id>` (since 3.6.1), which
Flatpak grants by default, so no `own-name` is needed.
`--talk-name=org.mpris.MediaPlayer2.*` stays because the app also controls
other local media players; there is no MPRIS portal and player bus names
are dynamic, so this wildcard is the minimum workable grant.

`--share=network`: mDNS discovery + the transfers themselves, all LAN
side. The only internet touch is checking GitHub for release notes.

There's deliberately no `org.freedesktop.Flatpak` talk name: Flathub apps
aren't supposed to install their own updates, so the manifest sets
`CONNECTED_FLATHUB_BUILD=1` and the app leaves updating to Flathub. The
GitHub-release bundles use a separate manifest
(`connected-desktop-bundle.yml`) that keeps the permission so those
installs can still self-update.

## Review log

- 2026-10-25: opened as #10830, auto-closed by the checker (video
  checklist not met), fixed and reopened by a reviewer.
- 2026-10-29: changes requested — "manifest is full of slop comments",
  "not the latest runtime" (50), and the 33 `--filesystem=xdg-run/wayland-*`
  mounts plus wrapper script ("no way we're accepting it with this").
- 2026-10-29: pushed terse manifest on GNOME 51 with standard `wayland` +
  `x11` sockets and no wrapper. Test build succeeded.
- 2026-11-05: the MPRIS `own-name` is unnecessary (the app gets
  `org.mpris.MediaPlayer2.$APPID` by default), and "either x11 alone or
  fallback-x11 with wayland". Nothing was pushed after this.
- 2026-11-25: closed by a reviewer for inactivity.
- 2026-12-30: manifest switched to X11 only and bumped to 3.6.2; linter
  clean. Not resubmitted yet.

## Next releases

`just prepare-release X.Y.Z`, bump `tag:` (+ pinned commit) in the manifest
by hand, regen `cargo-sources.json` if the lock moved (CI does this
automatically), push, update the flathub repo. `bump-version.sh` doesn't
touch the manifest tag, that part is manual.
