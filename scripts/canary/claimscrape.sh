#!/usr/bin/env bash
# usage: claimscrape.sh <rundir> <port>  -- scrape subbit-claim /metrics every 30 s
D=$1; P=$2
while pgrep -x canary >/dev/null; do
  echo "=== $(date -u +%s)" >> $D/claim-metrics.txt
  curl -s -m 5 http://127.0.0.1:$P/metrics | grep -v '^#' >> $D/claim-metrics.txt
  sleep 30
done
