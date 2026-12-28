#!/bin/sh
# Fedora-csomag készítése. A kész .rpm a KI mappába kerül (alapból a projekt gyökerébe).
set -eu
cd "$(dirname "$0")/../.."
KI=${KI:-.}
V=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/SOURCES" "$KI"
tar --exclude=./target --exclude=./.git --exclude='*.deb' --exclude='*.rpm' --exclude='*.pkg.tar.zst' \
    --transform "s,^\.,carin-$V," -czf "$T/SOURCES/carin-$V.tar.gz" .
rpmbuild -bb --define "_topdir $T" --define "carin_version $V" csomagok/fedora/carin.spec
cp "$T"/RPMS/*/carin-*.rpm "$KI/"
