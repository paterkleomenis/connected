# Connected Server & CLI (headless daemon)

`connectedd` is a headless Connected node for Linux machines such as home
servers, NAS boxes, and Raspberry Pis. `connected` is its local command-line
client. Together they let you pair with phones and desktops, send and receive
files, keep transfer history, and run local hooks when files arrive.

The daemon is a **per-user** service in this release. It owns the only core
instance for that user; the CLI never creates a second identity or opens a
second discovery listener.

> **Status:** Linux only for the daemon and CLI in this release. Other platforms
> still build the workspace, but the binaries report that they are unsupported.

## Relationship to Connected Desktop

Connected Server & CLI and Connected Desktop are **two products built on the
same `connected-core` crate** in this repository:

- They share protocol, discovery, encryption, transfer, and trust code.
- They have separate device identities, configuration, and transfer history.
  The CLI talks to `connectedd`; Desktop does not use the daemon runtime.
- The full Linux package contains all three binaries (`connected`,
  `connectedd`, and `connected-desktop`). Launching `connected` from a
  graphical session opens Desktop; on a headless machine the same install
  works as the Server & CLI.
- Desktop and Server never run at the same time. They share an exclusive
  per-user node lock (`$XDG_RUNTIME_DIR/connected-node.lock`) and also honor
  the legacy `connected-daemon.lock` during upgrades. Switching modes stops
  the other mode first, so there is no UDP port or identity collision.
- AppImage and Flatpak builds remain Desktop-only; switching modes requires
  the unified Linux package containing both Desktop and Server & CLI binaries.

## Install and run

A release tarball contains `connectedd`, `connected`, the systemd user unit,
and an example config.

### One-command setup

The recommended Linux package is the unified download:

```bash
tar -xzf connected-linux-x86_64.tar.gz
cd connected-linux-x86_64
./install.sh
```

It installs `connected`, `connectedd`, and `connected-desktop`. The same
binaries choose the mode automatically:

- With a local graphical session (a local Wayland socket in
  `$XDG_RUNTIME_DIR` or a local X11 display socket), Desktop mode is used. In
  Connected Desktop, **Settings → Mode** can switch this computer to Server &
  CLI mode. SSH sessions with only X11 forwarding count as headless.
- Without a local graphical session, Server & CLI mode is used automatically.
  Run `connected setup` to create the server workspace, configuration, and
  per-user systemd service.

Switch modes explicitly at any time:

```bash
connected mode                       # show mode and desktop-session detection
connected mode server                # close Desktop, set up/start headless server
connected mode desktop --launch      # stop server, switch to Desktop, open app
```

For a CLI-only install, the older `connected-daemon` tarball still works:

```bash
tar -xzf connected-daemon-linux-x86_64.tar.gz
cd connected-daemon-linux-x86_64
sudo install -m 0755 connectedd connected /usr/local/bin/
connected setup
```

`connected setup`:

- creates `~/Connected/Inbox` and `~/Connected/Share`
- writes `~/.config/connected-daemon/config.toml` with the server name, inbox,
  and a read-only **Shared Files** share
- installs `~/.config/systemd/user/connected-daemon.service`
- reloads, enables, and starts the systemd user service
- checks that the daemon is ready
- offers to listen for and approve a first pairing immediately

No manual TOML editing or systemd commands are required. Common options:

```bash
connected setup --name "Living Room Server"
connected setup --inbox /srv/connected/inbox --share /srv/connected/shared
connected setup --no-service     # config/workspace only; start connectedd yourself
connected setup --force          # replace an existing config (keeps workspace files)
connected setup --pair           # go straight to pairing approval
connected setup --yes            # non-interactive: defaults, no pairing prompt
```

After setup, pair from the Connected app on a phone/computer. If no pairing
prompt was accepted during setup, run `connected pair`. If systemd is
unavailable (for example in a container), setup still writes the config and
prints how to start `connectedd` manually.

To keep the daemon running without an active login session (for example after
an SSH logout), enable lingering once:

```bash
loginctl enable-linger "$USER"
```

Check status and logs:

```bash
connected status
journalctl --user -u connected-daemon -f
```

`connectedd` runs in the foreground; systemd is responsible for backgrounding
and restarting it. Do not run two daemons with the same runtime directory or
socket.

### Manual configuration

