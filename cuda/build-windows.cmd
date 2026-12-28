@echo off
setlocal
cd /d "%~dp0.."
if not defined CARGO_TARGET_DIR set "CARGO_TARGET_DIR=target"
set "DEST=%CD%\target\cuda-rtx-win"
if not exist "%DEST%" mkdir "%DEST%"
nvcc -std=c++17 --options-file cuda/rtx.options -Xptxas=-v -O3 -shared cuda\qtmc.cu -o "%DEST%\qtcu.dll" || exit /b 1
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -shared cuda\vnm.cu -o "%DEST%\vnmcu.dll" || exit /b 1
nvcc -std=c++17 --options-file cuda/rtx.options -O3 -shared cuda\atho.cu -o "%DEST%\athocu.dll" || exit /b 1
cargo build --release --locked --features cuda --bin noncefoundryminer || exit /b 1
copy /Y "%CARGO_TARGET_DIR%\release\noncefoundryminer.exe" "%DEST%\" || exit /b 1
python cuda\package-windows.py || exit /b 1
