#!/usr/bin/env python3
"""Lane S, the queue's place: the whole ladder on the 1,008 rows, one engine
(2afad41f6fd7), banked rows only -- `typed` = FF_LAMATYPE_RUNG=1, the rung after the LAMA
slot, `plain` = FF_LADDER_AB=plain2 (read by nothing). Cell for cell, with the
wall on the cells both solve. The database is opened immutably."""
import collections, os, sqlite3
db = sqlite3.connect(f"file:{os.path.expanduser('~/.crucible/db/crucible.db')}?immutable=1", uri=True)
q = """SELECT b.name, v.name, i.label, r.solved, r.time_secs, r.timing_quality
  FROM run r JOIN board b ON b.id=r.board_id JOIN instance i ON i.id=r.instance_id
  JOIN variant v ON v.id=i.variant_id JOIN engine e ON e.id=r.engine_id
 WHERE e.blake3 LIKE '2afad41f6fd7%' AND r.banked=1 AND r.state='done' AND b.env=?"""
arms = {"typed": '{"FF_LAMATYPE_RUNG":"1"}', "plain": '{"FF_LADDER_AB":"plain2"}'}
R = {a: {(bd, v, l): (s, t, tq) for bd, v, l, s, t, tq in db.execute(q, (e,))} for a, e in arms.items()}
T, P = R["typed"], R["plain"]
cells = sorted(set(T) & set(P))
print(f"cells in both arms: {len(cells)} (typed only {len(set(T)-set(P))}, plain only {len(set(P)-set(T))})")
print(f"solved: typed {sum(T[c][0] for c in cells)}, plain {sum(P[c][0] for c in cells)}")
gain = [c for c in cells if T[c][0] and not P[c][0]]; lost = [c for c in cells if P[c][0] and not T[c][0]]
print(f"gained {len(gain)}, lost {len(lost)}")
for nm, cs, A in (("gained", gain, T), ("lost", lost, P)):
    for c in cs: print(f"  {nm:<6} {c[0]:<14} {c[1]} {c[2]}  {A[c][1]:.1f}s ({A[c][2]})")
def bydom(cs): k = collections.Counter(c[1] for c in cs); return ", ".join(f"{v} {n}" for v, n in sorted(k.items(), key=lambda x: -x[1]))
print("gained by variant:", bydom(gain)); print("lost by variant:  ", bydom(lost))
both = [c for c in cells if T[c][0] and P[c][0]]
st, sp = sum(T[c][1] for c in both), sum(P[c][1] for c in both)
print(f"\nwall on the {len(both)} cells both solve: typed {st:.0f} s, plain {sp:.0f} s")
clean = [c for c in both if T[c][2] == P[c][2] == "clean"]
print(f"  of them both clean-timed: {len(clean)}; typed {sum(T[c][1] for c in clean):.0f} s, plain {sum(P[c][1] for c in clean):.0f} s")
slow = sorted(both, key=lambda c: T[c][1] - P[c][1])
print("  biggest typed speedups:", ", ".join(f"{c[1]} {c[2]} {P[c][1]:.0f}->{T[c][1]:.0f}" for c in slow[:5]))
print("  biggest typed slowdowns:", ", ".join(f"{c[1]} {c[2]} {P[c][1]:.0f}->{T[c][1]:.0f}" for c in slow[-5:][::-1]))
print("\nby board (typed / plain):")
for bd in sorted({c[0] for c in cells}):
    cs = [c for c in cells if c[0] == bd]
    print(f"  {bd:<14} {sum(T[c][0] for c in cs):4d} / {sum(P[c][0] for c in cs):4d}  of {len(cs)}")
