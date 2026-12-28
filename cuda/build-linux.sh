#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
dest="$PWD/target/cuda-rtx-linux"
mkdir -p "$dest"
nvcc -std=c++17 --options-file cuda/rtx.options -Xptxas=-v -O3 -Xcompiler=-fPIC -shared cuda/qtmc.cu -o "$dest/libqtcu.so"
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -Xcompiler=-fPIC -shared cuda/vnm.cu -o "$dest/libvnmcu.so"
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -Xcompiler=-fPIC -shared cuda/atho.cu -o "$dest/libathocu.so"
cargo build --release --locked --features cuda --bin noncefoundryminer
cp "${CARGO_TARGET_DIR:-target}/release/noncefoundryminer" "$dest/"
