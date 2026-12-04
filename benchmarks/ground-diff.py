#!/usr/bin/env python3
"""The grounder's differential (0.32 Lane G): two builds, one corpus, the
grounded task's fingerprint side by side.

A grounder change that claims "byte-identical" is held to this: for every
instance in the sample, both builds run with `FF_GROUND_DEBUG=exit` (ground
the first task, print its fingerprint, stop) and the `ground task:` lines
must be the same. `--twice` also runs the first build a second time, which
is the determinism check -- a build that disagrees with itself cannot be
anyone's oracle (until 0.32 none could be: the complementary facts were
numbered by a random-order walk).

    python3 benchmarks/ground-diff.py --a target/oracle/release/ff \\
        --b target/release/ff --per-variant 3 --twice

The sample is the first N instances of every variant directory in the
corpus (small ones: grounding only, a few seconds a cell at most), plus
any `--rows` file's `variant/label` lines. A cell where either build does
not ground inside `--wall` seconds is reported as `no task` and compared
on that.
"""
import argparse
import concurrent.futures
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CORPUS = os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.join(HERE, ".ipc-corpus")


def natural(s):
    return [int(x) if x.isdigit() else x for x in re.split(r"(\d+)", s)]


def cells(per_variant, rows):
    want = {}
    if rows:
        for line in open(rows):
            line = line.split("#")[0].strip()
            if "/" in line:
                v, l = line.rsplit("/", 1)
                want.setdefault(v, set()).add(l)
    out = []
    for ipc in sorted(os.listdir(CORPUS)):
        ddir = os.path.join(CORPUS, ipc, "domains")
        if not os.path.isdir(ddir):
            continue
        for variant in sorted(os.listdir(ddir)):
            idir = os.path.join(ddir, variant, "instances")
            if not os.path.isdir(idir):
                continue
            files = sorted((f for f in os.listdir(idir) if f.endswith(".pddl")), key=natural)
            for k, f in enumerate(files):
                g = re.findall(r"\d+", f)
                label = str(int(g[0])) if g else f
                if k >= per_variant and label not in want.get(variant, ()):
                    continue
                dom = os.path.join(ddir, variant, "domain.pddl")
                if not os.path.exists(dom):
                    cand = os.path.join(ddir, variant, "domains", f"domain-{label}.pddl")
                    if not os.path.exists(cand):
                        continue
                    dom = cand
                out.append((f"{ipc}/{variant}/{label}", dom, os.path.join(idir, f)))
    return out


def fingerprint(ff, dom, prob, wall, env_extra):
    env = dict(os.environ, FF_GROUND_DEBUG="exit", FF_TIME_LIMIT=str(wall), **env_extra)
    try:
        p = subprocess.run([ff, "-o", dom, "-f", prob, "--threads", "1"], env=env, capture_output=True, text=True, timeout=wall * 4 + 10)
    except subprocess.TimeoutExpired:
        return "no task (hung)"
    m = re.search(r"ground task: (.*)", p.stderr)
    return m.group(1) if m else "no task"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--a", required=True, help="the oracle build's ff")
    ap.add_argument("--b", required=True, help="the candidate build's ff")
    ap.add_argument("--per-variant", type=int, default=3)
    ap.add_argument("--rows", help="also every variant/label in this rows file")
    ap.add_argument("--wall", type=int, default=10)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--twice", action="store_true", help="run --a twice: the determinism check")
    ap.add_argument("--env", action="append", default=[], help="K=V for both builds (repeatable)")
    ap.add_argument("--env-b", action="append", default=[], help="K=V for --b only: one build, two settings")
    args = ap.parse_args()
    env_extra = dict(e.split("=", 1) for e in args.env)
    env_b = dict(env_extra, **dict(e.split("=", 1) for e in args.env_b))
    todo = cells(args.per_variant, args.rows)
    print(f"a {args.a}  env {env_extra or '{}'}\nb {args.b}  env {env_b or '{}'}\n{len(todo)} cells, wall {args.wall} s", flush=True)

    def one(cell):
        name, dom, prob = cell
        fa = fingerprint(args.a, dom, prob, args.wall, env_extra)
        fb = fingerprint(args.b, dom, prob, args.wall, env_b)
        fa2 = fingerprint(args.a, dom, prob, args.wall, env_extra) if args.twice else fa
        return name, fa, fb, fa2

    same = differ = unstable = notask = 0
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for name, fa, fb, fa2 in pool.map(one, todo):
            if fa != fa2:
                unstable += 1
                print(f"UNSTABLE  {name}\n   a  {fa}\n   a' {fa2}", flush=True)
            elif fa != fb:
                differ += 1
                print(f"DIFFER    {name}\n   a {fa}\n   b {fb}", flush=True)
            elif fa.startswith("no task"):
                notask += 1
            else:
                same += 1
    print(f"\n{same} identical, {differ} differ, {unstable} unstable (a against itself), {notask} with no task from either build inside the wall")
    sys.exit(1 if differ or unstable else 0)


if __name__ == "__main__":
    main()
