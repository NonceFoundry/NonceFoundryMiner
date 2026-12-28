#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/noncefoundryminer"
binary=${1:-target/cuda-rtx-linux/noncefoundryminer}
install -m 644 "$(dirname "$binary")/libqtcu.so" "$tmp/noncefoundryminer/"
install -m 644 "$(dirname "$binary")/libathocu.so" "$tmp/noncefoundryminer/"
if "$binary" --list-coins | grep -q '"symbol":"vnm"'; then
    install -m 644 hive/VNM.md "$(dirname "$binary")/libvnmcu.so" "$tmp/noncefoundryminer/"
fi
install -m 755 "$binary" hive/h-*.sh "$tmp/noncefoundryminer/"
install -m 644 hive/h-manifest.conf LICENSE THIRD-PARTY-NOTICES.txt README.md CHANGELOG.md "$tmp/noncefoundryminer/"
tar -C "$tmp" --owner=0 --group=0 -czf "${2:-noncefoundryminer-2.2.0-HiveOS.tar.gz}" noncefoundryminer
