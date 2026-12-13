#!/usr/bin/env python3
"""Lane S: the queue's pops a round in the ladder's LAMA slot, on the cells
the ladder A/B moved (ladder-ab-cells.txt): whole ladder, one thread, 60 s,
FF_LAMA_TYPE=4 and 8 (16 and plain are in ladder-ab-recheck.tsv).
    python3 batch-sweep.py --ff <bin> --corpus <corpus> --out batch-sweep.tsv"""
import argparse, glob, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import typeq
ap = argparse.ArgumentParser()
ap.add_argument("--ff", required=True); ap.add_argument("--corpus", required=True); ap.add_argument("--out", required=True)
ap.add_argument("--arms", default="4,8")
a = ap.parse_args(); here = os.path.dirname(os.path.abspath(__file__))
arms = a.arms.split(",")
with open(a.out, "w") as f:
    f.write("night\tvariant\tlabel\t" + "\t".join(f"t{n}.{c}" for n in arms for c in ("solved","secs","length","evaluated")) + "\n")
    for line in open(os.path.join(here, "ladder-ab-cells.txt")):
        kind, v, lab = line.rstrip("\n").split("\t")
        d = sorted(glob.glob(os.path.join(a.corpus, "*", "domains", v)))[0]
        prb = os.path.join(d, "instances", f"instance-{lab}.pddl"); dom = os.path.join(d, "domain.pddl")
        if not os.path.exists(dom): dom = os.path.join(d, "domains", f"domain-{lab}.pddl")
        row = [kind, v, lab]
        for n in arms: row += typeq.run(a.ff, dom, prb, {"FF_LAMA_TYPE": n}, 60, None)
        f.write("\t".join(row) + "\n"); f.flush()
