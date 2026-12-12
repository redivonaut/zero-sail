"""Parse SF --latency capture files into frame-interval stats.

Each sf*-HHMMSS.txt holds the SF ring buffer's last ~127 presented-frame
timestamps at sample time. The parser uses column 2 (actual-present time);
column 3 is the frame-ready time and is not used. Consecutive samples leave
a HOLE between them (the ring buffer is shorter than the poll interval), so
deltas are computed WITHIN each file only; cross-file gaps are ignored (they
are sampling artifacts, not frame intervals). Animation-window runs never
stitch across files for the same reason.

Filtering (the docs/diagnostics.md methodology): zero timestamps and
intervals >1000 ms (scene cuts / stale-ring mixing) are discarded before
window detection and also break animation runs; their counts are reported.

Overlapping ring windows: when the poll interval is shorter than the ring
span, adjacent files repeat the same frames. Per-file stats are unaffected,
but pooled stats count those intervals once per file. The overlap is
reported (not deduplicated) so it stays visible in the output.

  - dwell: intervals outside animation windows
  - animation windows: runs of >=3 consecutive within-file intervals >50 ms
    (r5/r6 methodology: period-avg + tail-median FPS per window)

Usage: python scripts/parse-anim.py [glob-prefix]
"""
import glob
import sys
from pathlib import Path

MAX_INTERVAL_MS = 1000.0
ANIM_MS = 50.0
MIN_RUN = 3
GAP = float("inf")  # run boundary kept for a discarded >MAX_INTERVAL_MS interval


def fps(ms):
    return 1000.0 / ms if ms > 0 else 0.0


def tail_med(xs, n=40):
    t = sorted(xs)[-n:]
    k = len(t)
    return t[k // 2] if k % 2 else (t[k // 2 - 1] + t[k // 2]) / 2


def file_label(path):
    """Timestamp label from a file name, independent of the path separator."""
    stem = Path(path).stem
    return stem.rsplit("-", 1)[-1] or stem


def sort_key(path):
    """Chronological order by HHMMSS within one day; unparsable names last.

    HHMMSS is fixed-width, so lexicographic order is chronological; a
    capture set crossing midnight can order wrongly.
    """
    label = file_label(path)
    if label.isdigit():
        return (0, label, Path(path).name)
    return (1, "", Path(path).name)


prefix = sys.argv[1] if len(sys.argv) > 1 else "sf3"
files = sorted(glob.glob(f"target/sf-loop/{prefix}-*.txt"), key=sort_key)
if not files:
    print(f"no files for prefix {prefix!r}")
    sys.exit(1)

per_file = []      # (label, [interval_ms, ...]) in chronological order
zero_ts = 0
long_intervals = 0
overlap = 0
seen = set()
for f in files:
    vals = []
    for line in open(f, encoding="utf-8", errors="replace"):
        parts = line.strip().split("\t")
        if len(parts) < 2:
            continue
        try:
            v = int(parts[1])
        except ValueError:
            continue
        if v <= 0:
            zero_ts += 1
            continue
        vals.append(v)
    vals.sort()
    overlap += sum(1 for v in vals if v in seen)
    seen.update(vals)
    d = []
    for i in range(1, len(vals)):
        delta = (vals[i] - vals[i - 1]) / 1e6
        if delta <= 0:
            continue
        if delta > MAX_INTERVAL_MS:
            long_intervals += 1
            d.append(GAP)  # keep the hole as a run boundary
            continue
        d.append(delta)
    per_file.append((file_label(f), d))

all_deltas = [x for _, d in per_file for x in d if x != GAP]
print(f"files={len(files)} within-file intervals={len(all_deltas)}")
print(
    f"filtered: zero/non-positive timestamps={zero_ts}, "
    f"intervals >{MAX_INTERVAL_MS:.0f}ms={long_intervals}"
)
if overlap:
    print(
        f"cross-file ring overlap: {overlap} timestamp(s) repeated across "
        "files (pooled stats count them once per file; not deduplicated)"
    )
if not all_deltas:
    sys.exit(0)

# per-file view (chronological): contamination check
for label, d in per_file:
    xs = [x for x in d if x != GAP]
    if not xs:
        continue
    n50 = sum(1 for x in xs if x > ANIM_MS)
    print(f"  {label}: n={len(xs)} med={tail_med(xs):.1f}ms >50ms={n50}/{len(xs)} max={max(xs):.0f}ms")

# animation windows: runs of >=MIN_RUN consecutive intervals >ANIM_MS,
# reset at every file boundary (never stitched across the sampling hole).
windows = []       # list of lists of (file_index, interval_index)
for fi, (_, d) in enumerate(per_file):
    run = []
    for i, x in enumerate(d):
        if x > ANIM_MS and x != GAP:
            run.append((fi, i))
        else:
            if len(run) >= MIN_RUN:
                windows.append(run)
            run = []
    if len(run) >= MIN_RUN:
        windows.append(run)

in_window = {p for w in windows for p in w}
dwell = [
    x
    for fi, (_, d) in enumerate(per_file)
    for i, x in enumerate(d)
    if (fi, i) not in in_window and x != GAP
]
if dwell:
    m = tail_med(dwell)
    print(f"\ndwell (outside windows): n={len(dwell)} median={m:.3f}ms ({fps(m):.2f} FPS) "
          f"mean={sum(dwell)/len(dwell):.3f}ms ({fps(sum(dwell)/len(dwell)):.2f} FPS)")

print(f"\nanimation windows (>{ANIM_MS:.0f} ms intervals, >= {MIN_RUN}-interval runs, within-file): {len(windows)}")
for j, w in enumerate(windows):
    xs = [per_file[fi][1][i] for fi, i in w]
    period_avg = sum(xs) / len(xs)
    tm = tail_med(xs, max(1, len(xs) // 2))
    labels = sorted({per_file[fi][0] for fi, _ in w})
    print(f"  window {j+1}: n={len(xs)} files={labels[0]}..{labels[-1]} "
          f"period-avg={period_avg:.2f}ms ({fps(period_avg):.2f} FPS) "
          f"tail-median={tm:.2f}ms ({fps(tm):.2f} FPS) min={min(xs):.1f} max={max(xs):.1f}")

print("\nbaselines: dwell 30.57/28.65 median; anim period-avg 8.83 FPS (r5), 7.34/11.46 (r6); anim tail-median 13.10 (r5), 11.46 (r6)")
