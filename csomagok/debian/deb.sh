#!/bin/sh
# Debian-csomag készítése. A kész .deb a KI mappába kerül (alapból a projekt gyökerébe).
set -eu
cd "$(dirname "$0")/../.."
KI=${KI:-.}
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
A=$(dpkg --print-architecture)
cargo build --release --locked
D=$(mktemp -d)
trap 'rm -rf "$D"' EXIT
chmod 755 "$D"
DESTDIR="$D" ./install.sh
install -Dm644 data/copyright "$D/usr/share/doc/carin/copyright"
mkdir "$D/DEBIAN"
cat > "$D/DEBIAN/control" <<C
Package: carin
Version: $V
Architecture: $A
Maintainer: Carin <carin@localhost>
Section: utils
Priority: optional
Conflicts: fajlkezelo
Replaces: fajlkezelo
Depends: libc6 (>= 2.36), libgtk-4-1 (>= 4.12), libgtksourceview-5-0, librsvg2-common, adwaita-icon-theme, shared-mime-info, libarchive-tools
Recommends: gvfs, gvfs-backends, gnome-keyring, pkexec, libc-gconv-modules-extra
Suggests: cifs-utils, libfuse2t64
Description: Two-pane graphical file manager
 Two panes or tabs, three view sizes, preview, archives, network drives
 (SMB, CIFS, SFTP, NFS), safe, cancellable file operations and a text editor.
C
mkdir -p "$KI"
dpkg-deb --root-owner-group --build "$D" "$KI/carin_${V}_${A}.deb"
