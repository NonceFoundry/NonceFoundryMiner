#!/usr/bin/env bash
qtmc_stats() {
    local -a files
    local telemetry
    khs2=0
    khs=0
    stats=null
    mapfile -t files < <(find /run/noncefoundryminer-hive -maxdepth 1 \( -name 'gpu-*.json' -o -name 'cpu-0.json' \) -mmin -0.5 2>/dev/null)
    (( ${#files[@]} )) || return 0
    telemetry=$(jq -c 'objects' <<< "$gpu_stats" 2>/dev/null) || telemetry=''
    [[ -n $telemetry ]] || telemetry='{}'
    if [[ -n ${gpu_detect_json:-} ]]; then
        local buses=() bus
        while read -r bus; do
            if [[ $bus =~ ^([[:xdigit:]]{4}:)?([[:xdigit:]]{2}): ]]; then
                buses+=("$((16#${BASH_REMATCH[2]}))")
            else
                buses+=(null)
            fi
        done < <(jq -r 'to_entries[] | select(.value) | .value.busid' <<< "$gpu_detect_json" 2>/dev/null)
        if (( ${#buses[@]} )); then
            telemetry=$(jq -c --argjson ids "$(printf '%s\n' "${buses[@]}" | jq -sc .)" '.bus_numbers=$ids' <<< "$telemetry")
        fi
    fi
    stats=$(jq -cs --argjson sys "$telemetry" '
      sort_by(.idx) |
      def sensor($key): [.[] | .bus as $bus |
        (if $bus==null then null else (($sys.bus_numbers // []) | index($bus)) end) as $pos |
        if $pos==null then null else $sys[$key][$pos] end];
      (map(select(.kind=="CPU"))) as $cpus |
      (map(select(.kind!="CPU"))) as $gpus |
      (if ($gpus|length)>0 then $gpus else $cpus end) |
      (.[0].kind=="CPU") as $cpu |
      {hs:(if $cpu then map((.hps//0)/1000) else map(.mhs) end),hs_units:(if $cpu then "khs" else "mhs" end),
       temp:(if $cpu then [] else sensor("temp") end),fan:(if $cpu then [] else sensor("fan") end),
       uptime:(map(.up)|min),ver:"2.4.0",algo:(.[0].algo//"qtmc"),ar:[(map(.good)|add),(map(.bad)|add)]}
       + {stale:(map(.stale//0)|add),rejected:(map(.bad-(.stale//0))|add),latency_ms:map(.latency_ms//0)}
       + (if ($cpu|not) and all(.[]; .bus!=null) then {bus_numbers:map(.bus)} else {} end)
       + (if ($cpu|not) and ($cpus|length)>0 then
            {hs2:($cpus|map(.hps/1000)),hs_units2:"khs",algo2:$cpus[0].algo,
             stale2:($cpus|map(.stale//0)|add),rejected2:($cpus|map(.bad-(.stale//0))|add),latency_ms2:($cpus|map(.latency_ms//0)),ar2:[($cpus|map(.good)|add),($cpus|map(.bad)|add)]} else {} end)
    ' "${files[@]}") || { stats=null; return 0; }
    khs2=$(jq -r '(.hs2 // []) | add // 0' <<< "$stats")
    khs=$(jq -r 'if .hs_units=="khs" then .hs|add else .hs|add*1000 end' <<< "$stats")
}
qtmc_stats
