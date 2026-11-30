#!/usr/bin/env bash
# usage: sample.sh <rundir>
D=$1; O=$D/samples.tsv; TCK=$(getconf CLK_TCK)
h="ts"; for n in gate index claim canary; do h="$h\t${n}_ticks\t${n}_rss_kb\t${n}_thr\t${n}_fds"; done
echo -e "$h\tmhz0\tmhz1\tload1\tload5\tload15\tclk_tck=$TCK" > $O
seen=0
while :; do
  line=$(date -u +%FT%TZ); any=0
  for n in subbit-gate lineage-index subbit-claim canary; do
    p=$(pgrep -x $n | head -1)
    if [ -n "$p" ] && [ -r /proc/$p/stat ]; then
      any=1
      tk=$(awk '{sub(/^.*\) /,""); print $12+$13}' /proc/$p/stat)
      rss=$(awk '/VmRSS/{print $2}' /proc/$p/status); thr=$(awk '/Threads/{print $2}' /proc/$p/status)
      fds=$(ls /proc/$p/fd 2>/dev/null | wc -l)
      line="$line\t$tk\t$rss\t$thr\t$fds"
    else line="$line\t-\t-\t-\t-"; fi
  done
  mhz=$(awk -F': ' '/^processor/{c=$2} /cpu MHz/{if(c==0)a=$2; if(c==1)b=$2} END{printf "%s\t%s",a,b}' /proc/cpuinfo)
  read l1 l5 l15 _ < /proc/loadavg
  echo -e "$line\t$mhz\t$l1\t$l5\t$l15" >> $O
  [ $any = 1 ] && seen=1
  [ $any = 0 ] && [ $seen = 1 ] && exit 0
  sleep 60
done
