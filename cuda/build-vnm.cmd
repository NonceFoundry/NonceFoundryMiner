@echo off
setlocal
cd /d "%~dp0.."
set "CARGO_TARGET_DIR=target\vnm"
python tools/build_private.py || exit /b 1
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -shared cuda\vnm.cu -o target\vnm\release\vnmcu.dll || exit /b 1
