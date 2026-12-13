#!/usr/bin/env bash
# Lane K, the compression rung under hard trajectory constraints: the
# ipc5-constraints board whole (120 instances: tpp, storage, pipesworld,
# trucks, trucks-TIL), twice on one frozen engine -- with
# FF_TCOMPRESS_TRAJ=1, then plain (FF_K_AB=plain is read by nothing; it keeps
# the arm on a board of its own). $1 = the frozen engine.
# Band +5..+15; kill under +3 or any cell the plain arm solves lost.
# Stop with kill $(cat traj-ab.pid), then pkill -f traj32-
C=/Volumes/Data/Projects/ferroplan-0.32/crucible/target/release/crucible
FF=${1:?frozen engine path}
for arm in "FF_TCOMPRESS_TRAJ=1 traj32-on" "FF_K_AB=plain traj32-plain"; do
  set -- $arm
  echo "=== $2 start $(date '+%F %T') ff=$FF"
  $C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 \
    --board ipc5-constraints --engine "$FF" --env "$1" --name "$2" --headless
  echo "=== $2 exit $? $(date '+%F %T')"
done
echo "=== TRAJ-AB COMPLETE $(date '+%F %T')"
