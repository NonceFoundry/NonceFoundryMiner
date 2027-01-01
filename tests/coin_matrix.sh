#!/usr/bin/env bash
# Validate HiveOS profiles without opening any pool connection.
set -eu
version=$(sed -n 's/^CUSTOM_VERSION=//p' hive/h-manifest.conf)
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
CUSTOM_CONFIG_FILENAME="$d/rig.conf"
CUSTOM_URL=""
gpu_stats='{"temp":[61],"fan":[50],"bus_numbers":[3]}'
sed "s|/run/noncefoundryminer-hive|$d|g" hive/h-stats.sh > "$d/stats.sh"
for gpu in qtmc eproof vnm atho; do
    case "$gpu" in
        qtmc) addr=qtmc1$(printf 'a%.0s' {1..40}) ;;
        eproof) addr=ep00000000000000000000000000000000000000000000000000000000000000004eff7aca ;;
        atho) addr=A$(printf 'a%.0s' {1..52}) ;;
        vnm) addr=VAfDvbsAhdSLFLm4iNKJwn454K32pQL4Ne ;;
    esac
    CUSTOM_TEMPLATE="$addr.rig"
    backup=backup.invalid:444
    if [[ $gpu == atho ]]; then backup=tls://$backup;fi
    opts="coin=$gpu backup=$backup retries=2 retry-pause=3 watchdog=45 failback=30 devices=0 intensity=90 temp-stop=81 temp-resume=72"
    CUSTOM_USER_CONFIG="$opts"
    source hive/h-config.sh
    grep -Fxq -- '--watchdog' "$CUSTOM_CONFIG_FILENAME"
    grep -Fxq -- "$backup" "$CUSTOM_CONFIG_FILENAME"
    for cpu in varv bi3; do
        wallet=big1qfj59xc4uzaynr2cef4l8kj5jcqef0vmc4tmkgz
        if [[ $cpu == bi3 ]];then wallet=bi31qehd42s7vgzf2e6lqfvxhh4y2scrx8xykm6mcde;fi
        CUSTOM_USER_CONFIG="$opts dual=$cpu cpu-wallet=$wallet cpu-backup=cpu.invalid:444 threads=2"
        source hive/h-config.sh
        jq -e --arg b "$backup" '.watchdog==45 and .gpu.backup_pool==$b and .cpu.backup_pool=="cpu.invalid:444" and .gpu.temp_stop==81 and .gpu.temp_resume==72 and .cpu.retries==2 and .gpu.retry_pause==3 and .cpu.failback==30 and .gpu.failback==30' "$CUSTOM_CONFIG_FILENAME" >/dev/null
        if [[ -n ${NFM_MATRIX_DIR:-} ]];then cp "$CUSTOM_CONFIG_FILENAME" "$NFM_MATRIX_DIR/$gpu-$cpu.json";fi
        echo "{\"kind\":\"GPU\",\"algo\":\"$gpu\",\"idx\":0,\"bus\":3,\"mhs\":123,\"good\":9,\"bad\":3,\"stale\":2,\"latency_ms\":17,\"up\":110}" > "$d/gpu-0.json"
        echo "{\"kind\":\"CPU\",\"algo\":\"$cpu\",\"hps\":2400,\"good\":12,\"bad\":4,\"stale\":1,\"latency_ms\":31,\"up\":115}" > "$d/cpu-0.json"
        source "$d/stats.sh"
        jq -e --arg v "$version" --arg g "$gpu" --arg c "$cpu" '.algo==$g and .algo2==$c and .ver==$v and .ar==[9,3] and .ar2==[12,4] and .stale==2 and .rejected==1 and .stale2==1 and .rejected2==3 and .latency_ms==[17] and .latency_ms2==[31] and .temp==[61]' <<< "$stats" >/dev/null
        [[ $khs == 123000 && $khs2 == 2.4 ]]
        echo "PASS $gpu + $cpu"
    done
done
for bad in watchdog=5 failback=4 temp-stop=86 temp-resume=85 backup=plain.invalid:44 cpu-backup=off;do
    CUSTOM_USER_CONFIG="coin=atho $bad"
    if source hive/h-config.sh;then echo "unexpected success $bad";exit 1;fi
done
