#!/usr/bin/env bash
nfm_config() {
    local port="" explicit_mode="" atho_mode=PPLNS backup="" cpu_backup="" retries="" pause="" failback="" watchdog="" high="" low=""
    local login="$CUSTOM_TEMPLATE" pool="${CUSTOM_URL:-}" algo="" threads="" selected
    local wallet="${login%%.*}" rig="${WORKER_NAME:-rig}" list=all opt tmp pattern value
    local batch="" backend="" gpu_explicit="" dual="" split="" clocks="{}" second="" secondary="" intensity=""
    local -a args=() opts=()
    [[ $login != *.* ]] || rig="${login#*.}"
    read -ra opts <<< "${CUSTOM_USER_CONFIG//$'\n'/ }"
    # Accept command line spelling too, such as --coin IMN or --mode=SOLO.
    local -a raw=("${opts[@]}")
    local i key
    opts=()
    for ((i=0; i<${#raw[@]}; i++)); do
        opt=${raw[i]}
        key=${opt%%=*}
        case "$key" in
            --coin|--algo|-a) key=coin ;;
            --mode|--devices|--intensity|--threads|--watchdog|--backend|--batch) key=${key#--} ;;
            --device) key=devices ;;
            *) opts+=("$opt"); continue ;;
        esac
        if [[ $opt == *=* ]]; then
            value=${opt#*=}
        else
            i=$((i+1))
            value=${raw[i]:-}
        fi
        [[ -n $value && $value != -* ]] || { echo "Missing value for $opt" >&2; return 1; }
        [[ $key != mode ]] || value=${value^^}
        opts+=("$key=$value")
    done
    for opt in "${opts[@]}"; do
        case "$opt" in
            algo=*|coin=*)
                selected=${opt#*=}
                selected=${selected,,}
                [[ -n $selected && ( -z $algo || $algo == "$selected" ) ]] || { echo "Invalid or conflicting coin"; return 1; }
                algo=$selected ;;

            mode=PPLNS|mode=SOLO) atho_mode=${opt#*=}; explicit_mode=1 ;;
            backup=*)
                value=${opt#*=}
                [[ -z $backup ]] || return 1
                backup=$value
                [[ $value =~ ^(tls://|stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || { echo "Invalid backup pool" >&2; return 1; }
                ;;
            retries=*)
                value=${opt#*=}
                [[ $value =~ ^(0|[1-9][0-9]?|100)$ ]] || { echo "Expected retries=0..100" >&2; return 1; }
                retries=$value ;;
            retry-pause=*)
                value=${opt#*=}
                [[ $value =~ ^[1-9][0-9]{0,2}$ && $value -le 600 ]] || { echo "Expected retry-pause=1..600" >&2; return 1; }
                pause=$value ;;
            nvidia-default=*|nvidia-core=*|nvidia-mem=*|nvidia-core-offset=*|nvidia-mem-offset=*|nvidia-power=*|amd-default=*|amd-core=*|amd-mem=*|amd-voltage-offset=*|amd-power=*|cclk=*|mclk=*|coff=*|moff=*|pl=*)
                [[ ${opt#*=} =~ ^(\*|-?[0-9]{1,5})(,(\*|-?[0-9]{1,5}))*$ ]] || { echo "Expected whole numbers, with * to skip a GPU: $opt" >&2; return 1; }
                clocks=$(jq -c --arg k "${opt%%=*}" --arg v "${opt#*=}" '.[$k]=$v' <<< "$clocks") || return 1 ;;
            worker-per-gpu|--worker-per-gpu|worker-per-gpu=1) split=1 ;;
            watchdog=*) watchdog=${opt#*=}; [[ $watchdog =~ ^(0|[1-9][0-9]{0,5})$ && ( $watchdog == 0 || $watchdog -ge 30 ) ]] || return 1 ;;
            failback=*) failback=${opt#*=}; [[ $failback =~ ^(0|[1-9][0-9]{0,5})$ && ( $failback == 0 || $failback -ge 5 ) ]] || return 1 ;;
            cpu-backup=*) cpu_backup=${opt#*=}; [[ $cpu_backup =~ ^(stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || return 1 ;;
            temp-stop=*) high=${opt#*=} ;;
            temp-resume=*) low=${opt#*=} ;;
            dual=*) dual=${opt#*=} ;;
            cpu-wallet=*) second=${opt#*=} ;;
            cpu-pool=*) secondary=${opt#*=} ;;
            intensity=*) intensity=${opt#*=} ; [[ $intensity == auto || $intensity =~ ^([1-9][0-9]?|100)(,([1-9][0-9]?|100))*$ ]] || return 1 ;;
            batch=*) batch=${opt#*=} ; [[ $batch =~ ^(65536|131072|262144|524288|1048576|2097152|4194304)$ ]] || return 1 ;;
            backend=*) backend=${opt#*=} ; [[ $backend == cuda || $backend == opencl ]] || return 1 ;;
            devices=*) gpu_explicit=1; list=${opt#devices=} ;;
            threads=*) threads=${opt#threads=} ;;
            --portable|--no-tune|--retune) args+=("$opt") ;;
            *) echo "Unsupported setting: $opt" >&2; return 1 ;;
        esac
    done
    if [[ -z $algo ]]; then
        case "$wallet" in
            imn:q*) algo=imn ;;
            big1q*) algo=varv ;;
            bi31q*) algo=bi3 ;;
            ep*|tep*) algo=eproof ;;
            *) algo=qtmc ;;
        esac
    fi
    case "$algo" in
        imn) pattern='^imn:q[a-z0-9]{58}$'
            [[ $atho_mode == SOLO ]] && pool=${pool:-noncefoundry.online:19462}
            pool=${pool:-noncefoundry.online:19461} ;;
        atho) pattern='^A[a-zA-Z0-9]{52}$'; pool=${pool:-tls://noncefoundry.online:19511} ;;
        vnm) pattern='^[tV][1-9A-HJ-NP-Za-km-z]{32,34}$'; pool=${pool:-stratum+tcp://noncefoundry.online:19501} ;;
        qtmc) pattern='^qtmc1[0-9a-f]{40}$'; pool=${pool:-noncefoundry.online:3443} ;;
        eproof) pattern='^t?ep[0-9a-f]{72}$'; pool=${pool:-stratum+tcp://noncefoundry.online:19441} ;;
        varv) pattern='^big1q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$'; pool=${pool:-stratum+tcp://noncefoundry.online:19421} ;;
        bi3) pattern='^bi31q[02-9ac-hj-np-z]{38}([02-9ac-hj-np-z]{20})?$'; pool=${pool:-stratum+tcp://noncefoundry.online:19431} ;;
        *) echo "Unsupported algo=$algo. Use imn, atho, qtmc, eproof, vnm, varv or bi3." >&2; return 1 ;;
    esac
    [[ $wallet =~ $pattern ]] || { echo "Expected %WAL%.%WORKER_NAME% with a ${algo^^} address" >&2; return 1; }
    rig=${rig//[^a-zA-Z0-9_-]/_}
    if [[ -n $explicit_mode && $algo != atho ]]; then
        case "$algo" in
            qtmc) port=3443 ;; varv) port=19421 ;; bi3) port=19431 ;;
            imn) port=19461 ;; vnm) port=19501 ;; eproof) port=19441 ;;
        esac
        [[ $atho_mode != SOLO ]] || port=$((port+1))
        if [[ -z ${CUSTOM_URL:-} ]]; then
            pool="${pool%:*}:$port"
        else
            [[ ${pool#*://} == "noncefoundry.online:$port" ]] || { echo "Pool and mode conflict" >&2; return 1; }
        fi
    fi
    if [[ $algo == imn ]]; then
        [[ $pool =~ ^(stratum\+tcp://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ ]] || return 1
        [[ -n $gpu_explicit ]] || list=0
        [[ -n $intensity ]] || intensity=18
        [[ $intensity =~ ^(1[0-9]|2[0-4])$ ]] || return 1
    fi
    if [[ $algo == atho ]]; then
        [[ $pool =~ ^tls://[a-zA-Z0-9.-]+:[0-9]{1,5}$ && -z $batch ]] || return 1
        [[ -z $backup || $backup == tls://* ]] || return 1
    else
        [[ $pool =~ ^(stratum\+(ssl|tls|tcp)://)?[a-zA-Z0-9.-]+:[0-9]{1,5}$ && $backup != tls://* ]] || return 1
        [[ $algo == vnm || -z $backend$batch ]] || return 1
    fi
    if [[ $algo == imn || $algo == atho || $algo == vnm ]]; then
        for opt in "${args[@]}"; do
            case "$opt" in --portable|--no-tune|--retune) return 1 ;; esac
        done
        args=(--coin "$algo" "${args[@]}")
    else
        args=(-a "$algo" "${args[@]}")
    fi
    if [[ $algo == imn || $algo == qtmc || $algo == eproof || $algo == atho || $algo == vnm ]]; then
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
        [[ $list == all ]] || { echo "devices= requires a GPU coin" >&2; return 1; }
        list=cpu
        if [[ -n $threads ]]; then
            [[ $threads =~ ^[1-9][0-9]{0,2}$ && $threads -le 256 ]] || { echo "threads= must be 1 to 256" >&2; return 1; }
            args+=(--threads "$threads")
        fi
    fi
    if [[ -n $high$low ]]; then
        [[ $list != cpu && ${high:-85} =~ ^[1-9][0-9]?$ && ${low:-75} =~ ^[1-9][0-9]?$ && ${high:-85} -le 85 && ${low:-75} -lt ${high:-85} ]] || return 1
    fi
    [[ -z $backup || ${backup,,} != ${pool,,} ]] || return 1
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
        jq -cn --arg gpu "$algo" --arg cpu "$dual" --arg worker "${rig:0:24}" --arg address "$wallet" --arg second "$second" --arg pool "$pool" --arg secondary "$secondary" --arg devices "$list" --arg intensity "${intensity:-100}" --arg threads "$threads" --arg mode "$atho_mode" --arg backend "$backend" --arg batch "$batch" \
          --arg backup "$backup" --arg cpu_backup "$cpu_backup" --arg retries "$retries" --arg pause "$pause" --arg failback "$failback" \
          --arg high "$high" --arg low "$low" --argjson watch "${watchdog:-90}" --argjson split "${split:-0}" --argjson clocks "$clocks" '
        def recovery($b):
            (if $b=="" then {} else {backup_pool:$b} end)
            + (if $retries=="" then {} else {retries:($retries|tonumber)} end)
            + (if $pause=="" then {} else {retry_pause:($pause|tonumber)} end)
            + (if $failback=="" then {} else {failback:($failback|tonumber)} end);
        $clocks + (if $split==1 then {worker_per_gpu:true} else {} end) + {watchdog:$watch,gpu:(recovery($backup)
         + (if $high=="" then {} else {temp_stop:($high|tonumber)} end)
         + (if $low=="" then {} else {temp_resume:($low|tonumber)} end)
         + {coin:$gpu,address:$address,worker:$worker,pool:$pool,devices:$devices,intensity:$intensity}
         + (if $gpu=="atho" then {mode:$mode,backend:(if $backend=="" then "auto" else $backend end)}
            elif $gpu=="vnm" then {backend:(if $backend=="" then "opencl" else $backend end)} + (if $batch=="" then {} else {batch:($batch|tonumber)} end)
            else {} end)),
         cpu:(recovery($cpu_backup) + {coin:$cpu,address:$second,worker:($worker+"_cpu")}
         + (if $secondary=="" then {} else {pool:$secondary} end)
         + (if $threads=="" then {} else {threads:($threads|tonumber)} end))}' >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
        return $?
    fi
    [[ -z $second && -z $secondary && -z $cpu_backup ]] || return 1
    case "$algo" in
        atho) args+=(--mode "$atho_mode" --backend "${backend:-auto}") ;;
        vnm) args+=(--backend "${backend:-opencl}")
            [[ -z $batch ]] || args+=(--batch "$batch") ;;
    esac
    args+=(--watchdog "${watchdog:-60}")
    while read -r key value; do
        [[ -z $key ]] || args+=("--$key" "$value")
    done < <(jq -r 'to_entries[] | "\(.key) \(.value)"' <<< "$clocks")
    [[ -z $split ]] || args+=(--worker-per-gpu)
    [[ -z $backup ]] || args+=(--backup-pool "$backup")
    [[ -z $retries ]] || args+=(--retries "$retries")
    [[ -z $pause ]] || args+=(--retry-pause "$pause")
    [[ -z $failback ]] || args+=(--failback "$failback")
    [[ -z $high ]] || args+=(--temp-stop "$high")
    [[ -z $low ]] || args+=(--temp-resume "$low")
    if [[ -n $intensity ]]; then
        [[ $list != cpu ]] || return 1
        args+=(--intensity "$intensity")
    fi
    tmp=$(mktemp "$CUSTOM_CONFIG_FILENAME.XXXXXX") || return 1
    printf '%s\n' "$wallet" "${rig:0:24}" "$pool" "$list" "${args[@]}" >"$tmp" && mv -f "$tmp" "$CUSTOM_CONFIG_FILENAME"
}
nfm_config || return 1
