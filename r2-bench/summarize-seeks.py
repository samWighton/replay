"""Summarize the paired samples from `r2-bench --seek` (no dependencies)."""

import json
import math
import statistics
import sys
from collections import defaultdict

groups = defaultdict(list)
with open(sys.argv[1]) as samples:
    for line in samples:
        row = json.loads(line)
        groups[row["frames_per_object"], row["strategy"]].append(row)

print("frames  method   n  first frame ms     playout ms       stalled   mean MB")
print("                     p50     p95      p50     p95")
for (layout, strategy), rows in sorted(groups.items()):
    stats = []
    for metric in ["first_frame_ms", "playout_ms"]:
        values = sorted(row[metric] for row in rows)
        stats.extend([statistics.median(values), values[math.ceil(0.95 * len(values)) - 1]])
    timing = " ".join(f"{value:7.0f}" for value in stats)
    stalls = sum(row["late_frames"] > 0 for row in rows)
    mean_mb = statistics.mean(row["bytes"] for row in rows) / 1_000_000
    print(f"{layout:6}  {strategy:5} {len(rows):3} {timing}     {stalls:3}/{len(rows):<3}   {mean_mb:6.1f}")
