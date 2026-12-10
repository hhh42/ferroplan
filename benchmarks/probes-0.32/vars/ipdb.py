#!/usr/bin/env python3
"""Lane V.1: iPDB under SCP, on the cover V.0 leaves against the old one.

The cells are cover.tsv's (the optimal boards, as the crucible database
lists them for the baseline engine), kept where the variant's mean covered
share rises ten points or more under `FF_INV=all` -- the 23 variants
cover-read.txt names. Each is solved in optimal mode on three arms:

    base   no pattern database (LM-cut as shipped)
    ipdb   FF_OPT_PDB=ipdb on today's cover
    inv    FF_OPT_PDB=ipdb FF_INV=all
    exact  inv, and FF_PDB_EXACT=1 (no `none` value on an exactly-one
           variable); not in the default set -- `--arms inv,exact`

One row a cell: board, variant, label, whether the baseline solved it at the
board wall, then per arm proven (1/0), seconds, cost, evaluated states, and
the iPDB receipt (patterns, their sizes' sum, h(init), build seconds, or the
refusal). A cost two arms disagree on is a soundness failure and is printed
as such at the end.

    python3 benchmarks/probes-0.32/vars/ipdb.py --ff target/release/ff \\
        --cover benchmarks/probes-0.32/vars/cover.tsv \\
        --out benchmarks/probes-0.32/vars/ipdb.tsv [--wall 60] [-j 2]

Timing is read off it: a quiet box, never beside a sweep.
"""
import argparse
import collections
import csv
import json
import os
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

