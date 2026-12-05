#!/usr/bin/env python3
"""Read cover.tsv (Lane V.0): violations, and per domain what each fix moves.

    python3 benchmarks/probes-0.32/vars/cover-read.py benchmarks/probes-0.32/vars/cover.tsv
"""
import collections
import csv
import sys

rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
arms = sorted({k.split(".")[0] for k in rows[0] if "." in k}, key=lambda a: (a != "none", a != "all", a))
ok = [r for r in rows if r.get("none.groups") not in (None, "-", "missing") and r.get("all.groups") not in (None, "-")]
print(f"{len(rows)} cells, {len(ok)} with a receipt on both arms, {sum(r['solved'] == '0' for r in ok)} of them unsolved by the baseline")
for a in arms:
    v = [r for r in ok if r.get(f"{a}.violations") not in ("0", "-", None)]
    print(f"violations, arm {a}: {len(v)} cells" + ("  " + ", ".join(f"{r['variant']}/{r['label']}={r[a + '.violations']}" for r in v[:8]) if v else ""))
i = lambda r, k: int(r[k]) if r.get(k, "-") not in ("-", "?", None) else 0
cov = lambda r, a: i(r, f"{a}.covered") / max(1, i(r, f"{a}.facts"))
print("\nper fix, cells whose cover changes (variables or covered facts):")
for a in arms[1:]:
    ch = [r for r in ok if r.get(f"{a}.groups", "-") != "-" and (r[f"{a}.variables"], r[f"{a}.covered"]) != (r["none.variables"], r["none.covered"])]
    print(f"  {a:5} {len(ch):4} cells, {sum(r['solved'] == '0' for r in ch)} unsolved; {len({r['variant'] for r in ch})} variants")
dom = collections.defaultdict(list)
for r in ok:
    dom[r["variant"]].append(r)
print("\nvariant                                              cells unsolved  covered none -> all   variables none -> all  largest")
tot = [0, 0]
for d, rs in sorted(dom.items(), key=lambda kv: -(sum(cov(r, "all") - cov(r, "none") for r in kv[1]) / len(kv[1]))):
    cn, ca = sum(cov(r, "none") for r in rs) / len(rs), sum(cov(r, "all") for r in rs) / len(rs)
    vn, va = sum(i(r, "none.variables") for r in rs) / len(rs), sum(i(r, "all.variables") for r in rs) / len(rs)
    uns = sum(r["solved"] == "0" for r in rs)
    if ca - cn >= 0.10:
        tot[0] += len(rs)
        tot[1] += uns
    if abs(ca - cn) < 0.005 and abs(va - vn) < 0.5:
        continue
    print(f"{d[:52]:52} {len(rs):5} {uns:8}  {cn:6.0%} -> {ca:4.0%}   {vn:9.0f} -> {va:6.0f}   {max(i(r, 'none.largest') for r in rs)} -> {max(i(r, 'all.largest') for r in rs)}")
print(f"\ncells in variants whose mean covered share rises 10 points or more: {tot[0]}, {tot[1]} unsolved by the baseline")
