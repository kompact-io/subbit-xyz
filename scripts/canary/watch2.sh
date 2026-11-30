#!/usr/bin/env bash
# usage: watch2.sh <rundir> <stall_secs> [max_watch_secs] -- like watch.sh but alerts only on NEW alert lines
D=$1; S=$2; M=${3:-999999}; L=$D/run.log; t0=$(date +%s)
P='panicked|gave up after|TooManyFailures|L2 FLAT|aborted|Error:'
base=$(grep -cE "$P" $L)
while :; do
  if ! pgrep -x canary >/dev/null; then echo "EXITED $(date -u +%FT%TZ)"; tail -3 $L; exit 0; fi
  age=$(( $(date +%s) - $(stat -c %Y $L) ))
  [ $age -gt $S ] && { echo "STALL log silent ${age}s $(date -u +%FT%TZ)"; tail -5 $L; exit 1; }
  n=$(grep -cE "$P" $L); [ $n -gt $base ] && { echo "ALERT $(date -u +%FT%TZ)"; grep -nE "$P" $L | tail -$((n-base)) | cut -c1-300; exit 2; }
  [ $(( $(date +%s) - t0 )) -gt $M ] && { echo "CHECKIN $(date -u +%FT%TZ)"; grep -E '^canary: round [0-9]+:' $L | tail -2; exit 3; }
  sleep 10
done