# From 2026-12-10 the optimal route's default IS `b10` (FF_OPT_LANE_V=0 is the 0.31
# route): on a binary from then on `base` reads the default, `v031` the route as it
# shipped, and an older arm means what it meant only with its missing switches named
# (FF_OPT_SYM=0, FF_OPT_PDB=0, FF_OPT_SYM_SHARE=1, FF_INV=0, FF_PDB_EXACT=0).
ALL_ARMS = [
    ("base", {}),
    ("v031", {"FF_OPT_LANE_V": "0"}),
    ("ipdb", {"FF_OPT_PDB": "ipdb"}),
    ("inv", {"FF_OPT_PDB": "ipdb", "FF_INV": "all"}),
    ("exact", {"FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    # the climb's score and sampler (read 2026-12-07 in ipdb-climb.tsv, when the new
    # behaviour was the default and `old` switched it off; both lost and are now opt-in)
    ("sum", {"FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1", "FF_PDB_SUM_SCORE": "1"}),
    ("walk", {"FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1", "FF_PDB_SUM_SCORE": "1", "FF_PDB_LONG_WALKS": "1"}),
    # V.2, the symbolic search ahead of the A* (both ends, forward, backward)
    ("sym", {"FF_OPT_SYM": "1", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    ("symfw", {"FF_OPT_SYM": "fw", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    # the wall shared: a slice for the symbolic search, the rest for the A* with iPDB
    ("fw10", {"FF_OPT_SYM": "fw", "FF_OPT_SYM_SHARE": "0.1", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    ("fw25", {"FF_OPT_SYM": "fw", "FF_OPT_SYM_SHARE": "0.25", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    # the ordering pass (the arms above were read before it existed: FF_OPT_SYM_ORDER=0 is their order)
    ("ofw", {"FF_OPT_SYM": "fw", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    ("o10", {"FF_OPT_SYM": "fw", "FF_OPT_SYM_SHARE": "0.1", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    # both ends in the slice, with the backward side's mutex groups (2026-12-08)
    ("b10", {"FF_OPT_SYM": "1", "FF_OPT_SYM_SHARE": "0.1", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    ("b25", {"FF_OPT_SYM": "1", "FF_OPT_SYM_SHARE": "0.25", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    # the lane's standing configuration (sym-giveup.tsv, 2026-12-08)
    ("lane", {"FF_OPT_SYM": "1", "FF_OPT_SYM_SHARE": "0.25", "FF_OPT_PDB": "ipdb", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
    ("symbw", {"FF_OPT_SYM": "bw", "FF_INV": "all", "FF_PDB_EXACT": "1"}),
]
ARMS = ALL_ARMS[:3]
PDB_RE = re.compile(r"pdb: iPDB (\d+) pattern\(s\).*?sizes \[([\d,]*)\].*?h\(init\) (\d+), built in ([\d.]+)s")
COST_RE = re.compile(r"PROVEN OPTIMAL: cost ([\d.]+)")


def paths(corpus, variant, label):
    for ipc in sorted(os.listdir(corpus)):
        vdir = os.path.join(corpus, ipc, "domains", variant)
        prb = os.path.join(vdir, "instances", f"instance-{label}.pddl")
        if os.path.exists(prb):
            dom = os.path.join(vdir, "domain.pddl")
            if not os.path.exists(dom):
                dom = os.path.join(vdir, "domains", f"domain-{re.match(r'[0-9]*', label).group(0)}.pddl")
            return dom, prb
    return None, None


def run(ff, dom, prb, wall, extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith("FF_")}
    env.update({"FF_TIME_LIMIT": str(wall), "FF_MEM_BUDGET_GB": "6"})
    env.update(extra)
    t0 = time.time()
    try:
        p = subprocess.run([ff, "-o", dom, "-f", prb, "--mode", "optimal", "--threads", "1", "--json"],
                           env=env, capture_output=True, text=True, timeout=wall * 3 + 30)
        d = json.loads(p.stdout)
    except (subprocess.TimeoutExpired, ValueError):
        return ["0", f"{time.time() - t0:.1f}", "-", "-", "-", "-", "-", "killed"]
    secs = time.time() - t0
    notes = " | ".join(d.get("notes") or [])
    c = COST_RE.search(notes)
    m = PDB_RE.search(notes)
    if m:
        sizes = [int(x) for x in m.group(2).split(",") if x]
        pdb = [m.group(1), str(sum(sizes)), m.group(3), m.group(4)]
    else:
        r = re.search(r"pdb: ([^|]*)", notes)
        pdb = ["-", "-", "-", (r.group(1).strip()[:60] if r else "-")]
    # which engine proved it: the sym read of 2026-12-07 could not say
    if "certified by symbolic search" in notes or "symbolic search exhausted" in notes:
        pdb[3] = "symbolic"
    proven = "1" if d.get("solved") and c else "0"
    ev = str((d.get("statistics") or {}).get("evaluated_states", "-"))
    return [proven, f"{secs:.1f}", c.group(1) if c else "-", ev] + pdb


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ff", required=True)
    ap.add_argument("--cover", required=True)
    ap.add_argument("--corpus", default=os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.expanduser("~/ferroplan/benchmarks/.ipc-corpus"))
    ap.add_argument("--gain", type=float, default=0.10, help="keep variants whose mean covered share rises this much")
    ap.add_argument("--variant", action="append", default=[], help="only these variants (repeatable)")
    ap.add_argument("--rest", action="store_true", help="the variants --gain leaves out (the boards whole = the gain set's tables + this)")
    ap.add_argument("--arms", help="comma list of arm names (default base,ipdb,inv)")
    ap.add_argument("--wall", type=int, default=60)
    ap.add_argument("--out", required=True)
    ap.add_argument("-j", type=int, default=2)
    args = ap.parse_args()
    global ARMS
    if args.arms:
        ARMS = [a for a in ALL_ARMS if a[0] in args.arms.split(",")]

    rows = list(csv.DictReader(open(args.cover), delimiter="\t"))
    num = lambda r, k: int(r[k]) if r.get(k) not in (None, "-", "?", "missing") else None
    by = collections.defaultdict(list)
    for r in rows:
        if num(r, "none.facts") and num(r, "all.facts"):
            by[r["variant"]].append(num(r, "all.covered") / num(r, "all.facts") - num(r, "none.covered") / num(r, "none.facts"))
    keep = {v for v, g in by.items() if sum(g) / len(g) >= args.gain}
    if args.rest:
        keep = {r["variant"] for r in rows} - keep
    if args.variant:
        keep = set(args.variant)
    seen, cells = set(), []
    for r in rows:
        key = (r["variant"], r["label"])
        if r["variant"] in keep and key not in seen:
            seen.add(key)
            cells.append(r)
    print(f"{len(cells)} cells in {len(keep)} variants, wall {args.wall} s, arms {[a for a, _ in ARMS]}", file=sys.stderr)

    def one(r):
        dom, prb = paths(args.corpus, r["variant"], r["label"])
        out = [r["board"], r["variant"], r["label"], r["solved"]]
        if not dom:
            return out + ["missing"]
        for _, extra in ARMS:
            out += run(args.ff, dom, prb, args.wall, extra)
        return out

    cols = ["proven", "secs", "cost", "evaluated", "patterns", "pdb_states", "h_init", "build"]
    res = []
    with open(args.out, "w") as f, ThreadPoolExecutor(max_workers=args.j) as ex:
        f.write("\t".join(["board", "variant", "label", "solved"] + [f"{a}.{c}" for a, _ in ARMS for c in cols]) + "\n")
        for n, out in enumerate(ex.map(one, cells), 1):
            f.write("\t".join(out) + "\n")
            f.flush()
            res.append(out)
            if n % 50 == 0:
                print(f"  {n}/{len(cells)}", file=sys.stderr)

    # the read
    k = len(cols)
    full = [o for o in res if len(o) == 4 + k * len(ARMS)]
    arm = lambda o, i: dict(zip(cols, o[4 + i * k: 4 + (i + 1) * k]))
    print(f"\n{len(full)} cells read")
    for i, (a, _) in enumerate(ARMS):
        print(f"  {a:5} proven {sum(arm(o, i)['proven'] == '1' for o in full)}")
    for i, j in [(i, j) for i in range(len(ARMS)) for j in range(i + 1, len(ARMS))]:
        won = [o for o in full if arm(o, j)["proven"] == "1" and arm(o, i)["proven"] != "1"]
        lost = [o for o in full if arm(o, i)["proven"] == "1" and arm(o, j)["proven"] != "1"]
        print(f"  {ARMS[j][0]} against {ARMS[i][0]}: gained {len(won)}, lost {len(lost)}")
        dom = collections.Counter(o[1] for o in won)
        dom.subtract(collections.Counter(o[1] for o in lost))
        print("     " + ", ".join(f"{d} {n:+d}" for d, n in sorted(dom.items(), key=lambda kv: -kv[1]) if n))
    bad = [o for o in full if len({arm(o, i)["cost"] for i in range(len(ARMS)) if arm(o, i)["proven"] == "1"}) > 1]
    print(f"  cost disagreements between arms (a soundness failure): {len(bad)}" + "".join(f"\n     {o[1]}/{o[2]}" for o in bad[:20]))


if __name__ == "__main__":
    main()
