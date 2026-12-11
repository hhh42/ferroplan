#!/usr/bin/env bash
# Lane S, the queue's place: the WHOLE ladder on the matrix's 1,008 rows,
# twice on one frozen engine -- with FF_LAMA_TYPE=16 in its LAMA slot, then
# plain (FF_LADDER_AB=plain is read by nothing; it keeps the plain arm on a
# board of its own, off the banked ladder's). $1 = the frozen engine.
# Stop with kill $(cat ladder-typed.pid), then pkill -f ladder32-
C=/Volumes/Data/Projects/ferroplan-0.32/crucible/target/release/crucible
ROWS=/Volumes/Data/Projects/ferroplan-0.31/benchmarks/probes-0.31/matrix/rows.txt
FF=${1:?frozen engine path}
for arm in "FF_LAMA_TYPE=16 ladder32-typed" "FF_LADDER_AB=plain ladder32-plain"; do
  set -- $arm
  echo "=== $2 start $(date '+%F %T') ff=$FF"
  $C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 \
    --board ipc2014-agile --board ipc2014-sat --board ipc2018-sat \
    --board ipc2023-sat --board ipc5-prop --board ipc67-results \
    --rows "$ROWS" --engine "$FF" --env "$1" --name "$2" --headless
  echo "=== $2 exit $? $(date '+%F %T')"
done
echo "=== LADDER-TYPED COMPLETE $(date '+%F %T')"
