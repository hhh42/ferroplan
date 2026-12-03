#!/usr/bin/env python3
"""The per-rung matrix's sample (0.31 Phase 0.5, docs/roadmap-0.31.md Lane A).

Picks a stratified sample of cells from the crucible database -- every
variant of the named boards, at most N instances a variant spread over the
instance index -- and writes the rows file `crucible sweep --rows` reads,
plus the sweep commands that build the matrix: one subset per rung,
`--env FF_RUNG_ONLY=<rung>`, named `matrix31-<rung>` so each lands on its
own board row and its own stage.

    python3 benchmarks/matrix-sample.py --engine <blake3 of the banked 0.30.0>
        --per-variant 12 --out benchmarks/probes-0.31/matrix/rows.txt

`--per-variant 6` is the 600-cell fallback. The sample is DETERMINISTIC
for a given database (sorted variants, evenly spaced indices), so a re-run
of the script picks the same rows and the matrix can be resumed.

THE NIGHT-SIZED READ (0.32 Phase 0.5): `--night` samples EVERY board of
the baseline -- optimal, numeric, temporal and preference with the
classical ones -- and picks, per variant, cells from its FRONTIER BAND
instead of the whole index: from the last instance every band engine
solved on every board on every attempt, to the first none of them ever
solved, one instance wider each side. An evenly spaced sample spends most
of its cells on instances every engine solves or none does; the band is
where a change can show. A rows file is `variant/label` whatever the
board, so the band is the variant's over all its boards and every board
carrying the variant runs the same labels.

    python3 benchmarks/matrix-sample.py --night \
        --band 89cfdc5f06ed,7fdf185b91e6,b02061eded16,41fdc5f16d38 \
        --engine 41fdc5f16d38 --per-variant 3 \
        --out benchmarks/probes-0.32/night32/rows.txt

Its receipt -- how often the sample's sign matched the full 8,444 on the
cuts it did not see -- is `benchmarks/night-agreement.py`. Read that before
reading anything on the sample.

The database is opened immutably; nothing here writes to it.
"""

import argparse
import os
import sqlite3
import sys

# The satisficing / agile / multi-core boards the classical ladder runs on:
# the table is learned for THESE track classes. Temporal, optimal and
# preference boards have their own ladders and are not in the matrix.
DEFAULT_BOARDS = [
    "ipc67-results",  # 2008 + 2011 seq-sat
    "ipc5-prop",
    "ipc2014-sat",
    "ipc2014-agile",
    "ipc2018-sat",
    "ipc2023-sat",
]

RUNGS = ["ehc", "novlight", "lama", "driver", "bfs"]


def open_db(path):
    uri = f"file:{path}?immutable=1"
    return sqlite3.connect(uri, uri=True)


def cells(db, engine, boards):
    """(board, variant, label, sort_key) for every run row of `engine` on
    the boards, de-duplicated by cell."""
    q = """
    SELECT b.name, v.name, i.label, i.sort_key
      FROM run r
      JOIN board b ON b.id = r.board_id
      JOIN instance i ON i.id = r.instance_id
      JOIN variant v ON v.id = i.variant_id
      JOIN engine e ON e.id = r.engine_id
     WHERE e.blake3 LIKE ? AND b.env = '{}'
    """
    rows = db.execute(q, (engine + "%",)).fetchall()
    seen = set()
    out = []
    for board, variant, label, sort_key in rows:
        if boards and board not in boards:
            continue
        key = (board, variant, label)
        if key in seen:
            continue
        seen.add(key)
        out.append((board, variant, label, sort_key))
    return out


def stratify(rows, per_variant):
    """At most `per_variant` labels a variant, evenly spaced over the sorted
    instance index: the small, the middle and the large of every domain."""
    by_variant = {}
    for board, variant, label, sort_key in rows:
        by_variant.setdefault((board, variant), []).append((sort_key, label))
    picked = []
    for (board, variant), labels in sorted(by_variant.items()):
        labels.sort()
        n = len(labels)
        if n <= per_variant:
            idx = range(n)
        else:
            idx = sorted({round(k * (n - 1) / (per_variant - 1)) for k in range(per_variant)})
        for k in idx:
            picked.append((board, variant, labels[k][1]))
    return picked


