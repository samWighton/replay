# Dual-camera scheduling cost

One **turn** is one output tick for **both** cameras and **both** buses. This
measures CPU-only work in the production `Schedule`, `Switcher` and `Residency`
code with successful in-memory completions. It does not run a media session.

## Advancing a continuous feed

Once the elapsed source is known, the schedule can append one delivery
window. Storage checks the surviving source range, opening order and
capacity before appending. Expired entries are compacted when the
preallocated vector fills. Initially, active edits and the turn on which
the last clip expired rebuilt the full plan, since a merged window can
carry an earlier deadline. A 5,400-turn differential test checked
dispatch, eviction, occupancy and backlog with an offset, a hold and
failed writes and reads.

Standalone `rustc -O -C overflow-checks=yes` runs of the dual scheduling
test, adding a steady delay of 1,500 ticks, old/new/new/old. Medians
in µs per turn at 1,800 slots per camera, 4,096 measured turns:

| Delay | Full replacement | Append elapsed |
|---|---:|---:|
| 12 | 0.78 / 0.79 | 0.52 / 0.52 |
| 1,500 | 11.09 / 11.29 | 0.60 / 0.61 |
| 1,796 | 12.96 / 13.38 | 0.62 / 0.62 |

At 1,796 ticks there is little room before compaction; append p99
was 2.53–2.56 µs. The mixed 1,500-tick scenario still spent
roughly 82–85 µs on the median turn between edit bursts.

The mixed plan normally starts with a few clip windows followed
by an already ordered feed. Find the last inversion, sort the
short prefix in preallocated scratch and merge backwards from
the borrowed suffix before combining overlapping windows. Keep
the full sort if more than half the plan precedes the suffix.
Against the append implementation above, the same alternating
test reduced the mixed median between bursts from 84.45 / 83.74
to 40.16 / 40.47 µs. The 128 edit bursts per run fell from
253.68 / 250.75 to 98.09 / 98.99 µs median. This includes the
existing dual-bus selection and simulated completions.

The validation pass can also locate the final expired requirement
or non-increasing source. The rest of the plan contains only live,
distinct Grains. After merging, skip coalescing the part of this
ordered run that precedes every edit, keeping one boundary entry
for possible overlap. A differential test compares with a full
sort and coalescing at 147 combinations of length, expiry and edit
position, including multiple windows for one timestamp.

Two alternating comparisons at 1,500 ticks reduced mixed medians
from 40.81–41.89 to 32.23–32.54 µs between bursts and from
98.75–104.66 to 70.63–71.05 µs on edit bursts. The second new run
in each comparison showed higher tails: burst p99 reached 129–131
µs and even steady 1,796-tick turns roughly doubled in cost. The
steady append path was unchanged. Reversing the order gave burst
p99 of 87.46/78.09 µs with the change and 106.01/108.63 without.
The median improvement repeated in both orders; the tails varied.

Track the final opening-time inversion as well. If the borrowed
feed has ordered openings, binary search its untouched leading
portion for ready demand. Scan the remaining windows, since an
edit at a later source can be due now. Disk protection still covers
the full plan. Differential checks include the open demand set.

Across the same comparison and its reverse, mixed medians fell from
32.01–34.08 to 17.63–17.98 µs between bursts and 69.83–76.94 to
56.95–58.19 µs on edit bursts. The reversed runs measured p99
37.91/37.50 versus 22.86/21.48 µs between bursts.

The backwards merge writes the whole destination. Reuse initialised
scratch entries from the previous plan, copying just the edit prefix
and any growth before merging. The ordering test fills scratch with
unrelated timestamps at four lengths, including full capacity.

At 1,500 ticks the first comparison was noisy: mixed medians
17.98/17.72 → 16.26/18.13 µs and bursts 58.02/57.41 →
51.86/58.68 µs. Reversing the order gave 17.88/17.84 →
15.89/15.92 µs and 57.91/57.73 → 51.14/51.18 µs. Burst p99
reached 123.50 µs before and 104.60 µs after across the two
orders. This avoids a redundant copy of delivery metadata only.

