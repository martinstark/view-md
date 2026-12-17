# CSV and TSV verification

Tested with the Linux release profile in headless Sway at 1280 × 720.
The original binary was built from `ff46a9c`. Each comparison alternated
fresh processes using frozen inputs and isolated preferences, with three
warm-ups and 30 measured launches per fixture per binary. These are warm
filesystem-cache results. The first process in each series is kept separately
in the raw data. A frame is counted at `first_present`, before monitor scanout.

## Final comparison

Median / p95 in milliseconds. Internal time runs from Rust main to first
present. External time includes process startup through receipt of the trace.
The comparison for CSV and TSV uses the first working grid.

| Fixture | Original internal | Final internal | Original external | Final external |
| --- | --- | --- | --- | --- |
| README.md | 5.52 / 6.10 | 5.45 / 5.78 | 6.44 / 7.01 | 6.32 / 6.67 |
| big.json | 10.03 / 10.85 | 10.31 / 10.99 | 10.84 / 11.68 | 11.13 / 11.81 |
| code-early.md | 7.16 / 7.73 | 7.07 / 7.68 | 8.01 / 8.59 | 7.92 / 8.68 |
| departures.csv | 4.15 / 4.32 | 4.20 / 4.37 | 4.90 / 5.11 | 4.94 / 5.18 |
| ferry.docx | 2.58 / 2.96 | 2.54 / 2.78 | 3.38 / 3.75 | 3.33 / 3.65 |
| places.tsv | 2.20 / 2.35 | 2.23 / 2.31 | 2.87 / 3.05 | 2.89 / 3.06 |
| test.json | 3.83 / 3.96 | 3.83 / 4.00 | 4.58 / 4.72 | 4.60 / 4.79 |
| test.md | 5.02 / 5.36 | 5.09 / 5.38 | 5.83 / 6.18 | 5.96 / 6.23 |

## Implementation checkpoints

Internal median / p95 in milliseconds. The parser-only checkpoint had no file dispatch yet.
The local raw comparisons in `target/phase1/` include both clocks for the
original, preceding and candidate builds. Each pair is [internal, external].
The first three pairs are the warm-ups.

| Change | README | test.md | code-early.md | test.json | big.json | ferry.docx | departures.csv | places.tsv |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Parser | 5.30 / 6.63 | 5.00 / 5.52 | 6.79 / 7.17 | 3.77 / 3.89 | 9.94 / 10.25 | 2.48 / 2.63 | — | — |
| Virtual grid | 5.23 / 6.69 | 5.04 / 5.38 | 6.88 / 7.35 | 3.82 / 4.00 | 10.41 / 10.67 | 2.47 / 2.65 | 4.02 / 4.23 | 2.22 / 2.29 |
| Horizontal navigation | 5.21 / 5.50 | 5.10 / 5.43 | 7.00 / 7.66 | 3.93 / 4.12 | 10.17 / 10.63 | 2.55 / 2.77 | 4.04 / 4.18 | 2.26 / 2.35 |
| Overflow indicators | 5.22 / 6.36 | 5.13 / 5.57 | 7.00 / 7.32 | 3.94 / 4.19 | 10.24 / 10.66 | 2.55 / 2.64 | 4.08 / 4.27 | 2.19 / 2.32 |
| Header and pinning | 5.24 / 6.40 | 5.18 / 5.68 | 7.08 / 7.56 | 3.86 / 4.12 | 10.30 / 10.55 | 2.51 / 2.62 | 4.14 / 4.30 | 2.21 / 2.33 |
| Search and hints | 5.20 / 5.79 | 5.12 / 5.47 | 6.87 / 7.33 | 3.84 / 4.08 | 10.11 / 10.46 | 2.51 / 2.63 | 4.12 / 4.33 | 2.26 / 2.43 |
| Sorting | 5.22 / 6.42 | 5.03 / 5.43 | 6.90 / 7.52 | 3.88 / 4.02 | 10.11 / 10.45 | 2.55 / 2.84 | 4.13 / 4.27 | 2.26 / 2.33 |
| Shortcut overlay | 5.20 / 6.26 | 5.01 / 5.45 | 6.91 / 7.36 | 3.84 / 4.08 | 10.24 / 10.56 | 2.48 / 2.63 | 4.08 / 4.26 | 2.19 / 2.27 |
| Selection and resize | 5.22 / 6.37 | 5.03 / 5.29 | 7.03 / 7.67 | 3.84 / 4.05 | 10.08 / 10.28 | 2.49 / 2.63 | 4.10 / 4.25 | 2.24 / 2.31 |
| Documentation build | 5.50 / 6.16 | 5.00 / 5.39 | 7.43 / 9.02 | 3.84 / 3.98 | 10.01 / 10.41 | 2.51 / 2.81 | 4.26 / 4.69 | 2.24 / 2.29 |
| Dense grid hints | 5.45 / 5.78 | 5.09 / 5.38 | 7.07 / 7.68 | 3.83 / 4.00 | 10.31 / 10.99 | 2.54 / 2.78 | 4.20 / 4.37 | 2.23 / 2.31 |

## Observations

No comparison crossed the plan's regression thresholds. The largest change
in median first present for an existing fixture was +0.28 ms on big.json.
It was already over the 8.3 ms target. These results cover startup only.

- The wide CSV sample opens with 53 records and 14 columns. Pin the first
  column, search for `northern` and verify that row 50 shows route 0060
  next to the selected value in column 14. Ctrl+C returned `Northern lights`.
- After changing theme and zoom and narrowing the output to 480 × 640,
  searching for `board` and inspecting the cell showed both lines.
  Clipboard output preserved the newline. A visible hint copied `Route`.
- Tested live reload and checked that a malformed replacement leaves the
  previous view intact in a unit test. Pointer geometry is covered by the
  zoomed, pinned grid hit-test test.
- A generated CSV with one header and 100,000 data records of 100 columns
  reached first present in 3.43 ms in a single smoke test. The trace showed
  64 records sampled. With column one pinned, `G` then `$` reached the
  final cell. Reading through to the end and sorting are synchronous and
  can pause interaction on larger files.

## Repeat the stress test

From the repository root, generate a temporary file with a unique final cell.

```sh
file=$(mktemp --suffix=.csv)
python3 - "$file" <<'PY'
import sys
with open(sys.argv[1], "w") as f:
    print(",".join(f"Field {i}" for i in range(100)), file=f)
    for i in range(100000):
        print(f"{i:06}," + "test," * 98 + ("finish" if i == 99999 else "test"), file=f)
PY
target/release/vmd --trace "$file"
```

Search for `finish` and expect row 100001, column 100. The first field of
that record reads `099999`.
