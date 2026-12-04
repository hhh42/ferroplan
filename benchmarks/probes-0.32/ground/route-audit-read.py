#!/usr/bin/env python3
"""Read route-audit.tsv (0.32 Lane G) against what the boards solve.

    python3 benchmarks/probes-0.32/ground/route-audit-read.py \\
        benchmarks/probes-0.32/ground/route-audit.tsv --engine 41fdc5f16d38

Prints: where the two routes ground the same task; where only one grounds
inside the wall; and, for a gate "re-route when the plain enumeration keeps
more than N candidate ops", the instances each N re-routes -- split by
whether the baseline engine banked them on any board (those are the cells a
changed fact order can cost) -- with the candidates and seconds each route
spent.
"""
import argparse
import collections
import os
import sqlite3


def solved_cells(db_path, engine):
    db = sqlite3.connect(f"file:{db_path}?immutable=1", uri=True)
    q = """SELECT v.name, i.label, b.name, max(r.solved)
             FROM run r JOIN board b ON b.id=r.board_id JOIN instance i ON i.id=r.instance_id
             JOIN variant v ON v.id=i.variant_id JOIN engine e ON e.id=r.engine_id
            WHERE e.blake3 LIKE ? AND b.env='{}' AND r.state='done' GROUP BY 1,2,3"""
    out = collections.defaultdict(lambda: [0, 0])
    for variant, label, _board, s in db.execute(q, (engine + "%",)):
        out[(variant, label)][0] += 1
        out[(variant, label)][1] += int(s)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("tsv")
    ap.add_argument("--db", default=os.path.expanduser("~/.crucible/db/crucible.db"))
    ap.add_argument("--engine", default="41fdc5f16d38")
    ap.add_argument("--list", type=int, default=0, help="list the instances re-routed at this N")
    args = ap.parse_args()
    board = solved_cells(args.db, args.engine)
    rows = []
    for line in open(args.tsv):
        if line.startswith("#") or not line.strip():
            continue
        ipc, variant, label, pc, po, ps, pf, fc, fo, fs, ff = line.rstrip("\n").split("\t")
        rows.append(dict(ipc=ipc, variant=variant, label=label, pc=pc, po=po, ps=float(ps), pf=pf, fc=fc, fo=fo, fs=float(fs), ff=ff))
    n = len(rows)
    both = [r for r in rows if r["pf"] != "-" and r["ff"] != "-"]
    same = [r for r in both if r["pf"] == r["ff"]]
    same_ops = [r for r in both if r["pf"] != r["ff"] and r["po"] == r["fo"]]
    only_fix = [r for r in rows if r["pf"] == "-" and r["ff"] != "-"]
    only_plain = [r for r in rows if r["pf"] != "-" and r["ff"] == "-"]
    neither = [r for r in rows if r["pf"] == "-" and r["ff"] == "-"]
    print(f"{n} instances; both routes ground {len(both)}: the same task on {len(same)}, "
          f"the same op count under a different numbering on {len(same_ops)}, a different op count on {len(both) - len(same) - len(same_ops)}")
    print(f"only the fixpoint route grounds inside the wall: {len(only_fix)}; only the plain route: {len(only_plain)}; neither: {len(neither)}")

    def cells(r):
        return board.get((r["variant"], r["label"]), [0, 0])

    for name, group in (("only fixpoint grounds", only_fix), ("only plain grounds", only_plain), ("neither grounds", neither)):
        by = collections.Counter()
        solved = total = 0
        for r in group:
            by[r["variant"]] += 1
            c = cells(r)
            total += c[0]
            solved += c[1]
        print(f"\n{name}: {len(group)} instances = {total} board cells, {solved} of them banked by {args.engine}")
        for v, k in by.most_common():
            print(f"   {k:>3}  {v}")

    print("\ngate: re-route when the plain route keeps > N candidates (instances where both routes ground and the task differs)")
    print(f"{'N':>9} {'instances':>9} {'cells':>6} {'banked':>6} {'plain s':>8} {'fix s':>7}")
    differ = [r for r in both if r["pf"] != r["ff"] and r["pc"] != "-"]
    for N in (0, 1_000, 10_000, 50_000, 100_000, 250_000, 500_000, 1_000_000):
        g = [r for r in differ if int(r["pc"]) > N]
        tc = sum(cells(r)[0] for r in g)
        sc = sum(cells(r)[1] for r in g)
        print(f"{N:>9} {len(g):>9} {tc:>6} {sc:>6} {sum(r['ps'] for r in g):>8.0f} {sum(r['fs'] for r in g):>7.0f}")
    if args.list:
        print(f"\nre-routed at N = {args.list}:")
        for r in sorted((r for r in differ if int(r["pc"]) > args.list), key=lambda r: -int(r["pc"])):
            c = cells(r)
            print(f"   {r['variant'] + '/' + r['label']:<52} cands {r['pc']:>9} -> {r['fc']:>8}  ops {r['po']:>7} / {r['fo']:>7}  {r['ps']:6.2f} s -> {r['fs']:6.2f} s  banked {c[1]}/{c[0]}")
    slow = [r for r in rows if r["fs"] > 2 * r["ps"] + 0.5 and r["pf"] != "-"]
    print(f"\nfixpoint slower than 2x plain + 0.5 s: {len(slow)} instances")
    for r in sorted(slow, key=lambda r: r["ps"] - r["fs"])[:15]:
        print(f"   {r['variant'] + '/' + r['label']:<52} {r['ps']:6.2f} s -> {r['fs']:6.2f} s  cands {r['pc']} -> {r['fc']}")


if __name__ == "__main__":
    main()