Expiry can retain the opening order of the leading feed windows.
When expired entries there are consecutive from the start, advance
the start index and compact only the mixed tail. An interior hole
in the leading run still requires a full scan. The differential
test advances six more times through each subscription, comparing
both the surviving windows and the subset open for delivery.

The next alternating comparison and its reverse measured mixed
medians of 15.97–18.08 → 13.33–13.59 µs and burst medians of
51.17–58.49 → 48.22–49.27 µs. Burst p99 varied from 56.60–102.01
before and 54.08–71.09 µs after. The trials cover local scheduling
with immediate completions; disk latency remains unmeasured here.

On a rebuild, `Schedule` now fills the reserved feed suffix directly
from the source range. Each Grain has one deadline at source plus
delay and expires one tick later. The two edited timelines still
use the general clip calculation for their speed and position.
With 1,500 ticks of delay, mixed medians across both orders were
13.33–14.61 → 12.40–12.62 µs and bursts 48.58–55.63 → 45.26–45.75
µs. Burst p99 was 60.64–103.74 → 50.21–50.91 µs. Allocation tests
also passed with the preallocated plan.

## Advancing through independent insert windows

When a subscription preserves every delivery window separately,
normal expiry also removes the correct deadline. Storage records
that fact only on commit, so a failed paired edit cannot change it.
The schedule can append the elapsed Grain if the surviving sources
still cover the exact feed interval. Repeated windows count once
against disk space and separately against the delivery plan limit.
Coalescing, holes or an inconclusive coverage check force a rebuild.

At 1,500 ticks of delay the mixed median between bursts fell from
12.77/12.48 to 2.09/2.09 µs and burst medians from 46.50/45.50
to 34.52/34.55 µs. With an occupancy query on both cameras each
turn, across both comparison orders the medians fell from
12.97–13.22 to 2.46–2.55 µs and 45.66–46.51 to 34.51–34.89 µs.
The monitored p99 between bursts remained 11.37–11.57 µs.

A further 3,600-turn differential test compared replacement and
append through holds, independent repeat deliveries, failed reads,
expiry and wrap. A separate test completes a retired insert read
after the same original's later feed window opens. Only a fresh
read can serve the feed in that case.

## Committed coverage at the feed boundary

For an individual lower-bound lookup, subtract the timestamp distance
from the newest committed index. With distinct integer timestamps
this gives the earliest possible matching index. If its timestamp
is too early, binary search the remaining interval. This also works
when completions arrive out of order or an older mark survives wrap.

At 1,800 slots, 400,000 successful `contains` probes cycling across
the whole index averaged 27.13–27.83 → 5.03–5.04 ns for continuous
media and 27.04–27.38 → 5.60–5.65 ns with a 90,000-tick hole after
25 held originals. Restricting probes to those 25 old originals
cost 29.95–30.68 ns versus 25.93–26.38 ns before. Alternating
recorded and missing ticks also regressed, from 27.08–27.51 to
30.71–31.07 ns across all recorded slots.

In the dual scheduling test at delay 1,500, mixed medians between
edits fell from 2.09/2.03 to 1.82/1.83 µs (old/new/new/old).
Burst medians were 35.16/34.15 and 33.53/33.51 µs respectively.
The shortcut favours the normal contiguous recording case. Its
differential test checks every lower bound after reordered writes,
failures and eviction near both ends of the `u64` clock.

For the sorted committed slots below an exclusive feed end, the distance
from each timestamp to that end is at least the number of remaining
slots. Equality marks the uninterrupted suffix. Binary search this
transition after checking for an empty or fully contiguous prefix.
This needs no extra state on the write path.

