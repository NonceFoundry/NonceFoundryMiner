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
# HiveOS reads the miner name and version from this filename.
out=${2:-noncefoundryminer-2.3.0.tar.gz}
tar -C "$tmp" --owner=0 --group=0 -czf "$tmp/package.tar.gz" noncefoundryminer
python3 tools/release_privacy.py "$tmp/package.tar.gz"
mv "$tmp/package.tar.gz" "$out"
