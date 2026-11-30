#!/usr/bin/env bash
# usage: analyze.sh <rundir> [t1 t2]   (epoch secs; default = whole metrics range)
D=$1; T1=$2; T2=$3
L=$D/run.clean.log; sed 's/\x1b\[[0-9;]*m//g' $D/run.log > $L
M=$D/metrics.jsonl
OK='subbit_gate_requests_total{verb="spend",outcome="ok",reason="ok"}'
jq -r --arg k "$OK" '"\(.ts)\t\(.metrics[$k])\t\(.metrics["subbit_gate_index_age_seconds"])\t\(.metrics["subbit_gate_requests_total{verb=\"spend\",outcome=\"rejected\",reason=\"no_channel\"}"])"' $M > $D/ok.tsv
[ -z "$T1" ] && T1=$(head -1 $D/ok.tsv | cut -f1) && T2=$(tail -1 $D/ok.tsv | cut -f1)
echo "== window $T1..$T2 ($(date -u -d @$T1 +%T)..$(date -u -d @$T2 +%T) UTC, $((T2-T1)) s)"
awk -v a=$T1 -v b=$T2 -F'\t' '
 {t[NR]=$1; v[NR]=$2; if($1>=a && !s){s=NR} if($1<=b){e=NR} if($3>amax)amax=$3}
 END{ printf "spends: total(final)=%d  window: %d over %d s = %.1f/s (samples %d..%d)\n", v[NR], v[e]-v[s], t[e]-t[s], (v[e]-v[s])/(t[e]-t[s]), s, e
      pk=0; for(i=s;i<=e;i++){ for(j=i;j<=NR && t[j]-t[i]<60;j++); if(j<=NR && t[j]-t[i]<=75){r=(v[j]-v[i])/(t[j]-t[i]); if(r>pk){pk=r;pt=t[i]}}}
      for(i=1;i<=NR;i++){ for(j=i;j<=NR && t[j]-t[i]<60;j++); if(j<=NR && t[j]-t[i]<=75){r=(v[j]-v[i])/(t[j]-t[i]); if(r>pka){pka=r;pta=t[i]}}}
      printf "peak 1-min spends/s: window %.1f (at %d), whole run %.1f (at %d); index_age max %s\n", pk, pt, pka, pta, amax+0
      print v[e]-v[s] > "/dev/stderr" }' $D/ok.tsv 2> $D/.winspends
WS=$(cat $D/.winspends)
echo "== CPU over window (samples.tsv)"
awk -v a=$T1 -v b=$T2 -v ws=$WS -F'\t' 'NR==1{next}
 { cmd="date -u -d " $1 " +%s"; cmd | getline ep; close(cmd)
   if(ep>=a && !s){s=1; t0=ep; for(k=0;k<4;k++)c0[k]=$(2+4*k)}
   if(ep<=b && $2!="-"){t1=ep; for(k=0;k<4;k++)c1[k]=$(2+4*k)}
   if($18!=""){ for(m=18;m<=19;m++){ if(!mn||$m+0<mn)mn=$m+0; if($m+0>mx)mx=$m+0 } }
   if(s && ep<=b){ for(m=18;m<=19;m++){ if(!wmn||$m+0<wmn)wmn=$m+0; if($m+0>wmx)wmx=$m+0 } } }
 END{ split("gate index claim canary",n," "); dt=t1-t0; prov=0
   for(k=0;k<4;k++){ sec=(c1[k]-c0[k])/100; printf "%s: %.1f CPU-s, mean %.1f%%\n", n[k+1], sec, 100*sec/dt; if(k<3)prov+=sec; if(k==0)g=sec }
   printf "sampled span %d s; provider CPU-us/spend = %.1f (gate alone %.1f); spends in window %d\n", dt, prov*1e6/ws, g*1e6/ws, ws
   printf "P-core MHz (cpu0/1) whole run %s..%s; in window %s..%s\n", mn, mx, wmn, wmx }' $D/samples.tsv
echo "== resources start -> end (rss kB / threads / fds)"
awk -F'\t' 'NR>1 && !f && $2!="-" && $6!="-" && $10!="-"{f=$0} NR>1 && $2!="-"{l=$0} END{split(f,a,"\t"); split(l,b,"\t"); split("gate index claim canary",n," "); for(k=0;k<4;k++) printf "%s: %s/%s/%s -> %s/%s/%s\n", n[k+1], a[3+4*k],a[4+4*k],a[5+4*k], b[3+4*k],b[4+4*k],b[5+4*k]; print "first " a[1] " last " b[1]}' $D/samples.tsv
echo "== flushes"
grep -oE 'flush done in [0-9.]+(s|ms|µs)' $L | awk '{x=$4; if(x~/ms$/){sub(/ms/,"",x);x/=1000}else if(x~/µs$/){sub(/µs/,"",x);x/=1e6}else sub(/s/,"",x); print x}' | sort -n | awk '{a[NR]=$1; s+=$1} END{printf "count %d p50 %.1f p95 %.1f max %.1f mean %.1f s\n", NR, a[int(NR*0.5+0.5)], a[int(NR*0.95+0.5)], a[NR], s/NR}'
echo "failed: $(grep -cE 'batched lifecycle step failed|flush timed out' $L)"; grep -E 'batched lifecycle step failed|flush timed out' $L | cut -c1-400
echo "== warnings by kind"
grep -E ' (WARN|ERROR) ' $L | sed -E 's/^[0-9T:.Z-]+ +//; s/ [A-Za-z_]+=.*$//' | cut -c1-140 | sort | uniq -c | sort -rn
grep -E '^canary: .*(fail|refund|reclaim|backing off|NothingStaged)' $L | sed -E 's/[0-9a-f]{64}/<h>/g' | cut -c1-120 | sort | uniq -c | sort -rn | head -15
echo "== info kinds of interest"; grep -cE 'no free collateral' $L | sed 's/^/no free collateral: /'
echo "== stops"; grep -oE 'spend loop stopped \([A-Za-z]+\)|spend loop never ran|killed: [^,]*' $L | sort | uniq -c
grep -E '^canary: (summary|L1 steps|L2 vs gate|tidy|full|FAILED)' $L
