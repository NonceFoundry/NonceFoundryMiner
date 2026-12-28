#!/usr/bin/env bash
set -eu
d=$(mktemp -d)
for f in hive/h-*.sh; do bash -n "$f"; done
sed "s|/run/noncefoundryminer-hive|$d|g" hive/h-stats.sh > "$d/stats.sh"
CUSTOM_CONFIG_FILENAME="$d/rig.conf"
CUSTOM_TEMPLATE="qtmc1$(printf 'a%.0s' {1..40}).box"
CUSTOM_USER_CONFIG='dual=varv cpu-wallet=big1qfj59xc4uzaynr2cef4l8kj5jcqef0vmc4tmkgz threads=2 intensity=auto'
source hive/h-config.sh
jq -e '.cpu.threads==2 and .gpu.intensity=="auto" and .cpu.worker=="box_cpu"' "$CUSTOM_CONFIG_FILENAME"
echo '{"kind":"GPU","algo":"qtmc","idx":0,"bus":1,"mhs":800,"good":12,"bad":1,"up":120}' > "$d/gpu-0.json"
echo '{"kind":"CPU","algo":"varv","idx":0,"hps":3456,"good":17,"bad":2,"up":130}' > "$d/cpu-0.json"
gpu_stats='{"temp":[55],"fan":[60],"bus_numbers":[1]}'
source "$d/stats.sh"
echo "$stats"
jq -e '.algo2=="varv" and .ar2==[17,2] and .ar==[12,1] and .temp==[55] and .hs2==[3.456]' <<< "$stats"
[[ $khs2 == 3.456 && $khs == 800000 ]]
CUSTOM_USER_CONFIG='devices=0,2'
source hive/h-config.sh
[[ $(sed -n 4p "$CUSTOM_CONFIG_FILENAME") == 0,2 ]]
CUSTOM_USER_CONFIG="dual=bi3 cpu-wallet=invalid"
if source hive/h-config.sh; then exit 1;fi
echo PASS
