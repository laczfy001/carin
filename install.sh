#!/bin/sh
# A lefordított Carin fájljainak telepítése. Minden csomag ezt használja.
#   DESTDIR=célgyökér PREFIX=/usr ./install.sh
# A BIN a kész program helye; üres értéknél csak az adatfájlok települnek.
set -eu
cd "$(dirname "$0")"
P="${DESTDIR:-}${PREFIX:-/usr}"
BIN=${BIN-target/release/carin}
if [ -n "$BIN" ]; then
    install -Dm755 "$BIN" "$P/bin/carin"
fi
install -Dm644 data/hu.carin.Carin.desktop "$P/share/applications/hu.carin.Carin.desktop"
install -Dm644 data/hu.carin.Carin.svg "$P/share/icons/hicolor/scalable/apps/hu.carin.Carin.svg"
for s in 16 24 32 48; do
    install -Dm644 "data/kis-ikonok/$s.png" "$P/share/icons/hicolor/${s}x${s}/apps/hu.carin.Carin.png"
done
install -Dm644 README.md "$P/share/doc/carin/README.md"
