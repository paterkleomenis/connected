#!/bin/sh
# Install the Connected Linux package (Desktop + Server & CLI).
#
# Usage:
#   ./install.sh [--prefix /usr/local]
#
# The same binaries work in both modes. Connected automatically runs Desktop
# when launched from a graphical session and Server/CLI on headless systems.
set -eu

PREFIX=/usr/local
while [ "$#" -gt 0 ]; do
  case "$1" in
    --prefix)
      [ "$#" -ge 2 ] || { echo "--prefix needs a directory" >&2; exit 2; }
      PREFIX=$2
      shift 2
      ;;
    --prefix=*)
      PREFIX=${1#--prefix=}
      shift
      ;;
    -h|--help)
      sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
BIN_DIR="$PREFIX/bin"
APPS_DIR="$PREFIX/share/applications"
ICON_DIR="$PREFIX/share/icons/hicolor/512x512/apps"

for file in connected connectedd connected-desktop; do
  if [ ! -f "$DIR/$file" ]; then
    echo "Missing $file in $DIR" >&2
    exit 1
  fi
done

if [ "$(id -u)" -eq 0 ]; then
  SUDO=
else
  SUDO=sudo
fi

$SUDO install -d "$BIN_DIR"
$SUDO install -d "$APPS_DIR"
$SUDO install -d "$ICON_DIR"
$SUDO install -m 0755 "$DIR/connected" "$DIR/connectedd" "$DIR/connected-desktop" "$BIN_DIR/"
if [ -f "$DIR/connected-desktop.desktop" ]; then
  $SUDO install -m 0644 "$DIR/connected-desktop.desktop" "$APPS_DIR/connected-desktop.desktop"
fi
if [ -f "$DIR/connected-desktop.png" ]; then
  $SUDO install -m 0644 "$DIR/connected-desktop.png" "$ICON_DIR/connected-desktop.png"
fi

echo "Installed Connected to $BIN_DIR"
if [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
  echo "Desktop session detected. Open Connected from your app menu, or run: connected"
else
  echo "No graphical desktop session detected. This computer will run as Server & CLI."
  echo "Finish setup with: connected setup"
fi