Isolated `recorded_suffix` means, 100,000 cycling endpoints in a
1,800-slot store, `rustc -O -C overflow-checks=yes`, old/new/new/old:

| Failed writes | Reverse scan (ns) | Indexed (ns) |
|---|---:|---:|
| None | 698 / 694 | 29 / 29 |
| Every 701st | 279 / 278 | 51 / 51 |
| Every seventh | 42 / 41 | 54 / 54 |

The frequent-gap case regressed slightly. Each endpoint agreed with
the independent coverage iterator. In `window_cost` with monitoring
and 1,800 slots, median turn time at delay 50 fell from 10.65–11.16
to 9.43–9.46 µs. At delay 1,500 the ranges overlapped. No device I/O.

## Range queries from the controller

For continuous demand, occupancy now counts committed slots between
two binary searches. The same hold union used for admission splits
the overlap from the held-only count. Outstanding reads outside
both ranges remain protected. Eviction skips demand using the
committed index because a failed write can leave a hole. Sparse
plans, duplicate windows and a final `u64::MAX` timestamp keep the
linear scan. The shutdown audit compares both paths.

`window_cost` before/after/after/before on the same host, monitored
median turn times in µs:

| Slots | Delay | Before | After |
|---:|---:|---:|---:|
| 80 | 50 | 0.921 / 0.910 | 0.740 / 0.740 |
| 1,800 | 50 | 5.540 / 5.520 | 0.860 / 0.870 |
| 1,800 | 1,500 | 13.770 / 11.470 | 5.820 / 5.790 |

All six dispatch digests matched. Without monitoring the 1,800-slot
medians changed by at most 0.060 µs. One 80-slot unmonitored run
rose from 0.500 to 1.000 µs; the other stayed at 0.500. A separate
600-turn test compared every occupancy field against the same
subscription supplied in reverse order, including write failures,
pending captures, expiring holds and replacement.

The mixed case can use the same index when later delivery windows
repeat a source. For occupancy alone, prove the distinct ordered
prefix is continuous from its endpoints, then require steps of
zero or one through the edited tail, including the join. Count each
held source once. Keep the linear scan for holes, a longer mixed
tail or an unrepresentable exclusive end. Appending to a subscription
still requires distinct sources and ordered opening times.

Adding `black_box(s.storage.occupancy())` immediately before each
camera's `advance` in the dual scheduling measurement, 1,800 slots,
1,500 ticks of delay, both alternating orders:

| Median µs per mixed turn | Before | After |
|---|---:|---:|
| Between edit bursts | 21.15–21.81 | 12.98–13.05 |
| Edit burst | 54.27–55.19 | 46.09–46.15 |

Without the occupancy calls the between-burst medians overlapped
at 12.29–12.52 and 12.31–12.53 µs. One monitored run after the
change reached 80.59 µs p99 on edit bursts. These short runs
establish a median saving, not a worst-case bound.

## Intersecting recorded ranges

Synchronous availability queries can borrow the ordered committed
index until a response page has been computed. A contiguous run
needs only its endpoints. For a gap, double the search distance
and then bisect to find the first missing tick. For two cameras,
intersect the resulting runs, advancing whichever ends first.
No new fields or update work are required on capture.

This performs poorly with hundreds of short intervals. For example,
alternating timestamps on opposite cameras took 42.645 µs to
intersect directly. When a query covers more than 64 committed
cells, has at least 64 missing ticks between them and reaches a
17th interval, use the existing linear snapshot instead. A distant
protected mark alone does not trigger the fallback.

Release `coverage_cost` on one Ryzen 3700X thread, 1,800 cells
per camera, one-tick camera offset, median of 31 batches of 100
queries. Numbers include range consumption, exclude JSON and
device I/O, and all range digests matched.

