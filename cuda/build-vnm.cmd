@echo off
setlocal
cd /d "%~dp0.."
cargo build --locked --release --target-dir target\vnm || exit /b 1
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -shared cuda\vnm.cu -o target\vnm\release\vnmcu.dll || exit /b 1
