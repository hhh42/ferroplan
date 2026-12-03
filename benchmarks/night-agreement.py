#!/usr/bin/env python3
"""The night sample's own receipt (0.32 Phase 0.5): how often its sign
matched the full sweep's on cuts it did not see.

For each transition A -> B between two engines swept in full, the sample
is built the way it would have been built the night B was read -- the
frontier band from the (up to four) engines up to and including A, never
B -- and its solved-count delta is set beside the full 8,444's, on both
estimators the cut reads (banked: any attempt solved; first: the first
attempt). `P` is the share of random in-band resamples of the same size
whose sign matched the full delta's: the deterministic sample is one
draw, the resamples say how much of its agreement is the design.

    python3 benchmarks/night-agreement.py --per-variant 3 \\
        > benchmarks/probes-0.32/night32/agreement.txt

The database is opened immutably; nothing here writes to it.
"""

import argparse
import importlib.util
import os
import random

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("matrix_sample", os.path.join(HERE, "matrix-sample.py"))
ms = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ms)

# The engines swept in full, in order. `p` marks a pre-fix sweep of the same
# version: 0.30p -> 0.30 and 0.31p -> 0.31 are a fix's price, the hardest
# signs on file (the full deltas are single digits to tens).
ENGINES = [
    ("0.26", "03a17198744b"),
    ("0.27", "86302e06d81b"),
    ("0.28", "89cfdc5f06ed"),
    ("0.29", "7fdf185b91e6"),
    ("0.30p", "16b920134c1a"),
    ("0.30", "b02061eded16"),
    ("0.31p", "9df84587d93c"),
    ("0.31", "41fdc5f16d38"),
]
# (A, B, the engines the band may see: everything swept before B).
TRANSITIONS = [
    ("0.28", "0.29", ["0.26", "0.27", "0.28"]),
    ("0.29", "0.30p", ["0.26", "0.27", "0.28", "0.29"]),
    ("0.29", "0.30", ["0.26", "0.27", "0.28", "0.29"]),
    ("0.30p", "0.30", ["0.27", "0.28", "0.29", "0.30p"]),
    ("0.30", "0.31p", ["0.27", "0.28", "0.29", "0.30"]),
    ("0.30", "0.31", ["0.27", "0.28", "0.29", "0.30"]),
    ("0.31p", "0.31", ["0.28", "0.29", "0.30", "0.31p"]),
    ("0.29", "0.31", ["0.26", "0.27", "0.28", "0.29"]),
]


def sgn(x):
    return (x > 0) - (x < 0)


def delta(a, b, cells, col):
    return sum(int(b[k][col]) - int(a[k][col]) for k in cells if k in a and k in b)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--db", default=os.path.expanduser("~/.crucible/db/crucible.db"))
    ap.add_argument("--per-variant", type=int, default=3)
    ap.add_argument("--draws", type=int, default=300)
    args = ap.parse_args()

    db = ms.open_db(args.db)
    data = {name: ms.outcomes(db, h) for name, h in ENGINES}
    print(f"night sample agreement: <= {args.per_variant} a variant, {args.draws} resamples a transition")
    print("engines: " + ", ".join(f"{n}={h}" for n, h in ENGINES))
    print()
    print(f"{'transition':<14} {'cells':>5}  {'full bank/first':>16}  {'band bank/first':>16} {'sign':>5} {'P bank/first':>13}   {'even bank/first':>16} {'sign':>5} {'P bank/first':>13}")
    tally = {"band": [0, 0], "even": [0, 0]}
    for a, b, band_names in TRANSITIONS:
        base, new = data[a], data[b]
        full = list(base)
        fb, ff = delta(base, new, full, 2), delta(base, new, full, 1)
        band_engines = [data[n] for n in band_names]
        line = f"{a + ' -> ' + b:<14}"
        for mode in ("band", "even"):
            even = mode == "even"
            cells = ms.night_cells(base, ms.night_sample(base, band_engines, args.per_variant, even=even))
            sb, sf = delta(base, new, cells, 2), delta(base, new, cells, 1)
            ok_b, ok_f = sgn(sb) == sgn(fb), sgn(sf) == sgn(ff)
            tally[mode][0] += ok_b + ok_f
            tally[mode][1] += 2
            rng = random.Random(32)
            hit_b = hit_f = 0
            for _ in range(args.draws):
                rs = ms.night_cells(base, ms.night_sample(base, band_engines, args.per_variant, rng=rng, even=even))
                hit_b += sgn(delta(base, new, rs, 2)) == sgn(fb)
                hit_f += sgn(delta(base, new, rs, 1)) == sgn(ff)
            if mode == "band":
                line += f" {len(cells):>5}  {f'{fb:+d}/{ff:+d}':>16} "
            line += f" {f'{sb:+d}/{sf:+d}':>16} {('y' if ok_b else 'N') + '/' + ('y' if ok_f else 'N'):>5} {f'{hit_b / args.draws:.2f}/{hit_f / args.draws:.2f}':>13}  "
        print(line, flush=True)
    print()
    for mode in ("band", "even"):
        print(f"{mode}: the sample's sign matched the full sweep's on {tally[mode][0]} of {tally[mode][1]} reads")


if __name__ == "__main__":
    main()
