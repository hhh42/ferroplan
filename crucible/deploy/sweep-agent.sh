#!/bin/bash
# The LaunchAgent's program (0.32 Phase 0.2): start the cut sweep after a
# login, unless one is already running, and never crash-loop.
#
# WHY A WRAPPER. The 0.28 plist ran crucible directly. Three things that
# cannot be said in a plist broke it: the repo moved to a USB volume that is
# not mounted when launchd fires at login (spawn failed, EX_CONFIG, and the
# agent sat dead from 2026-10 on); a hand-typed `nohup` sweep may already be
# running, and two sweeps on one set is a race for the same rows; and a
# stale agent (wrong set, wrong version) fails forever under KeepAlive.
# cut31 was killed by a reboot three times and sat dead ~30 h and ~48 h.
#
# This file is INSTALLED to the internal disk (~/.crucible/bin/) because it
# has to run before the volume exists. What to sweep is ~/.crucible/agent.conf:
#     REPO=/Volumes/Data/Projects/ferroplan
#     CRUCIBLE=/Volumes/Data/Projects/ferroplan-0.31/crucible/target/release/crucible
#     SET=cut31
#     VERSION=0.31
# No agent.conf, or `touch ~/.crucible/agent.off`: the agent idles (exit 0).
#
# Exit codes are the protocol with launchd (KeepAlive SuccessfulExit=false):
# 0 = nothing for the agent to do, do not restart; non-zero = try again
# after ThrottleInterval.

set -u
STATE="$HOME/.crucible"
CONF="$STATE/agent.conf"
LOG="$STATE/agent.log"
FAILS="$STATE/agent.fails"
MOUNT_WAIT_SECS="${MOUNT_WAIT_SECS:-600}"
MAX_FAST_FAILS=5        # consecutive sweeps that died inside FAST_SECS
FAST_SECS=120

say() { echo "$(date '+%F %T') agent: $*" >> "$LOG"; }

[ -e "$STATE/agent.off" ] && { say "agent.off present -- idle"; exit 0; }
[ -r "$CONF" ] || { say "no agent.conf -- idle"; exit 0; }
# shellcheck disable=SC1090
. "$CONF"
: "${REPO:?agent.conf: REPO}" "${CRUCIBLE:?agent.conf: CRUCIBLE}" "${SET:?agent.conf: SET}"

# The volume. launchd runs this at login; a USB disk mounts when it mounts.
# macOS privacy (TCC). On 2026-11-17 the volume was there but every write
# to it was "Operation not permitted": the agent's executable had no grant,
# five sweeps died at once and the agent gave up. The first touch of the
# volume by a new executable blocks on a consent dialog ("would like to access
# files on a removable volume") until someone answers it; Allow is the whole
# fix. After a Deny the repo is not even visible, which looks exactly like an
# unmounted volume -- so ask ls, which says which it is. Retry each minute (exit 1) so the sweep starts
# by itself once the grant is made. Not a fast fail -- a grant fixes it, not a
# human re-arming the agent. Logged once, not once a minute.
refused() {
    local msg="cannot use $REPO (macOS privacy) -- add $STATE/bin/sweep-agent under System Settings > Privacy & Security > Full Disk Access; retrying each minute"
    tail -1 "$LOG" 2>/dev/null | grep -qF "$msg" || say "$msg"
    exit 1
}
waited=0
until [ -x "$CRUCIBLE" ] && [ -d "$REPO/benchmarks" ]; do
    ls "$REPO" 2>&1 | grep -q 'Operation not permitted' && refused
    if [ "$waited" -ge "$MOUNT_WAIT_SECS" ]; then
        say "$REPO / $CRUCIBLE not there after ${waited}s -- retry"
        exit 1
    fi
    sleep 5; waited=$((waited + 5))
done
[ "$waited" -gt 0 ] && say "volume up after ${waited}s"

# Visible is not writable: probe before starting.
probe="$REPO/benchmarks/.agent-probe"
{ : > "$probe"; } 2>/dev/null || refused
rm -f "$probe"

# One sweep per set. A sweep somebody typed by hand owns the set; stand
# down and let the next login decide again.
if other=$(pgrep -f "crucible .*sweep --set $SET( |\$)"); then
    say "sweep on $SET already running (pid $(echo $other | tr '\n' ' ')) -- standing down"
    exit 0
fi

# A sweep that keeps dying at once is a broken tree or a stale conf, not
# something a restart fixes. Give up loudly instead of once a minute forever.
#
# The lockout lasts until the next boot, not forever: the 11-17 lockout
# survived the fix it was waiting for. A reboot is a fresh chance.
boot=$(sysctl -n kern.boottime | sed -E 's/^\{ sec = ([0-9]+).*/\1/')
if [ -e "$FAILS" ] && [ "$(stat -f %m "$FAILS")" -lt "$boot" ]; then
    say "lockout from before this boot -- re-armed"
    rm -f "$FAILS"
