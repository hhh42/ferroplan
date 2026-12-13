#!/usr/bin/env bash
# Lane S, the type-based queue as a RUNG OF ITS OWN after the LAMA slot
# (FF_LAMATYPE_RUNG=1): the whole ladder on the matrix's 1,008 rows, twice
# on one frozen engine -- with the rung, then plain (FF_LADDER_AB=plain2 is
# read by nothing; a board of its own, apart from the slot A/B's). $1 = the
# frozen engine. Each arm is run until nothing is owed (crucible exits 0
# when a pass stops with rows still owed; the loop re-runs it).
# Stop with kill $(cat ladder-rung.pid), then pkill -f ladder32-
C=/Volumes/Data/Projects/ferroplan-0.32/crucible/target/release/crucible
ROWS=/Volumes/Data/Projects/ferroplan-0.31/benchmarks/probes-0.31/matrix/rows.txt
FF=${1:?frozen engine path}
LOG=${2:?log path}
for arm in "FF_LAMATYPE_RUNG=1 ladder32-rung" "FF_LADDER_AB=plain2 ladder32-plain2"; do
  set -- $arm
  for try in 1 2 3 4 5 6; do
  echo "=== $2 start (try $try) $(date '+%F %T') ff=$FF"
  $C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 \
    --board ipc2014-agile --board ipc2014-sat --board ipc2018-sat \
    --board ipc2023-sat --board ipc5-prop --board ipc67-results \
    --rows "$ROWS" --engine "$FF" --env "$1" --name "$2" --headless
  rc=$?; echo "=== $2 exit $rc $(date '+%F %T')"
  tail -3 "$LOG" | grep -q 'still owed' || break
  done
done
echo "=== LADDER-RUNG COMPLETE $(date '+%F %T')"
