#!/usr/bin/env bash
# Check that HiveOS finds the unpacked folder and accepts both option styles.
set -eu
archive=$1
base=$(basename -s .tar.gz "$archive")
name=${base%-*}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
tar -xzf "$archive" -C "$d"
[[ -f $d/$name/h-manifest.conf ]] || { echo "HiveOS expects folder $name"; exit 1; }
source "$d/$name/h-manifest.conf"
[[ $CUSTOM_NAME == "$name" && $CUSTOM_VERSION == "${base##*-}" ]]
[[ $CUSTOM_CONFIG_FILENAME == "/hive/miners/custom/$name/"* ]]
CUSTOM_CONFIG_FILENAME="$d/rig.conf"
CUSTOM_TEMPLATE="imn:q$(printf 'a%.0s' {1..58}).rig"
CUSTOM_URL=noncefoundry.online:19461
config() { CUSTOM_USER_CONFIG="$1"; source "$d/$name/h-config.sh"; }
config "coin=imn devices=all"
cp "$CUSTOM_CONFIG_FILENAME" "$d/want"
for style in "--coin IMN --devices all" "--coin=IMN devices=all" "-a imn --device all" "--coin IMN --mode pplns --devices all"; do
    config "$style"
    cmp "$CUSTOM_CONFIG_FILENAME" "$d/want"
done
config "--coin IMN"
cp "$CUSTOM_CONFIG_FILENAME" "$d/want"
config ""
cmp "$CUSTOM_CONFIG_FILENAME" "$d/want"
config "--coin IMN --worker-per-gpu"
grep -qx -- --worker-per-gpu "$CUSTOM_CONFIG_FILENAME"
cp "$CUSTOM_CONFIG_FILENAME" "$d/want"
config "coin=imn worker-per-gpu=1"
cmp "$CUSTOM_CONFIG_FILENAME" "$d/want"
config "coin=imn nvidia-core=1750 nvidia-core-offset=255 nvidia-mem-offset=2000 amd-voltage-offset=-50"
[[ $(paste -sd" " "$CUSTOM_CONFIG_FILENAME") == *"--nvidia-core 1750 --nvidia-core-offset 255 --nvidia-mem-offset 2000 --amd-voltage-offset -50"* ]]
config "coin=imn nvidia-default=1 amd-default=1 cclk=1750,1650,* moff=2000,-500 pl=*,*,70"
[[ $(paste -sd" " "$CUSTOM_CONFIG_FILENAME") == *"--nvidia-default 1 --amd-default 1 --cclk 1750,1650,* --moff 2000,-500 --pl *,*,70"* ]]
for bad in "coin=imn nvidia-core=x" "coin=imn cclk=1750," "coin=imn pl=a,70" "coin=imn amd-fan=50"; do
    if config "$bad" 2>/dev/null; then echo "unexpected success $bad"; exit 1; fi
done
for bad in "--coin" "--coin --mode SOLO" "--coin IMN --mode SOLO" "--coin IMN --unknown 1"; do
    if config "$bad" 2>/dev/null; then echo "unexpected success $bad"; exit 1; fi
done
echo "PASS $name $CUSTOM_VERSION"
