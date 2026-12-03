#!/usr/bin/env python3
"""Lane G's first receipt (0.32): the grounding class under BOTH enumeration
routes -- the plain typed enumeration every classical solve uses today, and
the reached-restricted fixpoint enumeration the engine already has (0.12
Phase 3; routed in 0.22 only above a 1e13 typed product). One run a cell a
route at the board wall, one thread, `FF_GROUND_DEBUG=1`: the string-form
candidate ops Phase B kept, the bytes they own, peak RSS, wall, solved.

    FERROPLAN_IPC_CORPUS=/Volumes/Data/Projects/ferroplan/benchmarks/.ipc-corpus \\
    python3 benchmarks/probes-0.32/ground/route-probe.py > route-probe.log

BOX TIME: 15 cells x 2 routes x <= ~80 s, serial. Never beside a sweep.
"""
import os
import re
import resource
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
CORPUS = os.environ.get("FERROPLAN_IPC_CORPUS") or os.path.join(ROOT, "benchmarks", ".ipc-corpus")
FF = os.environ.get("FF") or os.path.join(ROOT, "target", "release", "ff")

CELLS = (
    [("ipc-2023", "folding-satisficing", str(i)) for i in range(1, 6)]
    + [("ipc-2018", "caldera-sequential-satisficing", str(i)) for i in range(3, 7)]
    + [("ipc-2018", "organic-synthesis-sequential-satisficing", str(i)) for i in range(5, 9)]
    + [("ipc-2006", "storage-preferences-complex", str(i)) for i in (19, 20)]
)
ROUTES = [("plain", "1e300"), ("fixpoint", "1")]  # 0 is not a threshold: env_f64 ignores it


def resolve(ipc, variant, label):
    vdir = os.path.join(CORPUS, ipc, "domains", variant)
    idir = os.path.join(vdir, "instances")
    for f in sorted(os.listdir(idir)):
        g = re.findall(r"\d+", f)
        if g and str(int(g[0])) == label and len(g) == 1:
            prob = os.path.join(idir, f)
            break
    else:
        return None
    dom = os.path.join(vdir, "domain.pddl")
    if not os.path.exists(dom):
        cand = os.path.join(vdir, "domains", f"domain-{label}.pddl")
        dom = cand if os.path.exists(cand) else dom
    return dom, prob


def main():
    wall = float(os.environ.get("WALL", "60"))
    print(f"ff {FF} ({time.ctime(os.path.getmtime(FF))}), wall {wall:.0f} s, one thread, FF_MEM_BUDGET_GB=6")
    for ipc, variant, label in CELLS:
        r = resolve(ipc, variant, label)
        if r is None:
            print(f"{variant}/{label}: not in the corpus")
            continue
        dom, prob = r
        for route, thr in ROUTES:
            env = dict(os.environ, FF_GROUND_DEBUG="1", FF_TIME_LIMIT=str(int(wall)), FF_FIXPOINT_THRESHOLD=thr, FF_MEM_BUDGET_GB="6")
            t0 = time.time()
            before = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
            try:
                p = subprocess.run([FF, "-o", dom, "-f", prob, "--threads", "1"], env=env, capture_output=True, text=True, timeout=wall * 8)
                out, err, code = p.stdout, p.stderr, p.returncode
            except subprocess.TimeoutExpired:
                out, err, code = "", "", "hung"
            el = time.time() - t0
            # ru_maxrss of children is a running max: only a new high names this child.
            after = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
            peak = f"{after / 2**30:5.2f} GiB" if after > before else f"<= {before / 2**30:.2f} GiB"
            raw = re.search(r"ground raw: (\d+) string-form ops, (\d+) conditional-effect rows .*?(\d+) bytes owned in (\d+) allocations", err)
            fin = re.search(r"ground: (\d+) ops, (\d+) facts", err)
            solved = "found legal plan" in out
            print(
                f"{variant + '/' + label:<44} {route:<8} {el:6.1f} s  peak {peak:>12}  "
                + (f"raw {int(raw.group(1)):>9} ops {int(raw.group(3)) / 2**20:8.0f} MiB in {int(raw.group(4)):>10} allocs" if raw else "raw: enumeration did not finish".ljust(52))
                + (f"  -> {fin.group(1)} ops" if fin else "")
                + f"  {'SOLVED' if solved else 'unsolved'} (exit {code})",
                flush=True,
            )


if __name__ == "__main__":
    main()
