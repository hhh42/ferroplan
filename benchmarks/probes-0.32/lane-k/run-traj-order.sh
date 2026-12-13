#!/usr/bin/env bash
# Lane K, the order under constraints: the ipc5-constraints board whole
# (120), twice on one frozen engine -- the default (ladder first on a
# constrained task, the rung on what it left; FF_K_AB=order is read by
# nothing) and FF_TCOMPRESS_TRAJ=0 (the rung declines, as in 0.31).
# Keep the order if it holds the +5 and gives back the storage wall.
# Stop with kill $(cat traj-order.pid), then pkill -f traj32-
C=/Volumes/Data/Projects/ferroplan-0.32/crucible/target/release/crucible
FF=${1:?frozen engine path}
for arm in "FF_K_AB=order traj32-order" "FF_TCOMPRESS_TRAJ=0 traj32-off"; do
  set -- $arm
  echo "=== $2 start $(date '+%F %T') ff=$FF"
  $C --repo /Volumes/Data/Projects/ferroplan sweep --set cut31 \
    --board ipc5-constraints --engine "$FF" --env "$1" --name "$2" --headless
  echo "=== $2 exit $? $(date '+%F %T')"
done
echo "=== TRAJ-ORDER COMPLETE $(date '+%F %T')"