def outcomes(db, engine):
    """`(board, variant, label) -> (sort_key, first, banked, secs)` for
    `engine`'s default-env rows: `first` is the first attempt's solved bit,
    `banked` whether any attempt solved, `secs` the first attempt's wall."""
    q = """
    SELECT b.name, v.name, i.label, i.sort_key, r.solved, r.time_secs
      FROM run r
      JOIN board b ON b.id = r.board_id
      JOIN instance i ON i.id = r.instance_id
      JOIN variant v ON v.id = i.variant_id
      JOIN engine e ON e.id = r.engine_id
     WHERE e.blake3 LIKE ? AND b.env = '{}' AND r.state = 'done'
     ORDER BY r.attempt
    """
    out = {}
    for board, variant, label, sort_key, solved, secs in db.execute(q, (engine + "%",)):
        key = (board, variant, label)
        if key in out:
            sk, first, banked, t = out[key]
            out[key] = (sk, first, banked or bool(solved), t)
        else:
            out[key] = (sort_key, bool(solved), bool(solved), secs)
    return out


def variant_index(base):
    """`variant -> [(sort_key, label)]` sorted, and `variant -> boards`."""
    labels, boards = {}, {}
    for (board, variant, label), row in base.items():
        labels.setdefault(variant, set()).add((row[0], label))
        boards.setdefault(variant, set()).add(board)
    return {v: sorted(ls) for v, ls in labels.items()}, boards


def band_of(variant, labels, boards, band_engines):
    """The frontier band `[lo, hi)` over `labels`: an instance is SOLID when
    every band engine solved it on every board on its first attempt, DEAD
    when none ever banked it; the band runs from the last of the solid
    prefix to the first of the dead suffix, one wider each side."""
    solid, dead = [], []
    for _, label in labels:
        firsts, banks = [], []
        for cells in band_engines:
            for board in boards:
                row = cells.get((board, variant, label))
                if row is not None:
                    firsts.append(row[1])
                    banks.append(row[2])
        solid.append(bool(firsts) and all(firsts))
        dead.append(not any(banks))
    n = len(labels)
    lo = 0
    while lo < n and solid[lo]:
        lo += 1
    hi = n
    while hi > 0 and dead[hi - 1]:
        hi -= 1
    lo, hi = max(0, lo - 1), min(n, hi + 1)
    if hi <= lo:  # a solid prefix that runs straight into a dead suffix
        lo, hi = max(0, lo - 1), min(n, lo + 1)
    return lo, hi


