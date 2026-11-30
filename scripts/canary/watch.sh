#!/usr/bin/env bash
# usage: watch.sh <rundir> <stall_secs> [max_watch_secs]
D=$1; S=$2; M=${3:-999999}; L=$D/run.log; t0=$(date +%s)
while :; do
  if ! pgrep -x canary >/dev/null; then echo "EXITED $(date -u +%FT%TZ)"; tail -3 $L; exit 0; fi
  age=$(( $(date +%s) - $(stat -c %Y $L) ))
  [ $age -gt $S ] && { echo "STALL log silent ${age}s $(date -u +%FT%TZ)"; tail -5 $L; exit 1; }
  if grep -qE 'panicked|gave up after|TooManyFailures|L2 FLAT' $L; then echo "ALERT $(date -u +%FT%TZ)"; grep -nE 'panicked|gave up after|TooManyFailures|L2 FLAT' $L | head; exit 2; fi
  [ $(( $(date +%s) - t0 )) -gt $M ] && { echo "CHECKIN $(date -u +%FT%TZ)"; grep -E '^canary: round [0-9]+:' $L | tail -2; exit 3; }
  sleep 10
done
