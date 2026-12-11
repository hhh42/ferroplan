#!/usr/bin/env python3
"""A first look at the type-based queue (0.32 Lane S, `FF_LAMA_TYPE`): the
LAMA rung alone (`FF_RUNG_ONLY=lama`) with and without it, one cell at a
time, on a hand-picked spread of satisficing variants. NOT the matrix and
not a claim: it says whether a matrix night is worth asking for.

    python3 typeq.py --ff <bin> --corpus <ipc corpus> --out typeq.tsv [--wall 30]
"""
import argparse, json, os, subprocess, sys, time

VARIANTS = [
    ("ipc-2014", "barman-sequential-satisficing"), ("ipc-2014", "floor-tile-sequential-satisficing"),
    ("ipc-2014", "parking-sequential-satisficing"), ("ipc-2014", "tetris-sequential-satisficing"),
    ("ipc-2014", "thoughtful-sequential-satisficing"), ("ipc-2014", "hiking-sequential-satisficing"),
    ("ipc-2014", "city-car-sequential-satisficing"), ("ipc-2014", "cave-diving-sequential-satisficing"),
    ("ipc-2018", "nurikabe-sequential-satisficing"), ("ipc-2018", "spider-sequential-satisficing"),
    ("ipc-2018", "termes-sequential-satisficing"), ("ipc-2018", "snake-sequential-satisficing"),
    ("ipc-2018", "data-network-sequential-satisficing"), ("ipc-2018", "agricola-sequential-satisficing"),
]
LABELS = ["3", "8", "13", "18"]
ARMS = [("lama", {}), ("t16", {"FF_LAMA_TYPE": "16"}), ("t64", {"FF_LAMA_TYPE": "64"})]

def run(ff, dom, prb, env, wall, rung="lama"):
    e = dict(os.environ, FF_TIME_LIMIT=str(wall), FF_MEM_BUDGET_GB="6", **env)
    if rung:
        e["FF_RUNG_ONLY"] = rung
    t = time.time()
    try:
        out = subprocess.run([ff, "-o", dom, "-f", prb, "--threads", "1", "--json"], env=e,
                             capture_output=True, text=True, timeout=wall + 30).stdout
        d = json.loads(out)
    except Exception:
        return ["0", f"{time.time() - t:.1f}", "-", "-"]
    plan = d.get("plan") or {}
    return ["1" if d.get("solved") else "0", f"{time.time() - t:.1f}", str(plan.get("length", "-")),
            str(d.get("statistics", {}).get("evaluated_states", "-"))]

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ff", required=True); ap.add_argument("--corpus", required=True)
    ap.add_argument("--out", required=True); ap.add_argument("--wall", type=int, default=30)
    a = ap.parse_args()
    with open(a.out, "w") as f:
        f.write("board\tvariant\tlabel\t" + "\t".join(f"{n}.{c}" for n, _ in ARMS for c in ("solved", "secs", "length", "evaluated")) + "\n")
        for ipc, v in VARIANTS:
            d = os.path.join(a.corpus, ipc, "domains", v)
            for lab in LABELS:
                prb = os.path.join(d, "instances", f"instance-{lab}.pddl")
                dom = os.path.join(d, "domain.pddl")
                if not os.path.exists(dom):
                    dom = os.path.join(d, "domains", f"domain-{lab}.pddl")
                if not (os.path.exists(prb) and os.path.exists(dom)):
                    continue
                row = [ipc, v, lab]
                for _, env in ARMS:
                    row += run(a.ff, dom, prb, env, a.wall)
                f.write("\t".join(row) + "\n"); f.flush()

if __name__ == "__main__":
    main()
