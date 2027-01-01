#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(python3 tools/sync_version.py)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/noncefoundryminer"
binary=${1:-target/cuda-rtx-linux/noncefoundryminer}
install -m 644 "$(dirname "$binary")/libqtcu.so" "$tmp/noncefoundryminer/"
install -m 644 "$(dirname "$binary")/libathocu.so" "$tmp/noncefoundryminer/"
"$binary" --list-coins | grep -q "\"version\":\"$version\"" || { echo "Binary is not version $version, rebuild it first" >&2; exit 1; }
if "$binary" --list-coins | grep -q '"symbol":"vnm"'; then
    install -m 644 hive/VNM.md "$(dirname "$binary")/libvnmcu.so" "$tmp/noncefoundryminer/"
fi
install -m 755 "$binary" hive/h-*.sh "$tmp/noncefoundryminer/"
install -m 644 hive/h-manifest.conf LICENSE THIRD-PARTY-NOTICES.txt README.md CHANGELOG.md "$tmp/noncefoundryminer/"
# HiveOS reads the miner name and version from this filename.
package="$tmp/noncefoundryminer-$version.tar.gz"
tar -C "$tmp" --owner=0 --group=0 -czf "$package" noncefoundryminer
python3 tools/release_privacy.py "$package"
bash tests/hive_install.sh "$package"
mv "$package" "${2:-target}/"
