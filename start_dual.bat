@echo off
setlocal
cd /d "%~dp0"
if not exist "config.json" (
    copy /-Y "config.example.json" "config.json" >nul
    if errorlevel 1 exit /b 1
)
set "MINER=%~dp0noncefoundryminer.exe"
if not exist "%MINER%" set "MINER=%~dp0target\release\noncefoundryminer.exe"
"%MINER%" --check-config config.json
if errorlevel 1 goto done
"%MINER%" --config config.json
:done
set "RC=%errorlevel%"
pause
exit /b %RC%
