#!/usr/bin/env python3
"""Lane S, the type-based queue's night, read across two engines: the
standing eight rungs are engine 6facbec9163c's rows (0.31's matrix), the
candidate `lamatype` is 8a5618f2b26c's. A cell is solved by a rung when
any of its done runs solved it inside the wall (matrix-read.py's rule).
The database is opened immutably."""
import collections, importlib.util, os, sys
here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("mr", os.path.join(here, "../../matrix-read.py"))
mr = importlib.util.module_from_spec(spec); spec.loader.exec_module(mr)
db = mr.open_db(os.path.expanduser("~/.crucible/db/crucible.db"))
EIGHT = ["ehc", "novlight", "lama", "driver", "bfs", "lamanov", "front", "driverx"]
base = mr.matrix(db, "6facbec9163c")
cand = mr.matrix(db, "8a5618f2b26c")
WALL = 60.0
def ok(d, r):
    t = d.get(r); return t is not None and t <= WALL
cells = [c for c in base if all(r in base[c] for r in EIGHT)]
have = [c for c in cells if "lamatype" in cand.get(c, {})]
print(f"cells carrying the eight: {len(cells)}; of them read under lamatype: {len(have)}")
print("missing:", sorted(set(cells) - set(have)))
T = lambda c: ok(cand[c], "lamatype")
print("\ncoverage on these cells:")
for r in EIGHT:
    print(f"  {r:<9} {sum(ok(base[c], r) for c in have):4d}")
print(f"  lamatype  {sum(T(c) for c in have):4d}")
orc = [c for c in have if any(ok(base[c], r) for r in EIGHT)]
uniq = sorted(c for c in have if T(c) and c not in set(orc))
print(f"\noracle over the eight: {len(orc)}; with lamatype: {len(orc) + len(uniq)}")
print(f"lamatype unique against the eight: {len(uniq)}")
for c in uniq: print(f"   {c[0]} {c[1]}  {cand[c]['lamatype']:.1f}s")
five = ["ehc", "novlight", "lama", "driver", "bfs"]
u5 = [c for c in have if T(c) and not any(ok(base[c], r) for r in five)]
print(f"lamatype unique against the standing five: {len(u5)}")
L = lambda c: ok(base[c], "lama")
gain = sorted(c for c in have if T(c) and not L(c)); lost = sorted(c for c in have if L(c) and not T(c))
print(f"\nagainst plain lama: both {sum(T(c) and L(c) for c in have)}, gained {len(gain)}, lost {len(lost)}")
def bydom(cs):
    k = collections.Counter(c[0] for c in cs); return ", ".join(f"{v} {n}" for v, n in sorted(k.items(), key=lambda x: -x[1]))
open(os.path.join(here,"lamatype-cells.txt"),"w").write("".join(f"{k}\t{v}\t{l}\n" for k,cs in (("gained",gain),("lost",lost)) for v,l in cs))
print("  gained:", bydom(gain)); print("  lost:  ", bydom(lost))
both = [c for c in have if T(c) and L(c)]
print(f"  wall on the cells both solve: lama {sum(base[c]['lama'] for c in both):.0f} s, lamatype {sum(cand[c]['lamatype'] for c in both):.0f} s")
N = lambda c: ok(base[c], "lamanov")
print(f"against lamanov: both {sum(T(c) and N(c) for c in have)}, typed only {sum(T(c) and not N(c) for c in have)}, lamanov only {sum(N(c) and not T(c) for c in have)}")
# as a replacement for lama in the standing five
def orc_of(rs, extra=False): return sum(any(ok(base[c], r) for r in rs) or (extra and T(c)) for c in have)
print(f"\noracle, standing five: {orc_of(five)}; lama swapped for lamatype: {orc_of([r for r in five if r!='lama'], True)}; five plus lamatype: {orc_of(five, True)}")
