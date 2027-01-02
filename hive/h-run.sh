#!/usr/bin/env bash
set -eo pipefail
cd "$(dirname "$0")"
source ./h-manifest.conf
mapfile -t cfg < "$CUSTOM_CONFIG_FILENAME"
[[ ${#cfg[@]} -ge 4 || ${cfg[0]} == "{"* ]]
mkdir -p "$(dirname "$CUSTOM_LOG_BASENAME")"
export NO_COLOR=1 QTMC_STATS_DIR=/run/noncefoundryminer-hive
mkdir -p "$QTMC_STATS_DIR"
exec 9>"$QTMC_STATS_DIR/lock"
export NFM_LOCK_FD=9
flock -n 9 || { echo 'NonceFoundry Miner already running'; exit 1; }
rm -f "$QTMC_STATS_DIR"/gpu-*.json "$QTMC_STATS_DIR"/cpu-0.json
if [[ ${cfg[0]} == "{"* ]]; then
    exec ./noncefoundryminer --config "$CUSTOM_CONFIG_FILENAME" > >(exec 9>&-; exec tee -a "$CUSTOM_LOG_BASENAME.log") 2>&1
fi
args=(--address "${cfg[0]}" --worker "${cfg[1]}" --pool "${cfg[2]}" "${cfg[@]:4}")
if [[ ${cfg[3]} != cpu ]]; then
    args+=(--devices "${cfg[3]}")
fi
exec ./noncefoundryminer "${args[@]}" > >(exec 9>&-; exec tee -a "$CUSTOM_LOG_BASENAME.log") 2>&1