fi
fails=$(cat "$FAILS" 2>/dev/null || echo 0)
if [ "$fails" -ge "$MAX_FAST_FAILS" ]; then
    say "$fails sweeps died inside ${FAST_SECS}s -- giving up; rm $FAILS to re-arm"
    exit 0
fi

# The log convention the hand-run sweeps kept: the live log is
# <set>-sweep.log, an ended run's is <set>-sweep.runN.log.
SWEEP_LOG="$REPO/benchmarks/$SET-sweep.log"
# A finished set stays finished: the agent outlives the cut it was armed for.
if tail -1 "$SWEEP_LOG" 2>/dev/null | grep -q '^SWEEP COMPLETE'; then
    say "$SET is complete -- idle"
    exit 0
fi
if [ -s "$SWEEP_LOG" ]; then
    n=1
    while [ -e "$REPO/benchmarks/$SET-sweep.run$n.log" ]; do n=$((n + 1)); done
    mv "$SWEEP_LOG" "$REPO/benchmarks/$SET-sweep.run$n.log"
fi

cd "$REPO" || exit 1
say "starting sweep on $SET${VERSION:+ (require $VERSION)}"
start=$(date +%s)
"$CRUCIBLE" --repo "$REPO" sweep --set "$SET" \
    ${VERSION:+--require-version "$VERSION"} --headless \
    > "$SWEEP_LOG" 2>&1 &
child=$!
echo "$child" > "$REPO/benchmarks/$SET-sweep.pid"
# launchd stops a job by SIGTERM to this shell; hand it to the sweep, which
# cancels its planner and keeps every banked row.
# The watchdog (0.32 Phase 0.7). The sweep beats every 30 s into
# $STATE/db/heartbeat and exits by itself when its log or its volume is
# gone; this is for the sweep that can do neither. cut31's pid 46667 was a
# live process banking nothing for 22 h after the volume dropped under it.
# A heartbeat this run has written and then let go stale is a hung sweep:
# kill it (and its planner) and let launchd start the next. A crucible too
# old to beat never writes one and is left alone; a sweep paused for the
# operator keeps beating.
HEARTBEAT="$STATE/db/heartbeat"
WATCHDOG_SECS="${WATCHDOG_SECS:-600}"
WATCHDOG_TICK="${WATCHDOG_TICK:-60}"
(
    while kill -0 "$child" 2>/dev/null; do
        sleep "$WATCHDOG_TICK"
        [ -e "$HEARTBEAT" ] || continue
        beat=$(stat -f %m "$HEARTBEAT")
        [ "$beat" -ge "$start" ] || continue
        age=$(( $(date +%s) - beat ))
        if [ "$age" -ge "$WATCHDOG_SECS" ]; then
            say "sweep pid $child: no heartbeat for ${age}s -- killing it"
            pkill -KILL -P "$child" 2>/dev/null
            kill -KILL "$child" 2>/dev/null
            break
        fi
    done
) &
watchdog=$!
stopping=0
trap 'stopping=1; kill -TERM "$child" 2>/dev/null' TERM INT
wait "$child"; rc=$?
# `wait` returns early when the trap fires; collect the real status.
while kill -0 "$child" 2>/dev/null; do wait "$child"; rc=$?; done
kill "$watchdog" 2>/dev/null
ran=$(( $(date +%s) - start ))

if [ "$rc" -ne 0 ] && [ "$ran" -lt "$FAST_SECS" ]; then
    echo $((fails + 1)) > "$FAILS"
else
    rm -f "$FAILS"
fi
say "sweep on $SET exited $rc after ${ran}s: $(tail -1 "$SWEEP_LOG" 2>/dev/null)"
# A sweep that was stopped keeps its rows and exits 0 -- which tells launchd
# "nothing to do". True when launchd asked (the trap above); not when the
# sweep alone was signalled and rows are still owed (three times on
# 2026-12-01, sender unknown: each restart then waited on something else).
# Owed rows and nobody asked: come back.
if [ "$rc" -eq 0 ] && [ "$stopping" -eq 0 ] && [ ! -e "$STATE/agent.off" ] \
    && ! tail -1 "$SWEEP_LOG" 2>/dev/null | grep -q '^SWEEP COMPLETE'; then
    say "$SET stopped with rows owed and nobody asked -- restarting"
    exit 75
fi
exit "$rc"
