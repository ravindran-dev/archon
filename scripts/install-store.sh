#!/bin/sh
# Builds Archon and its store window and installs them for this user.
# usage: scripts/install-store.sh [PREFIX]   (default: ~/.local)
set -eu
cd "$(dirname "$0")/.."
prefix=${1:-$HOME/.local}
case $prefix in /*) ;; *) echo "PREFIX must be an absolute path" >&2; exit 2 ;; esac

cargo build --release --locked -p archon-cli -p archon-store
out=${CARGO_TARGET_DIR:-target}/release
for program in archon archon-install-helper archon-store; do
    # beside the old one first: a running program is replaced, not overwritten
    install -Dm755 "$out/$program" "$prefix/bin/.$program.new"
    mv -f "$prefix/bin/.$program.new" "$prefix/bin/$program"
done
data=crates/archon-store/data
install -Dm644 "$data/org.dmon.Archon.svg" "$prefix/share/icons/hicolor/scalable/apps/org.dmon.Archon.svg"
# an index from before would hide the new icon
icons=$prefix/share/icons/hicolor
if [ -f "$icons/icon-theme.cache" ]; then
    gtk-update-icon-cache -q -f -t "$icons" || rm -f "$icons/icon-theme.cache"
fi
touch "$icons"
install -d "$prefix/share/applications"
# the desktop may not have PREFIX/bin on its PATH
sed "s|^Exec=archon-store|Exec=\"$prefix/bin/archon-store\"|" "$data/org.dmon.Archon.desktop" \
    > "$prefix/share/applications/org.dmon.Archon.desktop"
update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
echo "Installed in $prefix. AUR apps also need this once, with your password: archon setup-helper"
