#!/usr/bin/env bash
# usage: pin.sh <rundir>
# Pins canary's gate, index and claim (all threads) to $PROVIDER_CPUS (default 0-1) as they
# appear, re-checks every 5 min (canary itself against $CANARY_CPUS, default 4-11), and exits
# once canary is gone. `cargo xtask run start` starts it. Logs to <rundir>/pin.log.
D=$1; LOG=$D/pin.log
PROVIDER_CPUS=${PROVIDER_CPUS:-0-1}; CANARY_CPUS=${CANARY_CPUS:-4-11}
log() { echo "$(date -u +%FT%TZ) $*" >> "$LOG"; }
# taskset's own spelling of a cpu list (it prints 0-1 as "0,1"), to compare against.
norm() { taskset -c "$1" sh -c 'taskset -cp $$' | awk -F': ' '{print $2}'; }
WANT_P=$(norm "$PROVIDER_CPUS"); WANT_C=$(norm "$CANARY_CPUS")
# canary's pid: the run dir's canary.pid when there is one (xtask), else pgrep.
canary_pid() {
  if [ -f "$D/canary.pid" ]; then
    local p; p=$(cat "$D/canary.pid")
    [ "$(cat /proc/$p/comm 2>/dev/null)" = canary ] && echo "$p"
  else
    pgrep -x canary | head -1
  fi
}
log "start providers=$PROVIDER_CPUS canary=$CANARY_CPUS"
declare -A done
seen=0
while :; do
  CP=$(canary_pid)
  if [ -z "$CP" ]; then
    # Started by hand before canary: give it a minute to appear.
    if [ $seen = 1 ] || [ $SECONDS -gt 60 ]; then log "canary gone, pinner exit"; exit 0; fi
    sleep 1; continue
  fi
  seen=1
  for n in subbit-gate lineage-index subbit-claim; do
    p=$(pgrep -x $n -P "$CP" | head -1)
    if [ -n "$p" ] && [ "${done[$n]}" != "$p" ]; then
      taskset -acp "$PROVIDER_CPUS" $p >/dev/null && log "pinned $n pid=$p threads=$(ls /proc/$p/task | wc -l)"
      done[$n]=$p
    fi
  done
  now=$(date +%s)
  if [ -z "$lastv" ] || [ $((now-lastv)) -ge 300 ]; then
    lastv=$now
    for n in subbit-gate lineage-index subbit-claim canary; do
      if [ $n = canary ]; then p=$CP; want=$WANT_C; set=$CANARY_CPUS
      else p=$(pgrep -x $n -P "$CP" | head -1); want=$WANT_P; set=$PROVIDER_CPUS; fi
      [ -z "$p" ] && continue
      bad=0
      for t in /proc/$p/task/*; do
        a=$(taskset -cp ${t##*/} 2>/dev/null | awk -F': ' '{print $2}')
        [ -n "$a" ] && [ "$a" != "$want" ] && { bad=$((bad+1)); taskset -cp "$set" ${t##*/} >/dev/null; }
      done
      log "verify $n pid=$p threads=$(ls /proc/$p/task | wc -l) drifted=$bad"
    done
  fi
  sleep 1
done
