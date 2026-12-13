#!/usr/bin/env python3
"""Lane S, the type-based queue as a rung of its own (FF_LAMATYPE_RUNG=1,
after the LAMA slot): the whole ladder plain and with the rung on the 25
cells the slot A/B moved (ladder-ab-cells.txt), one thread, 60 s. The slot's
own arms on these cells are in batch-sweep.tsv (plain 9, 16 a round 17).
    python3 rung-check.py --ff <bin> --corpus <corpus> --out rung-check.tsv"""
import argparse, glob, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import typeq
ap = argparse.ArgumentParser()
ap.add_argument("--ff", required=True); ap.add_argument("--corpus", required=True); ap.add_argument("--out", required=True)
ap.add_argument("--cells", default="ladder-ab-cells.txt")
a = ap.parse_args(); here = os.path.dirname(os.path.abspath(__file__))
ARMS = [("plain", {}), ("rung", {"FF_LAMATYPE_RUNG": "1"})]
with open(a.out, "w") as f:
    f.write("night\tvariant\tlabel\t" + "\t".join(f"{n}.{c}" for n, _ in ARMS for c in ("solved","secs","length","evaluated")) + "\n")
    for line in open(os.path.join(here, a.cells)):
        kind, v, lab = line.rstrip("\n").split("\t")
        d = sorted(glob.glob(os.path.join(a.corpus, "*", "domains", v)))[0]
        prb = os.path.join(d, "instances", f"instance-{lab}.pddl"); dom = os.path.join(d, "domain.pddl")
        if not os.path.exists(dom): dom = os.path.join(d, "domains", f"domain-{lab}.pddl")
        row = [kind, v, lab]
        for _, env in ARMS: row += typeq.run(a.ff, dom, prb, env, 60, None)
        f.write("\t".join(row) + "\n"); f.flush()
