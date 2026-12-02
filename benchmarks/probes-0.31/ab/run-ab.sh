#!/usr/bin/env bash
# 0.31 fix A/B (2026-11-29): did 4d09ee4's fixes cost the engine speed? The
# cut31 compare put the fixed engine (41fd) -179 first-attempt / -38 banked
# against the pre-fix one (9df8), and banked solve times a median 1.15x
# slower on 272 clean pairs. Here both engines run the same rows back to
# back on one box: the 59 cells 9df8 solved and 41fd lost, plus 60 controls
# both solved in 3-120 s. A = 793c2cf rebuilt (8183a22652d7; 9df8's source,
# built from another path), B = 41fd frozen. AB31=1 only gives the rows
# their own board identity (the planner ignores it). Serial; nothing beside it.
# Usage: run-ab.sh A B   (arm order). Stop: kill $(cat ab.pid); pkill -f 'name ab31'
C=/Volumes/Data/Projects/ferroplan-0.31/crucible/target/release/crucible
E=/Volumes/Data/Projects/ferroplan-0.31/target/engines
D=/Volumes/Data/Projects/ferroplan-0.31/benchmarks/probes-0.31/ab
ff() { case $1 in A) echo $E/ff-8183a22652d7 ;; B) echo $E/ff-41fdc5f16d38 ;; esac; }
MAIN="ipc-opt-2008-11 ipc2014-agile ipc2014-opt ipc2014-sat ipc2014-tempo ipc2018-opt ipc2018-sat ipc2023-agile ipc2023-agile-300s ipc2023-numeric ipc2023-numeric-opt ipc2023-opt ipc2026-numeric ipc2026-opt-full ipc5-complex-pref ipc5-metric-time ipc5-prop ipc5-qual-pref ipc5-simple-pref ipc67-netben ipc67-results ipc67-temporal"
MCO="ipc2014-mco-t2 ipc2014-mco-t4 ipc2014-mco-t8 ipc7-mco-t2 ipc7-mco-t4 ipc7-mco-t8"
sweep() { # arm, rows file, boards...
    local arm=$1 rows=$2; shift 2
    local bargs=(); for b in "$@"; do bargs+=(--board "$b"); done
    $C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 "${bargs[@]}" \
      --rows "$rows" --engine "$(ff "$arm")" --env AB31=1 --name ab31 \
      --max-passes 8 --headless
    echo "=== ab31 arm $arm $(basename "$rows") exit $? $(date '+%F %T')"
}
for arm in "$@"; do
    echo "=== ab31 arm $arm start $(date '+%F %T') ff=$(ff "$arm")"
    sweep "$arm" "$D/rows-main.txt" $MAIN
    for b in $MCO; do sweep "$arm" "$D/rows-$b.txt" "$b"; done
done
echo "=== AB31 COMPLETE $(date '+%F %T')"
