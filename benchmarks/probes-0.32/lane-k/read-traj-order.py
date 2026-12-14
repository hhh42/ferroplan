#!/usr/bin/env python3
"""Lane K: the ipc5-constraints board whole, one engine, banked rows only --
`on` = FF_K_AB=order (default on, ladder first), `plain` = FF_TCOMPRESS_TRAJ=0.
Row for row, by variant. The database is opened immutably."""
import collections, os, sqlite3
db = sqlite3.connect(f"file:{os.path.expanduser('~/.crucible/db/crucible.db')}?immutable=1", uri=True)
q = """SELECT substr(e.blake3,1,12), v.name, i.label, r.solved, r.time_secs
  FROM run r JOIN board b ON b.id=r.board_id JOIN instance i ON i.id=r.instance_id
  JOIN variant v ON v.id=i.variant_id JOIN engine e ON e.id=r.engine_id
 WHERE b.name='ipc5-constraints' AND r.banked=1 AND r.state='done' AND b.env=?"""
arms = {"on": '{"FF_K_AB":"order"}', "plain": '{"FF_TCOMPRESS_TRAJ":"0"}'}
R, eng = {}, {}
for a, e in arms.items():
    rows = db.execute(q, (e,)).fetchall()
    eng[a] = sorted({r[0] for r in rows}); R[a] = {(v, l): (s, t) for _, v, l, s, t in rows}
print("engines:", eng)
O, P = R["on"], R["plain"]; cells = sorted(set(O) & set(P))
print(f"rows in both: {len(cells)}; solved on {sum(O[c][0] for c in cells)}, plain {sum(P[c][0] for c in cells)}")
gain = [c for c in cells if O[c][0] and not P[c][0]]; lost = [c for c in cells if P[c][0] and not O[c][0]]
print(f"gained {len(gain)}, lost {len(lost)}")
for nm, cs, A in (("gained", gain, O), ("lost", lost, P)):
    for c in cs: print(f"  {nm:<6} {c[0]} {c[1]}  {A[c][1]}s")
print("\nby variant (on / plain of n):")
for v in sorted({c[0] for c in cells}):
    cs = [c for c in cells if c[0] == v]
    print(f"  {v:<50} {sum(O[c][0] for c in cs):3d} / {sum(P[c][0] for c in cs):3d}  of {len(cs)}")
both = [c for c in cells if O[c][0] and P[c][0]]
print(f"\nwall on the {len(both)} rows both solve: on {sum(O[c][1] or 0 for c in both):.0f} s, plain {sum(P[c][1] or 0 for c in both):.0f} s")
