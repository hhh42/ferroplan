#!/usr/bin/env python3
"""Lane G's route audit (0.32): every corpus instance grounded under BOTH
enumeration routes, ground-only (`FF_GROUND_DEBUG=exit`), one TSV line each:

    ipc  variant  label  plain_cands  plain_ops  plain_secs  plain_fp
                         fix_cands    fix_ops    fix_secs    fix_fp

`cands` is the candidate ops Phase B kept (`ground raw:`), `ops` the task's
(`ground task:`), `fp` its fingerprint; `-` where the route did not ground
inside the wall. What it is for: a route gate changes fact-id order on the
instances it re-routes, so before one is chosen the audit names (a) where
the fixpoint route grounds the SAME task as the plain one (fp equal: the
route is free there), (b) the candidate counts a gate would cut on, and (c)
the instances only one route grounds at all.

    FERROPLAN_IPC_CORPUS=... python3 benchmarks/probes-0.32/ground/route-audit.py \\
        --ff target/release/ff --wall 15 --jobs 4 > route-audit.tsv

BOX TIME: 6,584 instances x 2 routes; most are milliseconds, the grounding
class runs to the wall. Never beside a sweep.
"""
import argparse
import concurrent.futures
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
CORPUS = os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.join(ROOT, "benchmarks", ".ipc-corpus")


def natural(s):
    return [int(x) if x.isdigit() else x for x in re.split(r"(\d+)", s)]


def cells():
    for ipc in sorted(os.listdir(CORPUS)):
        ddir = os.path.join(CORPUS, ipc, "domains")
        if not os.path.isdir(ddir):
            continue
        for variant in sorted(os.listdir(ddir)):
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


def ground(ff, dom, prob, wall, threshold):
    env = dict(os.environ, FF_GROUND_DEBUG="exit", FF_TIME_LIMIT=str(wall), FF_FIXPOINT_THRESHOLD=threshold, FF_MEM_BUDGET_GB="6")
    t0 = time.time()
    try:
        p = subprocess.run([ff, "-o", dom, "-f", prob, "--threads", "1"], env=env, capture_output=True, text=True, timeout=wall * 4 + 10)
        err = p.stderr
    except subprocess.TimeoutExpired:
        err = ""
    el = time.time() - t0
    raw = re.search(r"ground raw: (\d+) candidate ops", err)
    task = re.search(r"ground task: (\d+) ops, .*fingerprint (\w+)", err)
    return (raw.group(1) if raw else "-", task.group(1) if task else "-", f"{el:.2f}", task.group(2) if task else "-")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ff", default=os.path.join(ROOT, "target", "release", "ff"))
    ap.add_argument("--wall", type=int, default=15)
    ap.add_argument("--jobs", type=int, default=4)
    args = ap.parse_args()
    print(f"# ff {args.ff} ({time.ctime(os.path.getmtime(args.ff))}), wall {args.wall} s, {args.jobs} jobs, one thread each")
    print("# ipc\tvariant\tlabel\tplain_cands\tplain_ops\tplain_secs\tplain_fp\tfix_cands\tfix_ops\tfix_secs\tfix_fp", flush=True)

    def one(c):
        ipc, variant, label, dom, prob = c
        # 1e300: never routed (the plain route); 1: always routed (0 is not a threshold).
        a = ground(args.ff, dom, prob, args.wall, "1e300")
        b = ground(args.ff, dom, prob, args.wall, "1")
        return "\t".join((ipc, variant, label) + a + b)

    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for line in pool.map(one, cells()):
            print(line, flush=True)


if __name__ == "__main__":
    main()
