#!/usr/bin/env python3
"""Which instances the overflow route re-routes (0.32 Lane G).

Grounds every corpus instance once (`FF_GROUND_DEBUG=exit`) and prints the
ones that print a `ground route:` line -- `fixpoint` (re-routed: its fact
numbering changes) or `plain, after overflow` (dense: it paid for the
attempt and is grounded as before) -- with the seconds to the first task.
These are the only cells the route can move, so they are the A/B's cells.

    FERROPLAN_IPC_CORPUS=... python3 benchmarks/probes-0.32/ground/route-census.py \\
        --ff target/release/ff > route-census.txt
"""
import argparse
import concurrent.futures
import os
import re
import subprocess
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
CORPUS = os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.join(ROOT, "benchmarks", ".ipc-corpus")


def natural(s):
    return [int(x) if x.isdigit() else x for x in re.split(r"(\d+)", s)]


def cells(skip):
    for ipc in sorted(os.listdir(CORPUS)):
        ddir = os.path.join(CORPUS, ipc, "domains")
        if not os.path.isdir(ddir):
            continue
        for variant in sorted(os.listdir(ddir)):
            if skip and re.search(skip, variant):
                continue
            idir = os.path.join(ddir, variant, "instances")
            if not os.path.isdir(idir):
                continue
            for f in sorted((f for f in os.listdir(idir) if f.endswith(".pddl")), key=natural):
                g = re.findall(r"\d+", f)
                label = str(int(g[0])) if g else f
                dom = os.path.join(ddir, variant, "domain.pddl")
                if not os.path.exists(dom):
                    dom = os.path.join(ddir, variant, "domains", f"domain-{label}.pddl")
                    if not os.path.exists(dom):
                        continue
                yield ipc, variant, label, dom, os.path.join(idir, f)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ff", default=os.path.join(ROOT, "target", "release", "ff"))
    ap.add_argument("--wall", type=int, default=20)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--skip", default=r"temporal|-time|tempo", help="variant regex to skip (the temporal entries never take the route)")
    args = ap.parse_args()
    todo = list(cells(args.skip))
    print(f"# ff {args.ff} ({time.ctime(os.path.getmtime(args.ff))}), wall {args.wall} s, {len(todo)} instances (skipping /{args.skip}/)", flush=True)

    def one(c):
        ipc, variant, label, dom, prob = c
        env = dict(os.environ, FF_GROUND_DEBUG="exit", FF_TIME_LIMIT=str(args.wall), FF_MEM_BUDGET_GB="6")
        t0 = time.time()
        try:
            err = subprocess.run([args.ff, "-o", dom, "-f", prob, "--threads", "1"], env=env, capture_output=True, text=True, timeout=args.wall * 4 + 10).stderr
        except subprocess.TimeoutExpired:
            err = ""
        el = time.time() - t0
        route = re.search(r"ground route: (\w+)", err)
        task = re.search(r"ground task: (\d+) ops", err)
        return ipc, variant, label, route.group(1) if route else None, task.group(1) if task else "-", el

    n = {"fixpoint": 0, "plain": 0}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for ipc, variant, label, route, ops, el in pool.map(one, todo):
            if route:
                n[route] = n.get(route, 0) + 1
                print(f"{route:<9} {ipc}/{variant}/{label}  {ops} ops  {el:.1f} s", flush=True)
    print(f"# {n['fixpoint']} re-routed to the fixpoint enumeration, {n['plain']} dense (back to plain after the attempt), of {len(todo)}")


if __name__ == "__main__":
    main()
