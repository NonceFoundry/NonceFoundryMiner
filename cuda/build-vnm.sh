#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
dest=target/vnm/release
mkdir -p "$dest"
cargo build --locked --release --target-dir target/vnm
nvcc -std=c++17 --options-file cuda/rtx.options -Xcompiler=-fPIC -O3 -shared cuda/vnm.cu -o "$dest/libvnmcu.so"