| Consecutive ticks per run | One snapshot → adaptive (ns) | Intersection snapshot → adaptive (ns) |
|---|---:|---:|
| 1,800 | 2,186 → 115 | 4,865 → 227 |
| 900 | 2,180 → 165 | 4,933 → 333 |
| 50 | 2,229 → 1,189 | 5,285 → 2,514 |
| 4 | 2,530 → 2,731 | 6,158 → 6,547 |
| 1 | 3,477 → 3,654 | 5,297 → 5,446 |

The last two workloads still pay for the fragmentation check.

## Ordered delivery windows

The continuous feed supplies one unexpired window per timestamp in
increasing order. Validate the windows and check that ordering in
one pass. Such a plan can go directly into the preallocated scratch
buffer. Expired windows, repeated timestamps and edits out of source
order still take the sort and merge path. Both paths check capacity
and outstanding reads before committing.

On the same host, `window_cost` before/after/after/before matched
all six digests. At 1,800 slots and delay 1,500, median time per
turn fell from 15.790 / 15.911 to 13.210 / 13.270 µs without
monitoring and from 22.541 / 22.800 to 20.441 / 20.401 µs with
monitoring. At delay 50 with monitoring the medians overlapped.
Isolated replacement of 1,500 ordered requests without holds fell
from 5.833 / 5.796 to 2.503 / 2.482 µs. Two disjoint windows for
each of 50 timestamps cost more: 392 / 392 to 490 / 482 ns.
These are CPU measurements with immediate in-memory completions.

When opening times are also nondecreasing, dispatch and backlog
queries can binary-search the first future window. All requests,
including that future suffix, continue to reserve their disk slots.
The ordering hint is committed with the subscription, so a rejected
group edit cannot hide an earlier deadline on another Flow. Merged
and reordered plans still use a full scan.

With the same `window_cost` workloads and immediate completions,
the six digests matched in a second before/after/after/before trial.
At delay 1,500 the medians went from 13.261 / 13.280 to 6.750 /
6.800 µs per turn without monitoring, and 19.990 / 19.860 to
11.780 / 11.851 µs with monitoring. At delay 50 the monitored
1,800-slot medians overlapped (6.960 / 6.150 versus 6.750 / 6.750
µs). These measurements exclude physical I/O and media processing.

When all newly expired windows form a prefix, the store now
advances the start of the active slice. This avoids moving up to
1,499 live requirements just before the next subscription swap.
Only open windows need checking in ordered plans. A later expiry
hole or an unordered plan still uses in-place compaction. In-flight
reads retain ownership until their actual completion.

In another before/after/after/before comparison all six digests
matched. With 1,800 slots and delay 1,500, median turn time fell
from 6.700 / 6.680 to 5.410 / 5.460 µs without monitoring. With
monitoring the medians were 11.670 / 11.650 and 10.330 / 11.440 µs;
one new run reached 16.600 µs p95, above both earlier runs. There
is no consistent tail improvement in that comparison.

## Held ranges and eviction

Every hold protects a complete interval of already committed Grains.
When checking whether a new delivery plan fits, sort at most 16
range pairs on the stack and count the union once. Binary searches
find the plan entries in each newly covered interval. Subtract the
number of distinct demanded ticks there, including the case where
one tick has several future delivery windows. Demands outside the
recording still consume budget. Retired reads retain their own slots
until completion. The shutdown audit independently counts committed
slots to cross-check this calculation.

At eviction, encountering a hold allows the ordered slot index to
skip directly to its end. This works across physical ring wrap and
out-of-order completions because holds require every timestamp in
the interval. The next candidate is still checked for other holds,
delivery demands and outstanding I/O. The reported eviction remains
the oldest eligible timestamp.

On the Ryzen 3700X, release `window_cost` before/after/after/before
produced identical digests for all six cases. Median ns per turn:

