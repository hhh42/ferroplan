#!/usr/bin/env python3
"""Lane V.0: the cover receipt, before and after the four fixes.

For every cell of the optimal boards (as the crucible database lists them
for the baseline engine) ground once per arm and record the `vars:` line
(`FF_VARS_DEBUG=exit`) and the soundness fixture's (`FF_INV_CHECK=1`: every
group at-most-one on 20 random walks of 200 steps):

    none   today's synthesis and selection
    all    FF_INV=all (zero-counted seed, per-instance drop, the negation
           twin, trim-not-skip)
    plus any single-fix arm named with --arm NAME=ENV (e.g. zero=FF_INV_ZERO_SEED)

One row per cell: board, variant, label, whether the baseline solved it,
then per arm groups / multi-valued variables / facts covered / facts /
largest / variables / violations.

    python3 benchmarks/probes-0.32/vars/cover.py --engine 41fdc5f16d38 \\
        --ff target/release/ff --out benchmarks/probes-0.32/vars/cover.tsv [-j 4]

Grounding only; no timing is read off it. Still not beside a sweep.
"""
import argparse
import os
import re
import sqlite3
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

OPT_BOARDS = ["ipc-opt-2008-11", "ipc2014-opt", "ipc2018-opt", "ipc2023-opt", "ipc2026-opt", "ipc2026-opt-full", "ipc2023-numeric-opt"]
VARS_RE = re.compile(r"vars: (\d+) groups, (\d+) disjoint \((\d+) facts of (\d+) covered, largest (\d+)\), (\d+) singletons, (\d+) variables")
CHECK_RE = re.compile(r"inv check: \d+ groups, (\d+) states, (\d+) violations")


def cells(db, engine, boards):
    q = """
    SELECT b.name, v.ipc, v.name, i.label, MAX(r.solved)
      FROM run r JOIN board b ON b.id = r.board_id
      JOIN instance i ON i.id = r.instance_id JOIN variant v ON v.id = i.variant_id
      JOIN engine e ON e.id = r.engine_id
     WHERE e.blake3 LIKE ? AND b.env = '{}'
     GROUP BY 1, 2, 3, 4
    """
    return [row for row in db.execute(q, (engine + "%",)) if row[0] in boards]


def paths(corpus, ipc, variant, label):
    vdir = os.path.join(corpus, ipc, "domains", variant)
    prb = os.path.join(vdir, "instances", f"instance-{label}.pddl")
    dom = os.path.join(vdir, "domain.pddl")
    if not os.path.exists(dom):
        first = re.match(r"\d*", label).group(0)
        dom = os.path.join(vdir, "domains", f"domain-{first}.pddl")
    return dom, prb


def run(ff, dom, prb, wall, extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith("FF_")}
    env.update({"FF_VARS_DEBUG": "exit", "FF_INV_CHECK": "1", "FF_TIME_LIMIT": str(wall), "FF_MEM_BUDGET_GB": "6"})
    env.update(extra)
    try:
        p = subprocess.run([ff, "-o", dom, "-f", prb, "--json", "--max-evaluated", "1", "--threads", "1"],
                           env=env, capture_output=True, text=True, timeout=wall + 30)
        err = p.stderr
    except subprocess.TimeoutExpired as e:
        err = (e.stderr or b"").decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
    m, c = VARS_RE.search(err), CHECK_RE.search(err)
    if not m:
        return None
    g = m.groups()
    # groups, multi-valued, covered, facts, largest, variables, violations
    return [g[0], g[1], g[2], g[3], g[4], g[6], c.group(2) if c else "?"]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--db", default=os.path.expanduser("~/.crucible/db/crucible.db"))
    ap.add_argument("--engine", required=True)
    ap.add_argument("--ff", required=True)
    ap.add_argument("--corpus", default=os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.expanduser("~/ferroplan/benchmarks/.ipc-corpus"))
    ap.add_argument("--board", action="append", default=[])
    ap.add_argument("--arm", action="append", default=[], help="NAME=ENVVAR, an extra arm with that one switch on")
    ap.add_argument("--wall", type=int, default=20)
    ap.add_argument("--out", required=True)
    ap.add_argument("-j", type=int, default=2)
    args = ap.parse_args()
    arms = [("none", {}), ("all", {"FF_INV": "all"})] + [(a.split("=")[0], {a.split("=")[1]: "1"}) for a in args.arm]
    db = sqlite3.connect(f"file:{args.db}?immutable=1", uri=True)
    rows = cells(db, args.engine, args.board or OPT_BOARDS)
    if not rows:
        sys.exit("no opt cells for that engine")
    print(f"{len(rows)} cells, arms {[a for a, _ in arms]}", file=sys.stderr)

    def one(row):
        board, ipc, variant, label, solved = row
        dom, prb = paths(args.corpus, ipc, variant, label)
        out = [board, variant, label, str(solved)]
        if not (os.path.exists(dom) and os.path.exists(prb)):
            return out + ["missing"]
        for _, extra in arms:
            g = run(args.ff, dom, prb, args.wall, extra)
            out += g if g else ["-"] * 7
        return out

    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    cols = ["groups", "multi", "covered", "facts", "largest", "variables", "violations"]
    with open(args.out, "w") as f, ThreadPoolExecutor(max_workers=args.j) as ex:
        f.write("\t".join(["board", "variant", "label", "solved"] + [f"{a}.{c}" for a, _ in arms for c in cols]) + "\n")
        for n, res in enumerate(ex.map(one, rows), 1):
            f.write("\t".join(res) + "\n")
            f.flush()
            if n % 100 == 0:
                print(f"  {n}/{len(rows)}", file=sys.stderr)
    print(f"wrote {args.out}", file=sys.stderr)


if __name__ == "__main__":
    main()