def spread(lo, hi, per):
    m = hi - lo
    if m <= per:
        return list(range(lo, hi))
    if per == 1:
        return [lo + m // 2]
    return sorted({lo + round(k * (m - 1) / (per - 1)) for k in range(per)})


def night_sample(base, band_engines, per_variant, rng=None, even=False):
    """The night sample: `[(variant, label)]`, at most `per_variant` a
    variant from its frontier band (`even`: from its whole index, the
    matrix's rule). `rng` draws at random inside the band instead of evenly
    spaced -- the agreement receipt's resampling, never the sample itself."""
    labels, boards = variant_index(base)
    picked = []
    for variant in sorted(labels):
        ls = labels[variant]
        lo, hi = (0, len(ls)) if even else band_of(variant, ls, boards[variant], band_engines)
        if rng is not None and hi - lo > per_variant:
            idx = [lo + k for k in rng.sample(range(hi - lo), per_variant)]
        else:
            idx = spread(lo, hi, per_variant)
        picked += [(variant, ls[k][1]) for k in idx]
    return picked


def night_cells(base, picked):
    """Every `(board, variant, label)` the rows file selects: a row is
    `variant/label` on every board that carries it."""
    want = set(picked)
    return [k for k in base if (k[1], k[2]) in want]


def night_main(args, db):
    base = outcomes(db, args.engine)
    if not base:
        sys.exit(f"no rows for engine {args.engine!r}: is it the banked baseline's hash?")
    band_engines = []
    for h in args.band.split(","):
        cells = outcomes(db, h.strip())
        if not cells:
            sys.exit(f"--band: no rows for engine {h!r}")
        band_engines.append(cells)
    picked = night_sample(base, band_engines, args.per_variant)
    cells = night_cells(base, picked)
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w") as f:
        f.write(
            f"# {args.name}: {len(picked)} rows -> {len(cells)} cells on every board, "
            f"<= {args.per_variant} a variant from its frontier band, "
            f"baseline {args.engine}, band engines {args.band}\n"
        )
        for variant, label in picked:
            f.write(f"{variant}/{label}\n")
    per_board = {}
    for board, _, _ in cells:
        per_board[board] = per_board.get(board, 0) + 1
    secs = sum(base[k][3] if base[k][3] is not None else 60 for k in cells)
    print(f"{len(picked)} rows -> {len(cells)} cells of {len(base)} on {len(per_board)} boards:")
    for b, n in sorted(per_board.items()):
        print(f"  {b:<22} {n}")
    print(f"the baseline spent {secs / 3600:.1f} child-hours on these cells (first attempts)")
    print("\nthe sweep (a subset, its own stage):")
    print(
        f"  crucible --repo {args.repo} sweep --set {args.set} --rows {args.out} "
        f"--engine {args.ff} --name {args.name} --headless"
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--db", default=os.path.expanduser("~/.crucible/db/crucible.db"))
    ap.add_argument("--engine", required=True, help="blake3 (prefix) of the engine whose rows define the cells -- the banked baseline")
    ap.add_argument("--board", action="append", default=[], help="board id (repeatable); default: the classical sat/agile/mco boards")
    ap.add_argument("--per-variant", type=int, default=12)
    ap.add_argument("--out", required=True, help="rows file to write (variant/label per line)")
    ap.add_argument("--ff", default=os.path.expanduser("~/ferroplan-0.31/target/release/ff"), help="the engine the matrix measures")
    ap.add_argument("--repo", default=os.path.expanduser("~/ferroplan"))
    ap.add_argument("--set", default="cut30", help="the manifest set the boards belong to (a subset never writes the set's stage; cut31 is added at the cut)")
    ap.add_argument("--night", action="store_true", help="the night-sized read: every board, frontier-band cells (see the module doc)")
    ap.add_argument("--band", default="", help="--night: comma-separated blake3 prefixes of the engines whose rows define each variant's frontier band")
    ap.add_argument("--name", default="night32", help="--night: the subset's name")
    args = ap.parse_args()

    db = open_db(args.db)
    if args.night:
        if not args.band:
            sys.exit("--night needs --band <engine,engine,...>")
        return night_main(args, db)
    boards = args.board or DEFAULT_BOARDS
    rows = cells(db, args.engine, boards)
    if not rows:
        sys.exit(f"no rows for engine {args.engine!r} on {boards}: is it the banked baseline's hash?")
    picked = stratify(rows, args.per_variant)
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w") as f:
        f.write(f"# matrix sample: {len(picked)} cells, <= {args.per_variant} a variant, engine {args.engine}\n")
        for board, variant, label in picked:
            f.write(f"{variant}/{label}  # {board}\n")
    per_board = {}
    for board, _, _ in picked:
        per_board[board] = per_board.get(board, 0) + 1
    print(f"{len(picked)} cells from {len(rows)} ({len(set((b, v) for b, v, _, _ in rows))} variants):")
    for b, n in sorted(per_board.items()):
        print(f"  {b:<22} {n}")
    serial_h = len(picked) * len(RUNGS) * 60 / 3600
    print(f"worst case {serial_h:.0f} child-hours serial over {len(RUNGS)} rungs; ~{serial_h / 8:.0f} h at width 8")
    print("\nthe sweeps, one per rung (quiet hours; the referee runs every cell solo):")
    board_flags = " ".join(f"--board {b}" for b in sorted(per_board))
    for rung in RUNGS:
        print(
            f"  crucible --repo {args.repo} sweep --set {args.set} {board_flags} "
            f"--rows {args.out} --engine {args.ff} --env FF_RUNG_ONLY={rung} "
            f"--name matrix31-{rung} --headless"
        )
    print("\nthen: python3 benchmarks/ladder-table.py --engine <the matrix engine's blake3> --out benchmarks/probes-0.31/matrix/table.txt")


if __name__ == "__main__":
    main()
