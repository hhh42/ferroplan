#!/usr/bin/env python3
"""Whose cells are they? The night's `lamatype` rows are a 0.32 engine's
and the `lama` rows beside them a 0.31 engine's, so a cell gained may be
the grounder's or the cover's and not the queue's. This runs the cells the
read names (lamatype-cells.txt: gained and lost against plain lama) on ONE
engine, `FF_RUNG_ONLY=lama` plain and with `FF_LAMA_TYPE=16`, 60 s each.

    python3 attrib.py --ff <bin> --corpus <ipc corpus> --out attrib.tsv
"""
import argparse, glob, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import typeq
ap = argparse.ArgumentParser()
ap.add_argument("--ff", required=True); ap.add_argument("--corpus", required=True)
ap.add_argument("--out", required=True); ap.add_argument("--wall", type=int, default=60)
a = ap.parse_args()
here = os.path.dirname(os.path.abspath(__file__))
with open(a.out, "w") as f:
    f.write("night\tvariant\tlabel\t" + "\t".join(f"{n}.{c}" for n in ("lama", "t16") for c in ("solved", "secs", "length", "evaluated")) + "\n")
    for line in open(os.path.join(here, "lamatype-cells.txt")):
        kind, v, lab = line.rstrip("\n").split("\t")
        ds = sorted(glob.glob(os.path.join(a.corpus, "*", "domains", v)))
        if not ds:
            f.write(f"{kind}\t{v}\t{lab}\tno such variant\n"); continue
        d = ds[0]
        prb = os.path.join(d, "instances", f"instance-{lab}.pddl")
        dom = os.path.join(d, "domain.pddl")
        if not os.path.exists(dom):
            dom = os.path.join(d, "domains", f"domain-{lab}.pddl")
        row = [kind, v, lab]
        for env in ({}, {"FF_LAMA_TYPE": "16"}):
            row += typeq.run(a.ff, dom, prb, env, a.wall)
        f.write("\t".join(row) + "\n"); f.flush()
