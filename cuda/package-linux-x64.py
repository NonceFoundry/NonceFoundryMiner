import sys, json, re, subprocess, tarfile, io
from pathlib import Path

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "tools"))
from release_privacy import staging
src = Path(sys.argv[1]).resolve() if len(sys.argv)>1 else root / 'target' / 'cuda-rtx-linux'
exe = src / 'noncefoundryminer'
info = json.loads(subprocess.check_output([str(exe), '--list-coins']))
(root / 'target').mkdir(exist_ok=True)
dest = root / 'target' / f"NonceFoundryMiner-{info['version']}-Linux-x64.tar.gz"
header = '''#!/bin/sh
set -eu
cd "$(dirname "$0")"
WORKER=rig01
WALLET=""
'''
scripts = {}
for item in info['coins']:
    name = item['symbol'].upper()
    if name=="IMN":
        for mode in ("PPLNS","SOLO"):
            scripts["IMN"+("_SOLO" if mode=="SOLO" else "")]=header+f'''if [ -z "$WALLET" ]; then printf "Public IMN address: "; IFS= read -r WALLET; fi
printf "Worker name [$WORKER]: "
IFS= read -r RIG
[ -n "$WALLET" ] || exit 1
exec ./noncefoundryminer --coin IMN --watchdog 60 --worker "${{RIG:-$WORKER}}" --pool noncefoundry.online:{19462 if mode=="SOLO" else 19461} --address "$WALLET" "$@"
'''
        continue
    if name=="ATHO":
        for mode in ("PPLNS","SOLO"):
            scripts["ATHO"+("_SOLO" if mode=="SOLO" else "")]=header+f'''if [ -z "$WALLET" ]; then printf "Public ATHO address: "; IFS= read -r WALLET; fi
printf "Worker name [$WORKER]: "
IFS= read -r RIG
[ -n "$WALLET" ] || exit 1
exec ./noncefoundryminer --coin ATHO --watchdog 60 --worker "${{RIG:-$WORKER}}" --mode {mode} --pool tls://noncefoundry.online:19511 --address "$WALLET" "$@"
'''
        continue
    pool = item['pool']
    if not re.fullmatch('[A-Z0-9_-]+',name) or name in scripts or name == 'YESPOWER':
        raise ValueError(name)
    if name!="VNM" and not re.fullmatch(r'(?:stratum[+](?:tcp|ssl|tls)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}',pool):
        raise ValueError(pool)
    scripts[name] = header + f'POOL="{pool}"\nexec ./noncefoundryminer --coin {name} --watchdog 60 --pool "$POOL" --worker "$WORKER" --address "$WALLET" "$@"\n'
    if name!="VNM":
        prompt=f'if [ -z "$WALLET" ]; then printf "Public {name} address: "; IFS= read -r WALLET; fi\n[ -n "$WALLET" ] || exit 1\n'
        scripts[name]=scripts[name].replace('exec ./',prompt+'exec ./')
    if name=="VNM":
        prompt='echo "Veinium mainnet launches 2 January 2027 at 17:00 UTC. Mining opens once the node is synced. Check https://noncefoundry.online/vnm"\necho "Pool $POOL"\nif [ -z "$POOL" ]; then printf "VNM Stratum host:port: "; IFS= read -r POOL; fi\n[ -n "$POOL" ] || exit 1\nif [ -z "$WALLET" ]; then printf "Public VNM address: "; IFS= read -r WALLET; fi\n'
        scripts[name]=scripts[name].replace('exec ./',prompt+'[ -n "$WALLET" ] || exit 1\nexec ./')
        scripts['VNM_SOLO']=scripts[name].replace('19501','19502')
    if name!="VNM":
        scripts[name+"_SOLO"]=scripts[name].replace(pool,item["solo_pool"])
scripts['YESPOWER'] = header + '''printf 'Pool host:port: '
IFS= read -r pool
printf 'Yespower N: '
IFS= read -r n
printf 'Yespower R: '
IFS= read -r r
printf 'Personalization string (optional): '
IFS= read -r key
exec ./noncefoundryminer -a yespower --param-n "$n" --param-r "$r" --param-key "$key" --pool "$pool" --worker "$WORKER" --address "$WALLET" "$@"
'''
with staging(dest) as tmp, tarfile.open(tmp,'w:gz') as archive:
    def add(name,data,mode):
        entry = tarfile.TarInfo('NonceFoundry/'+name)
        entry.mode = mode
        entry.size = len(data)
        archive.addfile(entry,io.BytesIO(data))
    for file in [exe,src/'libqtcu.so',src/'libathocu.so',root/'LICENSE',root/'THIRD-PARTY-NOTICES.txt',root/'CHANGELOG.md',root/'README.md',root/'config.example.json']:
        add(file.name,file.read_bytes(),0o755 if file == exe else 0o644)
    if 'VNM' in scripts:
        add('libvnmcu.so',(src/'libvnmcu.so').read_bytes(),0o644)
    prelude = header.split('WORKER=')[0]
    for name, flags in {"diagnostics":"--diagnostics", "benchmark":"--bench-all 15 --no-tune", "check_config":"--check-config config.json"}.items():
        add(name+'.sh', (prelude+'exec ./noncefoundryminer '+flags+'\n').encode(), 0o755)
    add('start_DUAL.sh', (prelude+"""if [ ! -e config.json ]; then cp -n config.example.json config.json; fi
./noncefoundryminer --check-config config.json
exec ./noncefoundryminer --config config.json
""").encode(), 0o755)
    for name,script in scripts.items():
        add(f'start_{name}.sh',script.encode(),0o755)
print(dest)
