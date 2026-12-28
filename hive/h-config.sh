#!/usr/bin/env bash
nfm_config() {
    local atho_mode=PPLNS
    local login="$CUSTOM_TEMPLATE" pool="${CUSTOM_URL:-}" algo="" threads="" selected
    local wallet="${login%%.*}" rig="${WORKER_NAME:-rig}" list=all opt tmp pattern value
    local batch="" backend="" gpu_explicit="" dual="" second="" secondary="" intensity=""
    local -a args=() opts=()
    [[ $login != *.* ]] || rig="${login#*.}"
    read -ra opts <<< "${CUSTOM_USER_CONFIG//$'\n'/ }"
    for opt in "${opts[@]}"; do
        case "$opt" in
            algo=*|coin=*)
                selected=${opt#*=}
                selected=${selected,,}
                [[ -n $selected && ( -z $algo || $algo == "$selected" ) ]] || { echo "Invalid or conflicting coin"; return 1; }
                algo=$selected ;;

            mode=PPLNS|mode=SOLO) atho_mode=${opt#*=} ;;
            backup=*)
                value=${opt#*=}
                [[ $value =~ ^(stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || { echo "Invalid backup pool" >&2; return 1; }
                args+=(--backup-pool "$value") ;;
            retries=*)
                value=${opt#*=}
                [[ $value =~ ^(0|[1-9][0-9]?|100)$ ]] || { echo "Expected retries=0..100" >&2; return 1; }
                args+=(--retries "$value") ;;
            retry-pause=*)
                value=${opt#*=}
                [[ $value =~ ^[1-9][0-9]{0,2}$ && $value -le 600 ]] || { echo "Expected retry-pause=1..600" >&2; return 1; }
                args+=(--retry-pause "$value") ;;
            dual=*) dual=${opt#*=} ;;
            cpu-wallet=*) second=${opt#*=} ;;
            cpu-pool=*) secondary=${opt#*=} ;;
            intensity=*) intensity=${opt#*=} ; [[ $intensity == auto || $intensity =~ ^([1-9][0-9]?|100)(,([1-9][0-9]?|100))*$ ]] || return 1 ;;
            batch=*) batch=${opt#*=} ; [[ $batch =~ ^(65536|131072|262144)$ ]] || return 1 ;;
            backend=*) backend=${opt#*=} ; [[ $backend == cuda || $backend == opencl ]] || return 1 ;;
            devices=*) gpu_explicit=1; list=${opt#devices=} ;;
            threads=*) threads=${opt#threads=} ;;
            --portable|--no-tune|--retune) args+=("$opt") ;;
            *) echo "Unsupported setting: $opt" >&2; return 1 ;;
        esac
    done
    algo=${algo:-qtmc}
    case "$algo" in
        atho) pattern='^A[a-zA-Z0-9]{52}$'; pool=${pool:-tls://noncefoundry.online:19511} ;;
        vnm) pattern='^[tV][1-9A-HJ-NP-Za-km-z]{32,34}$'; pool=${pool:-stratum+tcp://noncefoundry.online:19501} ;;
        qtmc) pattern='^qtmc1[0-9a-f]{40}$'; pool=${pool:-noncefoundry.online:3443} ;;
        eproof) pattern='^t?ep[0-9a-f]{72}$'; pool=${pool:-stratum+tcp://noncefoundry.online:19441} ;;
        varv) pattern='^big1q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$'; pool=${pool:-stratum+tcp://noncefoundry.online:19421} ;;
        bi3) pattern='^bi31q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$'; pool=${pool:-stratum+tcp://noncefoundry.online:19431} ;;
        *) echo "Unsupported algo=$algo. Use qtmc, eproof, vnm, varv or bi3." >&2; return 1 ;;
    esac
    [[ $wallet =~ $pattern ]] || { echo "Expected %WAL%.%WORKER_NAME% with a ${algo^^} address" >&2; return 1; }
    rig=${rig//[^a-zA-Z0-9_-]/_}
    if [[ $algo == atho ]]; then
        [[ $pool =~ ^tls://[a-zA-Z0-9.-]+:[0-9]{1,5}$ && -z $threads$dual$second$secondary$backend$batch$intensity && ${#args[@]} == 0 ]] || return 1
        [[ $list != all ]] || list=0
        [[ $list =~ ^[0-9]+$ ]] || return 1
        tmp=$(mktemp "$CUSTOM_CONFIG_FILENAME.XXXXXX") || return 1
        printf '%s\n' "$wallet" "${rig:0:24}" "$pool" "$list" --coin atho --mode "$atho_mode" >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
        return $?
    fi
    [[ $pool =~ ^(stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || { echo "Expected one pool host:port" >&2; return 1; }
    if [[ $algo == vnm ]]; then
        [[ -z $threads$dual$second$secondary ]] || return 1
        [[ $list == all || $list =~ ^(0|[1-9][0-9]?)(,(0|[1-9][0-9]?))*$ ]] || return 1
        [[ -z $intensity ]] || args+=(--intensity "$intensity")
        tmp=$(mktemp "$CUSTOM_CONFIG_FILENAME.XXXXXX") || return 1
        printf '%s\n' "$wallet" "${rig:0:24}" "$pool" "$list" --coin vnm --backend "${backend:-opencl}" --batch "${batch:-65536}" --watchdog 60 "${args[@]}" >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
        return $?
    fi
    [[ -z $backend$batch ]] || { echo "backend and batch apply to VNM only" >&2; return 1; }
    args=(-a "$algo" "${args[@]}")
    if [[ $algo == qtmc || $algo == eproof ]]; then
        [[ -z $threads || -n $dual ]] || { echo "threads= applies to varv and bi3" >&2; return 1; }
        [[ $list == all || $list =~ ^[0-9]+(,[0-9]+)*$ ]] || return 1
        if [[ $list != all ]]; then
            local -a ids
            local seen=, id
            IFS=, read -ra ids <<< "$list"
            for id in "${ids[@]}"; do
                [[ $id =~ ^(0|[1-9][0-9]*)$ && $seen != *",$id,"* ]] || {
                    echo "Invalid or duplicate GPU $id" >&2
                    return 1
                }
                seen+="$id,"
            done
        fi
    else
        [[ $list == all ]] || { echo "devices= applies to qtmc and eproof only" >&2; return 1; }
        list=cpu
        if [[ -n $threads ]]; then
            [[ $threads =~ ^[1-9][0-9]{0,2}$ && $threads -le 256 ]] || { echo "threads= must be 1 to 256" >&2; return 1; }
            args+=(--threads "$threads")
        fi
    fi
    if [[ -n $dual ]]; then
        [[ $list != cpu && ${#args[@]} == 2 ]] || { echo "Use a GPU primary and dual options only" >&2; return 1; }
        case "$dual" in
            varv) [[ $second =~ ^big1q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$ ]] || return 1 ;;
            bi3) [[ $second =~ ^bi31q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$ ]] || return 1 ;;
            *) return 1 ;;
        esac
        [[ -z $secondary || $secondary =~ ^(stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || return 1
        [[ -z $threads || ( $threads =~ ^[1-9][0-9]{0,2}$ && $threads -le 256 ) ]] || return 1
        tmp=$(mktemp "$CUSTOM_CONFIG_FILENAME.XXXXXX") || return 1
        jq -cn --arg gpu "$algo" --arg cpu "$dual" --arg worker "${rig:0:24}" --arg address "$wallet" --arg second "$second" --arg pool "$pool" --arg secondary "$secondary" --arg devices "$list" --arg intensity "${intensity:-100}" --arg threads "$threads" '
        {watchdog:90,gpu:{coin:$gpu,address:$address,worker:$worker,pool:$pool,devices:$devices,intensity:$intensity},
         cpu:({coin:$cpu,address:$second,worker:($worker+"_cpu")}
         + (if $secondary=="" then {} else {pool:$secondary} end)
         + (if $threads=="" then {} else {threads:($threads|tonumber)} end))}' >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
        return $?
    fi
    [[ -z $second && -z $secondary ]] || return 1
    if [[ -n $intensity ]]; then
        [[ $list != cpu ]] || return 1
        args+=(--intensity "$intensity")
    fi
    tmp=$(mktemp "$CUSTOM_CONFIG_FILENAME.XXXXXX") || return 1
    printf '%s\n' "$wallet" "${rig:0:24}" "$pool" "$list" "${args[@]}" >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
}
nfm_config || return 1
