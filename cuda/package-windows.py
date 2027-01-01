from pathlib import Path
import json, sys
import re
import subprocess
import zipfile

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "tools"))
from release_privacy import staging
base = Path(sys.argv[1]).resolve() if len(sys.argv)>1 else root / "target" / "cuda-rtx-win"
exe = base / "noncefoundryminer.exe"
catalog = json.loads(subprocess.check_output([str(exe), "--list-coins"]))
(root / 'target').mkdir(exist_ok=True)
dest = root / "target" / f"NonceFoundryMiner-{catalog['version']}-Windows-x64.zip"
assets = {"athocu.dll": (base / "athocu.dll").read_bytes(), exe.name: exe.read_bytes(), "qtcu.dll": (base / "qtcu.dll").read_bytes(),
          "THIRD-PARTY-NOTICES.txt": (root / "THIRD-PARTY-NOTICES.txt").read_bytes(),
          "LICENSE": (root / "LICENSE").read_bytes()}


if any(c["symbol"]=="vnm" for c in catalog["coins"]):
    assets["vnmcu.dll"]=(base/"vnmcu.dll").read_bytes()

def launcher(coin, pool, gpu, custom=False):
    if not re.fullmatch(r"[A-Z0-9_-]+", coin):
        raise ValueError(f"Invalid coin symbol {coin!r}")
    if not custom and coin!='VNM' and not re.fullmatch(r"(?:stratum[+](?:tcp|ssl|tls)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}", pool):
        raise ValueError(f"Invalid default pool for {coin}")
    if f"start_{coin}.bat" in assets:
        raise ValueError(f"Duplicate launcher for {coin}")
    bat=f"""@echo off
setlocal EnableExtensions DisableDelayedExpansion
cd /d "%~dp0"
title NonceFoundry Miner - {coin} - {'GPU' if gpu else 'CPU'}

rem Set your public payout address below or leave it blank to be prompted.
set "WALLET="
set "WORKER=rig01"
set "POOL={pool}"
"""
    if gpu: bat+='set "DEVICES=all"\n'
    if coin=="VNM": bat+='echo Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm\necho Pool %POOL%\nif not defined POOL set /p "POOL=VNM Stratum host:port: "\nif not defined POOL exit /b 1\nif not defined WALLET set /p "WALLET=Public VNM address: "\nset "BACKEND=opencl"\n'
    if not custom and coin!="VNM":
        bat+=f'if not defined WALLET set /p "WALLET=Public {coin} address: "\n'
    if not custom:bat+='if not defined WALLET exit /b 1\nset /p "WORKER=Worker name [rig01]: "\n'
    if custom:
        bat+='''rem Enter the parameters specified by your coin. Never enter private keys.
set "PARAM_N="
set "PARAM_R="
set "PARAM_KEY="
if not defined POOL set /p "POOL=Pool host:port: "
if not defined PARAM_N set /p "PARAM_N=Yespower N: "
if not defined PARAM_R set /p "PARAM_R=Yespower R: "
if not defined PARAM_KEY set /p "PARAM_KEY=Personalization string (optional): "
'''
    args='-a yespower --param-n "!PARAM_N!" --param-r "!PARAM_R!" --param-key "!PARAM_KEY!"' if custom else '--coin '+coin
    bat+='\nsetlocal EnableDelayedExpansion\n".\\noncefoundryminer.exe" '+args+' --pool "!POOL!" --address "!WALLET!" --worker "!WORKER!"'
    if gpu:bat+=' --devices "!DEVICES!"'
    if coin=="VNM":bat+=' --backend "!BACKEND!"'
    if not custom:bat+=' --watchdog 60'
    bat+='\nset "RC=!errorlevel!"\npause\nexit /b !RC!\n'
    assets['start_'+coin+'.bat']=bat.replace('\n','\r\n').encode('ascii')

for item in catalog["coins"]:
    if item["symbol"]=="imn":
        for mode in ("PPLNS","SOLO"):
            name="start_IMN"+("_SOLO" if mode=="SOLO" else "")+".bat"
            launcher_text=f"""@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0"
set "WALLET="
if not defined WALLET set /p "WALLET=Public IMN address: "
set "RIG=rig01"
set /p "RIG=Worker name [rig01]: "
if not defined WALLET exit /b 1
setlocal EnableDelayedExpansion
".\\noncefoundryminer.exe" --coin IMN --pool noncefoundry.online:{19462 if mode=="SOLO" else 19461} --address "!WALLET!" --worker "!RIG!" --device 0 --watchdog 60
set "RC=!errorlevel!"
pause
exit /b !RC!
"""
            assets[name]=launcher_text.replace("\n","\r\n").encode("ascii")
        continue
    if item["symbol"]=="atho":
        for mode in ("PPLNS","SOLO"):
            name="start_ATHO"+("_SOLO" if mode=="SOLO" else "")+".bat"
            launcher_text=f"""@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0"
set "WALLET="
set "DEVICES=all"
if not defined WALLET set /p "WALLET=Public ATHO address: "
set "RIG=rig01"
set /p "RIG=Worker name [rig01]: "
if not defined WALLET exit /b 1
setlocal EnableDelayedExpansion
".\\noncefoundryminer.exe" --coin ATHO --pool tls://noncefoundry.online:19511 --mode {mode} --address "!WALLET!" --worker "!RIG!" --devices "!DEVICES!" --watchdog 60
set "RC=!errorlevel!"
pause
exit /b !RC!
"""
            assets[name]=launcher_text.replace("\n","\r\n").encode("ascii")
        continue
    if item["symbol"]=="vnm":
        launcher("VNM",item["pool"],True)
        assets["start_VNM_SOLO.bat"]=assets["start_VNM.bat"].replace(b"19501",b"19502").replace(b"VNM - GPU",b"VNM SOLO - GPU")
    else:
        coin=item["symbol"].upper()
        launcher(coin, item["pool"], not item["cpu"])
        assets[f"start_{coin}_SOLO.bat"]=assets[f"start_{coin}.bat"].replace(item["pool"].encode(),item["solo_pool"].encode()).replace(f" - {coin} - ".encode(),f" - {coin} SOLO - ".encode())
launcher("YESPOWER", "", False, custom=True)

assets["start_DUAL.bat"] = (root / "start_dual.bat").read_bytes()
assets["config.example.json"] = (root / "config.example.json").read_bytes()
assets["CHANGELOG.md"] = (root / "CHANGELOG.md").read_bytes()
assets["README.md"] = (root / "README.md").read_bytes()
for name, flags in {"diagnostics":"--diagnostics", "benchmark":"--bench-all 15 --no-tune", "check_config":"--check-config config.json"}.items():
    assets[name+".bat"] = (f'@echo off\nsetlocal\ncd /d "%~dp0"\nnoncefoundryminer.exe {flags}\n'
                           'set "RC=%errorlevel%"\npause\nexit /b %RC%\n').replace('\n','\r\n').encode()

with staging(dest) as tmp, zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as archive:
    for name, data in assets.items():
        archive.writestr(name, data)
print(dest)
