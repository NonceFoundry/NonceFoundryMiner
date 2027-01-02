#!/usr/bin/env bash
set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
tar -xzf "$1" -C "$d"
cd "$d/noncefoundryminer"
test -s libvnmcu.so
test -s VNM.md
./noncefoundryminer --list-coins | grep -q '"symbol":"vnm"'
sed -i "s|/run/noncefoundryminer-hive|$d|g" h-run.sh h-stats.sh
printf 'CUSTOM_CONFIG_FILENAME=%s/conf\nCUSTOM_LOG_BASENAME=%s/log\n' "$d" "$d" > h-manifest.conf
source h-manifest.conf
CUSTOM_TEMPLATE="t$(printf 'a%.0s' {1..33}).rig"
CUSTOM_URL=stratum+tcp://127.0.0.1:19502
CUSTOM_USER_CONFIG='coin=vnm devices=2,0 backend=cuda batch=262144'
source h-config.sh
mv noncefoundryminer original
printf '#!/bin/bash\necho "$@" > args\n' > noncefoundryminer
chmod +x noncefoundryminer
bash h-run.sh
grep -Fq -- '--coin vnm --backend cuda --batch 262144 --watchdog 60 --devices 2,0' args
for opt in devices=0,,2 batch=0 backend=other coin=bi3; do
    CUSTOM_USER_CONFIG="coin=vnm $opt"
    if source h-config.sh; then exit 1; fi
done
CUSTOM_USER_CONFIG=coin=vnm
CUSTOM_URL=stratum+ssl://example.org:19501
source h-config.sh
grep -qx all "$CUSTOM_CONFIG_FILENAME"
if grep -q -- --batch "$CUSTOM_CONFIG_FILENAME"; then exit 1; fi
CUSTOM_URL=""
source h-config.sh
grep -Fxq "stratum+tcp://noncefoundry.online:19501" "$CUSTOM_CONFIG_FILENAME"
CUSTOM_URL=invalid
if source h-config.sh; then exit 1; fi
echo '{"kind":"GPU","algo":"vnm","idx":2,"bus":1,"mhs":80,"good":12,"bad":3,"stale":2,"up":120}' > "$d/gpu-2.json"
gpu_stats='{"temp":[55],"fan":[60],"bus_numbers":[1]}'
source h-stats.sh
echo "$stats"
jq -e '.algo=="vnm" and .ar==[12,3] and .stale==2 and .rejected==1 and .temp==[55]' <<< "$stats"
[[ $khs == 80000 ]]
echo PASS
