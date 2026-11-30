#!/usr/bin/env bash
# usage: backlog.sh <rundir> -- per-minute claim backlog: Sub proposals/tick, pending batches, gate fund gauges
D=$1; L=$D/run.clean.log; [ -f $L ] || sed 's/\x1b\[[0-9;]*m//g' $D/run.log > $L
grep -E 'submitting claims count=' $L | sed -E 's/^([0-9-]+T[0-9]+:[0-9]+).*count=([0-9]+) pending=([0-9]+).*/\1\t\2\t\3/' | awk -F'\t' '{n[$1]++; s[$1]+=$2; if($2>m[$1])m[$1]=$2; if($3>p[$1])p[$1]=$3} END{for(k in n) print k"\t"n[k]"\t"s[k]/n[k]"\t"m[k]"\t"p[k]}' | sort > $D/.claimticks
awk '/^===/{t=strftime("%Y-%m-%dT%H:%M",$2,1)} /subbit_claim_pending_batches/{pb[t]=$2} /batches_total\{event="submitted"\}/{sb[t]=$2} /event="landed"/{lb[t]=$2} /event="dead"/{db[t]=$2} /proposed_total\{kind="sub"\}/{ps[t]=$2} END{for(k in pb) print k"\t"pb[k]"\t"sb[k]"\t"lb[k]"\t"db[k]"\t"ps[k]}' $D/claim-metrics.txt | sort > $D/.claimm
jq -r '[(.ts|strftime("%Y-%m-%dT%H:%M")), .metrics["subbit_gate_channels_committed_funds"], .metrics["subbit_gate_channels_spent_funds"], .metrics["subbit_gate_channels_settleable"], .metrics["subbit_gate_exposure_at_risk"], .metrics["subbit_gate_spent_funds_total"]]|@tsv' $D/metrics.jsonl | awk -F'\t' '{a[$1]=$0} END{for(k in a)print a[k]}' | sort > $D/.gatef
echo -e "minute\tticks_proposing\tmean_subs_per_tick\tmax_subs\tmax_pending(log)\t| pending_batches\tsubmitted\tlanded\tdead\tproposed_sub\t| gate committed_ADA\tspent_ADA\tsettleable\texposure_ADA\tspent_total_ADA" > $D/backlog.tsv
join -t$'\t' -a2 -e- -o auto $D/.claimticks <(join -t$'\t' -a1 -e- -o auto $D/.claimm $D/.gatef) | awk -F'\t' -v OFS='\t' '{for(i=11;i<=15;i++) if($i!="-" && i!=13) $i=sprintf("%.1f",$i/1e6); print}' >> $D/backlog.tsv
column -t -s$'\t' $D/backlog.tsv | head -100