| Slots / delay | Monitoring | Before | After |
|---|---|---:|---:|
| 80 / 50 | off | 1090 / 1100 | 820 / 850 |
| 1800 / 50 | off | 3580 / 3600 | 880 / 890 |
| 1800 / 50 | on | 8451 / 8590 | 5770 / 5950 |
| 1800 / 1500 | off | 18910 / 19300 | 15750 / 16211 |
| 1800 / 1500 | on | 25751 / 26381 | 23250 / 23221 |

The last case had noisy tails: p95 went from 26.101 / 26.571 µs to
38.701 / 26.060 µs. The median savings do not establish better
worst-case behaviour. An isolated 1,800-slot replacement of 50
demands with 16 overlapping 50-tick holds spaced 25 ticks apart
took 21.611 / 21.424 µs before and 0.500 / 0.497 µs after. In a
separate capture/completion loop with one 1,500-tick hold at the
oldest edge, skipping the hold reduced the median from 2,558 ns to
65 / 66 ns. With no holds both measured 83 ns. The eight-Flow
allocator test fills all 16 hold entries per Flow, replaces grouped
demands and wraps 128 times without heap activity after construction.

## Repeat locally

Use a quiet host and an already populated offline release build cache. The
app depends on `replay-mxl`; Cargo's `--offline` does **not** prevent a cold
native CMake build from fetching sources. Use a network-disabled environment
and a current cached native dependency. From the workspace root:

```sh
cargo test --offline --locked -j1 --release -p replay-app --test scheduling_cost --no-run
```

Use the exact executable path Cargo printed (replace `HASH` below). Wait for
other builds to finish. On Linux:

```sh
prlimit --cpu=25:25 target/release/deps/scheduling_cost-HASH --ignored --nocapture --test-threads=1
```

This runs one ignored test on one worker with a 25 CPU-second process limit.
It also checks a shared 20 s elapsed budget before each turn, including warmup,
and fails rather than reporting a shortened sample. No recording files, native
media calls, benchmark framework or timing-based pass threshold.

## Method

Each case starts fresh, fills both partitions, warms another 128 ticks (four
cycles), then records 4,096 consecutive turns without pacing. Each turn:

1. Apply the edit burst if due.
2. Prefetch up to `READS` requests per camera, completing each immediately.
3. Select programme and preview, passing results through `black_box` and
   requiring a frame on each bus once the delay has elapsed.
4. Advance both schedules, then capture and immediately complete one new
   source per camera. Capture lag is zero. Both partitions must finish full
   and internally consistent.

The first two cases vary capacity at fixed delay. The third uses the maximum
delay (`MAX_FRAMES - WRITES`), leaving no insert headroom. The fourth reserves
1,500 ticks for delay and issues a burst every 32 ticks: take, mark the last
24 frames on both cameras for 32 ticks, book two contiguous 12-frame programme
shots (A then B) starting three ticks ahead, insert the latest 12 A frames at
half speed on preview, and roll the programme cut two ticks later. All edits
must succeed. The burst row includes the whole turn; intervening turns still
service holds, inserts and the continuous delayed feeds.

`Instant` brackets each turn, including correctness checks on its hot path.
Sample collection, sorting, final consistency checks and printing are outside
the interval. Times are monotonic elapsed microseconds, **not** thread CPU
time. Percentiles use nearest rank (`ceil(p × n)`, one-based), no trimming.

## Example: 21 December 2026, Sydney

One run, scheduler and residency sources as at `09057f5`, Linux x86-64,
Ryzen 7 3700X, rustc 1.98.1, workspace release profile with overflow checks.
The test finished in 2.16 s. All timing columns are µs per dual-camera turn.

| Frames/camera | Delay | Turn | n | Mean | p50 | p95 | p99 | Max |
|---:|---:|:---|---:|---:|---:|---:|---:|---:|
| 300 | 12 | Feed | 4096 | 7.53 | 7.45 | 7.87 | 11.34 | 23.08 |
| 1800 | 12 | Feed | 4096 | 39.45 | 39.41 | 41.99 | 45.84 | 65.21 |
| 1800 | 1796 | Feed | 4096 | 165.00 | 163.57 | 185.02 | 195.22 | 270.55 |
| 1800 | 1500 | Between bursts | 3968 | 228.10 | 238.64 | 273.34 | 279.73 | 597.95 |
| 1800 | 1500 | Edit burst | 128 | 385.27 | 383.34 | 403.13 | 408.76 | 419.04 |

