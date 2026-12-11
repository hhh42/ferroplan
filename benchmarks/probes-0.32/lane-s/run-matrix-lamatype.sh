#!/usr/bin/env bash
# Lane S's candidate through the matrix (0.32): LAMA with the type-based
# queue alone (FF_RUNG_ONLY=lamatype) on the same 1,008 rows as the rungs
# before it, judged on its UNIQUE solves against them. $1 = a frozen copy
# of the engine. Stop with kill $(cat matrix-lamatype.pid), then
# pkill -f matrix32-lamatype
C=/Volumes/Data/Projects/ferroplan-0.32/crucible/target/release/crucible
ROWS=/Volumes/Data/Projects/ferroplan-0.31/benchmarks/probes-0.31/matrix/rows.txt
FF=${1:?frozen engine path}
echo "=== matrix32-lamatype start $(date '+%F %T') ff=$FF"
$C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 \
  --board ipc2014-agile --board ipc2014-sat --board ipc2018-sat \
  --board ipc2023-sat --board ipc5-prop --board ipc67-results \
  --rows "$ROWS" --engine "$FF" --env FF_RUNG_ONLY=lamatype \
  --name matrix32-lamatype --headless
echo "=== matrix32-lamatype exit $? $(date '+%F %T')"
echo "=== MATRIX-LAMATYPE COMPLETE $(date '+%F %T')"