For custom deployments, copy `connected-daemon.service` and
`connected-daemon.toml.example` into place manually and start the unit. The
unit's `ExecStart` points at `/usr/local/bin/connectedd`; adjust it if binaries
live elsewhere. `connected config init` and `connected config check` remain
available for manual config management.

### Firewall

The daemon uses the same UDP port as the desktop app (47999 by default) and
advertises the actual bound port via mDNS. With a default-deny inbound firewall:

```bash
sudo ufw allow 47999/udp
# or
sudo firewall-cmd --permanent --add-port=47999/udp && sudo firewall-cmd --reload
```

mDNS discovery itself uses multicast UDP 5353. If discovery is blocked but you
know the peer address, use `--addr <ip:port>` with `connected pair` and
`connected send`.

## Server identity, shares, and grants

The daemon advertises itself with role `server` and capability metadata
separate from its Linux OS type. Clients that understand roles show it as a
**Server** and hide clipboard, media, phone, and remote-input controls that the
daemon does not implement. Older clients simply keep treating it as Linux.

The daemon also answers an authenticated NodeInfo/status RPC on its own QUIC
stream type. mDNS capability strings are discovery hints only; permission
checks always happen on the server for the requesting TLS fingerprint.

### Read-only shares

Configure named read-only shares:

```toml
[[shares]]
id = "photos"
name = "Photos"
path = "/srv/photos"
mode = "read_only"
```

Paths are relative to the config directory when not absolute. A missing share
directory is reported in status/logs as unavailable rather than crashing the
daemon. Overlapping or symlink-escaping paths are rejected at request time;
child symlinks are not listed. Share browsing and downloads use the normal
Connected Files browser on paired clients.

The built-in inbox is exposed as `/inbox` in that browser only when a device is
granted `inbox.read`. `/` lists the readable shares granted to that device.
Share write/upload modes are not enabled in this release.

### Optional per-device grants

File send/receive is implicit for every trusted device. Server extras are
explicit optional grants:

| Grant | Enables |
| --- | --- |
| `status.read` | Authenticated server status (storage, inbox, activity, visible shares) |
| `shares.read` | Browse/download configured read-only shares |
| `inbox.read` | Browse/download the daemon's received-files inbox |

Defaults for a trusted device without an explicit entry are `status.read` and
`shares.read`; inbox stays private until granted. Manage them locally:

```bash
connected grants
connected grants set "My Phone" status.read shares.read inbox.read
connected grants set "My Phone" status.read shares.read
```

`grants set` replaces the optional grant set. Allowed names are `status.read`,
`shares.read`, and `inbox.read`; file transfer is implicit and does not need to
be listed. Grants are stored atomically in `<state>/grants.json` and removed on
unpair. Revoking a grant immediately affects the next server request without
re-pairing.

Check a trusted server from the CLI:

```bash
connected status "nas"
connected --json status "nas"
```

This fetches authenticated status from that server using the same grant check
as mobile/desktop clients. It shows storage, inbox stats, active transfers,
visible shares, and warnings.

## Quick start

```bash
# Show daemon identity, role, capabilities, address, inbox, and current activity
connected status
connected status "My Server"   # remote authenticated server status

# List discovered and trusted devices
connected devices

# Wait for incoming pairing requests and approve/reject interactively
connected pair

# Or start pairing from this machine with another Connected device
connected pair "My Laptop"

# Pair with an explicit address when mDNS discovery is unavailable
connected pair --addr 192.168.1.42:47999
```

The initiating `connected pair "Name"` command prints this daemon's fingerprint
and waits for approval on the other device. On the other device, either run
`connected pair` before starting, or approve the request directly:

```bash
connected requests              # list pending requests
connected approve <fingerprint> # or a unique fingerprint prefix
connected reject <fingerprint>
```

Approval is always explicit. Pairing mode never auto-trusts an incoming request,
and approval is bound to the authenticated TLS fingerprint rather than the
peer-claimed device name or ID. The initiating side waits only a short time
(roughly 30 seconds) for the handshake, so approve requests promptly; running
`connected pair` with no arguments is the simplest way to be ready for an
incoming phone or desktop. Ctrl-C stops only that listener; the server keeps
running.

### Everyday commands and help

Run `connected help` for a plain-language command guide with examples, or
`connected help <command>` for one command:

```bash
connected help
connected help stop
connected help grants
```

Common shortcuts:

```bash
connected setup                 # one-command server setup
connected pair                  # wait for and approve a pairing
connected devices               # list devices
connected forget "Old Phone"    # remove trust (alias: unpair)
connected stop                  # stop the running server
connected start                 # start it again
connected restart               # restart after config changes
connected logs                  # follow logs; Ctrl-C stops only logs
connected autostart             # show whether startup at login is enabled
connected enable autostart      # start automatically at login
connected disable autostart     # stop starting at login; server keeps running
connected mode                  # show Desktop/Server mode
connected mode server           # switch to Server & CLI mode
connected mode desktop --launch # switch to Desktop mode and open the app
```

`connected daemon stop` and `connected pair --listen` remain as compatibility
aliases but are intentionally hidden from the main help.

### Send files

```bash
# Follow progress until every transfer finishes
connected send "My Laptop" ./photos ./report.pdf

# Return immediately with transfer IDs
connected send --detach "My Laptop" ./large-video.mkv --addr 192.168.1.42:47999

# Machine-readable NDJSON progress events
connected --json send "My Laptop" ./report.pdf
```

Each top-level path becomes its own tracked transfer; directories are sent
recursively by core. The device must already be trusted. If it is offline, the
command fails; this release does not queue transfers for offline devices.

Incoming files from trusted devices are accepted automatically by core and
saved into the configured inbox. Files from untrusted devices are rejected. If
a file with the same name already exists, core stores the new file under a
collision-safe name.

### Transfers and history

```bash
connected transfers
connected transfers --active
connected transfers --json --limit 20
connected cancel <transfer-id-or-prefix>
```

History persists across restarts (default limit 500 records) and records
direction, peer, filename, size, status, timestamps, and local paths where
known. Active transfers are recorded too. If the daemon stops while a transfer
is active, that record is marked `interrupted` on the next start; **active
transfers are not resumed after a daemon restart** in this release.

Completed outgoing transfers have no destination path on the sender (only the
source path); incoming completions record the final path inside the inbox.
Incoming folder/batch records use the top-level batch name and its path under
the inbox.

### Live events

```bash
connected events
connected --json events   # one JSON object per line
```

Event types include `pairing.requested`, `pairing.approved`,
`pairing.rejected`, `pairing.failed`, `device.found`, `device.lost`,
`device.trusted`, `device.unpaired`, `transfer.started`, `transfer.completed`,
`transfer.failed`, and `transfer.cancelled`. With `--json`, the first line is a
synthetic `stream.ready` marker (`seq: 0`) so scripts know the subscription is
active. Events are live-only and are not replayed after a daemon restart. A slow
consumer receives an `events.lagged` notice.

## Configuration

Default paths (all can be overridden for tests or custom deployments):

| Purpose | Default |
| --- | --- |
| Config file | `$XDG_CONFIG_HOME/connected-daemon/config.toml` (`~/.config/...`) |
| Identity and known peers | `$XDG_DATA_HOME/connected-daemon/core/` |
| Default inbox | `$XDG_DATA_HOME/connected-daemon/inbox/` |
| Transfer history | `$XDG_STATE_HOME/connected-daemon/history.json` |
| Socket and lock | `$XDG_RUNTIME_DIR/connected-daemon.sock` and `connected-node.lock` |

`connected config init` writes a documented example config; `connected config
check` validates it without starting the daemon. `connectedd --check-config`
does the same from the daemon binary. A missing config file means defaults.

Precedence for paths is CLI flag, environment variable, config file, default:

- `--config` / `CONNECTED_DAEMON_CONFIG` (both binaries)
- `--socket` / `CONNECTED_DAEMON_SOCKET` / `socket` in config (both binaries)
- `--data-dir` / `CONNECTED_DAEMON_DATA_DIR` (`connectedd`; the env var also affects the CLI's default socket resolution)
- `--state-dir` / `CONNECTED_DAEMON_STATE_DIR` (`connectedd`)
- `--runtime-dir` / `CONNECTED_DAEMON_RUNTIME_DIR` (`connectedd`; the env var also affects the CLI's default socket resolution)

Relative paths in the config file resolve against the config file's directory.
The socket path must fit the Unix socket path limit (about 104 bytes). An
existing runtime directory must be owned by the daemon user and mode `0700`;
the daemon refuses to run rather than silently changing permissions on a shared
directory such as `/tmp`.

Example with a receive hook:

```toml
name = "nas"
port = 47999
bind = "0.0.0.0"
inbox = "/srv/connected/inbox"
history_limit = 500
log_level = "info"

[[hooks]]
event = "transfer.received"
command = ["/usr/local/bin/import-file", "{path}", "{peer}"]
timeout_secs = 60
```

Restart the daemon after editing the config. `RUST_LOG` overrides `log_level`
for troubleshooting. Logs go to stderr (journald under systemd); file contents,
clipboard data, and input events are never logged.

## Local hooks

Hooks run local commands when selected events occur. They are configured only
by the local daemon user and are never remotely programmable.

| Event | When |
| --- | --- |
| `transfer.received` | An incoming file/folder completed and has a safe inbox path |
| `transfer.failed` | A transfer failed (not cancelled) |
| `device.trusted` | This daemon approved a pairing or an outbound pairing completed |
| `device.unpaired` | A device was unpaired locally or by the remote peer |

`command` is an argv array. The executable (`command[0]`) must be a literal
absolute path. Later arguments may contain placeholders, which are substituted
as **one literal argument each** and never passed through a shell:

| Placeholder | Events | Value |
| --- | --- | --- |
| `{transfer_id}` | received, failed | Transfer ID |
| `{path}` | received | Final local path inside the inbox |
| `{filename}` | received, failed | Filename or batch name |
| `{peer}` | received, failed | Peer device name |
| `{size}` | received | Total bytes |
| `{error}` | failed | Error message |
| `{direction}` | received, failed | `incoming` or `outgoing` |
| `{device_id}` | device events | Device ID (may be empty) |
| `{name}` | device events | Device name |
| `{fingerprint}` | device events | TLS fingerprint (may be empty on remote unpair) |

The same fields are returned as uppercase `CONNECTED_*` environment variables
(for example `CONNECTED_PATH`, `CONNECTED_PEER`), and a JSON object
`{"event": "...", ...}` is written to stdin. Peer-controlled values can contain
arbitrary characters, spaces, leading dashes, or shell metacharacters; handle
them as untrusted data in your hook.

Execution is best-effort: at most four hooks run concurrently, up to 64 are
queued, timed-out processes are killed, and failures are logged without
affecting transfer state. Hooks are not retried automatically. A slow or failed
hook cannot block the daemon's event loop, but it runs with the daemon user's
full privileges.

## Security model

- The control socket is created in a `0700` runtime directory with mode `0600`.
  On Linux the daemon verifies the peer UID with `SO_PEERCRED` before reading
  any request. Only the same user can control the daemon.
- There is no TCP/HTTP control endpoint. Only the normal Connected QUIC listener
  is reachable from the network.
- Incoming pairing requests are queued for explicit approval; no auto-trust.
- Pinned sends require an existing trusted device record and verify the peer's
  TLS certificate against that identity even when `--addr` is supplied.
- The daemon's filesystem provider is a virtual, read-only view containing only
  granted shares and (with `inbox.read`) the inbox. It never accepts arbitrary
  absolute paths or symlinks escaping a share root; writes remain rejected.
- Status/share RPCs are bound to the verified TLS fingerprint and require the
  matching grant. mDNS role/capability strings are display hints, never
  authorization.
- The daemon does not implement clipboard, media, telephony, remote commands,
  or remote input. Those core events are ignored and remote input is disabled.
- v1 is one daemon per Unix user. A system-wide daemon serving multiple users
  is out of scope and would require group authorization.

## CLI exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Local/configuration failure |
| `2` | Command-line usage error (from clap) |
| `3` | Daemon unavailable or IPC protocol error |
| `4` | Request failed (not found, ambiguous, not trusted, offline, pairing rejected, ...) |
| `5` | At least one followed transfer did not complete |

With `--json`, one-shot commands print pretty JSON to stdout; `send` without
`--detach` prints newline-delimited JSON events; `events --json` always emits
NDJSON. Errors go to stderr as JSON when `--json` is active.

## Development

```bash
just build-daemon
just test-daemon
cargo run -p connected-daemon --bin connectedd -- --config ./daemon.toml
cargo run -p connected-daemon --bin connected -- --socket /tmp/connected.sock status
```

The integration suite starts two real daemons on loopback, pairs them, sends
files (including names with shell metacharacters), verifies hooks/history,
cancels a large transfer, and checks single-instance and stale-socket behavior.