At 50 Hz the maximum-delay feed p99 used about 1% of a 20 ms tick; the
burst p99 used about 2%. With only 128 bursts that p99 is the second-largest
observation. The largest observation overall was **between** bursts. Host
preemption, CPU frequency, cache warmth and timer overhead affect these
numbers. Neither maxima nor percentiles bound future latency.

This excludes media copies, actual storage, asynchronous completion and
backpressure, control parsing, status, telemetry, waits and repeated driver
passes per tick. It cannot establish end-to-end deadline compliance. To
investigate scaling, time prefetch, advance/replanning and capture separately
before changing residency scans or plan construction. Add a matched 1,500-tick
feed-only control and vary burst size to separate insert playback from edit
admission. Check real publication deadlines independently on deployment hardware.

## Repeat: 23 December 2026, Sydney

At `b3f685b` on the same Ryzen model, the 1,500-tick (30 s) mixed case
measured 296.35 µs p99 between bursts and 451.91 µs p99 during edit bursts.
The worst observation was 828.81 µs between bursts. The maximum-delay feed
without edits measured 200.42 µs p99. This run took 2.29 s. The edit burst
p99 was 2.26% of one 20 ms period. These are **scheduling** costs, not
the time left for the picture processor: I/O, publication and IPC are absent.

### Source-ordered storage index, 23 December

The residency table now keeps a sorted list of committed slot numbers:
two bytes per disk slot, at most 3,600 bytes per Flow, reserved at setup.
There is no duplicate timestamp or media payload. A write reservation
removes the evicted slot immediately. Only successful write completion
inserts the replacement, in source order even when completions reorder.
An outstanding read stays indexed but cannot be evicted or dispatched
again. Dispatch walks the active windows and looks up eligible sources
instead of searching the plan once per recorded cell. Occupancy walks
the two ordered lists together.

Same scheduling test as above, using the previous cached release binary
then the indexed build. Times in **µs per dual-camera turn**:

| Slots | Delay | Work | Before p50 / p99 | Indexed p50 / p99 |
| ---: | ---: | --- | ---: | ---: |
| 300 | 12 | Feed | 8.12 / 11.66 | 0.92 / 1.15 |
| 1,800 | 12 | Feed | 44.02 / 54.80 | 1.01 / 1.24 |
| 1,800 | 1,796 | Feed | 182.77 / 215.34 | 42.47 / 49.01 |
| 1,800 | 1,500 | Between bursts | 257.38 / 311.21 | 86.24 / 92.92 |
| 1,800 | 1,500 | Edit burst | 400.38 / 443.96 | 269.70 / 286.15 |

Separate one-Flow check:

```sh
cargo run --offline --locked --release -p replay-residency --example window_cost
cargo run --offline --locked --release -p replay-residency --example coverage_cost
```

This fills the ring, holds ten earlier pictures across wrap for 2,000
ticks, and measures 3,000 turns with 12 write and 12 read buffers, six
read ticks, immediate completions and an optional set of coverage queries.
In a direct `rustc -O` comparison with the pre-index `c93da5e` source,
all six dispatch/eviction digests matched. At 1,800 slots and delay 1,500
with queries, two baseline medians were 116.2 and 113.4 µs versus 25.6
and 26.1 µs indexed. This saves coordinator work; it cannot reduce an
outstanding NVMe transfer's service time. The serial allocation check
also passed. A separate test compares 1,200 reversed write completions,
including failures, with an independent ordered set while holds and a
cancelled read pin old pictures.
