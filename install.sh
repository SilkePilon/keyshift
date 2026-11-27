#!/usr/bin/env bash
# Build and install Keyshift for the current user (default prefix ~/.local).
#   ./install.sh            install
#   ./install.sh --uninstall
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"
BINDIR="$PREFIX/bin"
DATADIR="$PREFIX/share"
APP_ID="io.github.SilkePilon.Keyshift"
EXT_UUID="keyshift@silkepilon.github.io"
EXT_DIR="$HOME/.local/share/gnome-shell/extensions/$EXT_UUID"
cd "$(dirname "$0")"

refresh_caches() {
  gtk4-update-icon-cache -q -t -f "$DATADIR/icons/hicolor" 2>/dev/null \
    || gtk-update-icon-cache -q -t -f "$DATADIR/icons/hicolor" 2>/dev/null || true
  update-desktop-database -q "$DATADIR/applications" 2>/dev/null || true
}

UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"

if [[ "${1:-}" == "--uninstall" ]]; then
  systemctl --user disable --now keyshift-auto.timer 2>/dev/null || true
  rm -f "$UNIT_DIR/keyshift-auto.service" "$UNIT_DIR/keyshift-auto.timer"
  systemctl --user daemon-reload 2>/dev/null || true
  gnome-extensions disable "$EXT_UUID" 2>/dev/null || true
  rm -f "$BINDIR/keyshift" \
        "$DATADIR/applications/$APP_ID.desktop" \
        "$DATADIR/metainfo/$APP_ID.metainfo.xml" \
        "$DATADIR/icons/hicolor/scalable/apps/$APP_ID.svg" \
        "$DATADIR/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg"
  rm -rf "$EXT_DIR"
  refresh_caches
  echo "Keyshift removed. Your saved keys stay in the login keyring and ~/.config/keyshift."
  exit 0
fi

# Earlier builds used another app ID / extension UUID; clean those up.
LEGACY_ID="io.github.silke.Keyshift"
LEGACY_UUID="keyshift@silke.github.io"
if [[ -e "$HOME/.local/share/gnome-shell/extensions/$LEGACY_UUID" || -e "$DATADIR/applications/$LEGACY_ID.desktop" ]]; then
  gnome-extensions disable "$LEGACY_UUID" 2>/dev/null || true
  enabled=$(gsettings get org.gnome.shell enabled-extensions 2>/dev/null || echo "@as []")
  gsettings set org.gnome.shell enabled-extensions "${enabled//, \'$LEGACY_UUID\'/}" 2>/dev/null || true
  enabled=$(gsettings get org.gnome.shell enabled-extensions 2>/dev/null || echo "@as []")
  gsettings set org.gnome.shell enabled-extensions "${enabled//\'$LEGACY_UUID\'/}" 2>/dev/null || true
  rm -rf "$HOME/.local/share/gnome-shell/extensions/$LEGACY_UUID"
  rm -f "$DATADIR/applications/$LEGACY_ID.desktop" \
        "$DATADIR/metainfo/$LEGACY_ID.metainfo.xml" \
        "$DATADIR/icons/hicolor/scalable/apps/$LEGACY_ID.svg" \
        "$DATADIR/icons/hicolor/symbolic/apps/$LEGACY_ID-symbolic.svg"
fi

cargo build --release --locked 2>/dev/null || cargo build --release

install -Dm755 target/release/keyshift "$BINDIR/keyshift"
sed "s|@BINDIR@|$BINDIR|g" data/$APP_ID.desktop.in > /tmp/$APP_ID.desktop.$$
install -Dm644 /tmp/$APP_ID.desktop.$$ "$DATADIR/applications/$APP_ID.desktop"
rm -f /tmp/$APP_ID.desktop.$$
install -Dm644 data/$APP_ID.metainfo.xml "$DATADIR/metainfo/$APP_ID.metainfo.xml"
install -Dm644 data/icons/$APP_ID.svg "$DATADIR/icons/hicolor/scalable/apps/$APP_ID.svg"
install -Dm644 data/icons/$APP_ID-symbolic.svg "$DATADIR/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg"
refresh_caches

# Background check for auto-switching, usage and credit (every 2 minutes)
mkdir -p "$UNIT_DIR"
cat > "$UNIT_DIR/keyshift-auto.service" <<UNIT
[Unit]
Description=Keyshift: apply auto-switch rules, refresh usage and credit

[Service]
Type=oneshot
ExecStart=$BINDIR/keyshift auto
Nice=10
UNIT
cat > "$UNIT_DIR/keyshift-auto.timer" <<UNIT
[Unit]
Description=Run Keyshift's background check every 2 minutes

[Timer]
OnStartupSec=1min
OnUnitActiveSec=2min
AccuracySec=20s

[Install]
WantedBy=timers.target
UNIT
systemctl --user daemon-reload
systemctl --user enable --now keyshift-auto.timer >/dev/null 2>&1 || echo "Couldn't enable keyshift-auto.timer (systemd user session missing?)"

# Top bar extension
rm -rf "$EXT_DIR"
mkdir -p "$EXT_DIR"
cp -r extension/$EXT_UUID/. "$EXT_DIR/"
if ! gnome-extensions enable "$EXT_UUID" 2>/dev/null; then
  # The shell only scans for new extensions at login; enable it for next time.
  enabled=$(gsettings get org.gnome.shell enabled-extensions)
  if [[ "$enabled" != *"'$EXT_UUID'"* ]]; then
    if [[ "$enabled" == "@as []" || "$enabled" == "[]" ]]; then
      gsettings set org.gnome.shell enabled-extensions "['$EXT_UUID']"
    else
      gsettings set org.gnome.shell enabled-extensions "${enabled%]}, '$EXT_UUID']"
    fi
  fi
  echo "Top bar indicator installed. Log out and back in to load it (GNOME Shell only picks up new extensions at login)."
fi

echo "Keyshift installed to $BINDIR/keyshift"
