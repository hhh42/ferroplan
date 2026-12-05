#!/usr/bin/env python3
"""The overflow route's A/B (0.32 Lane G): every instance the census says
the route touches, solved at the board wall with the route on (the default)
and off (`FF_NO_FIXPOINT_OVERFLOW=1`), one thread, two cells at a time.

These are the only cells the route can move -- everything else is grounded
byte for byte as before (`ground-diff.py`) -- so this is the whole of its
effect on a board, not a sample of it.

    FERROPLAN_IPC_CORPUS=... python3 benchmarks/probes-0.32/ground/route-ab.py \\
        benchmarks/probes-0.32/ground/route-census.txt > route-ab.txt

BOX TIME: 2 x (instances) x <= 60 s / 2. Never beside a sweep.
"""
import concurrent.futures
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
CORPUS = os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.join(ROOT, "benchmarks", ".ipc-corpus")
FF = os.environ.get("FF") or os.path.join(ROOT, "target", "release", "ff")
WALL = int(os.environ.get("WALL", "60"))
ARMS = [("on", {"FF_FIXPOINT_OVERFLOW": "1"}), ("off", {"FF_NO_FIXPOINT_OVERFLOW": "1"})]


def resolve(ipc, variant, label):
    vdir = os.path.join(CORPUS, ipc, "domains", variant)
    idir = os.path.join(vdir, "instances")
    for f in sorted(os.listdir(idir)):
        g = re.findall(r"\d+", f)
        if g and str(int(g[0])) == label:
            dom = os.path.join(vdir, "domain.pddl")
            if not os.path.exists(dom):
                dom = os.path.join(vdir, "domains", f"domain-{label}.pddl")
            return dom, os.path.join(idir, f)
    return None


def run(cell):
    ipc, variant, label = cell
    dom, prob = resolve(ipc, variant, label)
    mode = ["--mode", "optimal"] if "optimal" in variant else []
    res = []
    for name, extra in ARMS:
        env = dict(os.environ, FF_TIME_LIMIT=str(WALL), FF_MEM_BUDGET_GB="6", **extra)
        t0 = time.time()
        try:
            p = subprocess.run([FF, "-o", dom, "-f", prob, "--threads", "1"] + mode, env=env, capture_output=True, text=True, timeout=WALL * 5)
            solved = "found legal plan" in p.stdout
            steps = len(re.findall(r"^\s*(?:step\s+)?\d+: ", p.stdout, re.M))
        except subprocess.TimeoutExpired:
            solved, steps = False, 0
        res.append((solved, time.time() - t0, steps))
    return cell, res


def main():
    cells = []
    for line in open(sys.argv[1]):
        m = re.match(r"(fixpoint|plain)\s+(\S+)/(\S+)/(\S+)\s", line)
        if m:
            cells.append((m.group(2), m.group(3), m.group(4)))
    print(f"# ff {FF} ({time.ctime(os.path.getmtime(FF))}), wall {WALL} s, one thread, {len(cells)} instances; arms: on (default), off (FF_NO_FIXPOINT_OVERFLOW=1)", flush=True)
    won = lost = both = neither = 0
    t_on = t_off = 0.0
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        for (ipc, variant, label), res in pool.map(run, cells):
            (s1, e1, n1), (s0, e0, n0) = res
            verdict = "both" if s1 and s0 else "GAINED" if s1 else "LOST" if s0 else "neither"
            won += s1 and not s0
            lost += s0 and not s1
            both += s1 and s0
            neither += not s1 and not s0
            if s1 and s0:
                t_on += e1
                t_off += e0
            print(f"{verdict:<8} {ipc}/{variant}/{label:<4} on {'solved' if s1 else 'unsolved':<8} {e1:6.1f} s len {n1:<5} off {'solved' if s0 else 'unsolved':<8} {e0:6.1f} s len {n0}", flush=True)
    print(f"# gained {won}, lost {lost}, solved by both {both} (their wall: {t_on:.0f} s on, {t_off:.0f} s off), by neither {neither}")


if __name__ == "__main__":
    main()
