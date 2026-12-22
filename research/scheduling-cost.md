# Dual-camera scheduling cost

One **turn** is one output tick for **both** cameras and **both** buses. This
measures CPU-only work in the production `Schedule`, `Switcher` and `Residency`
code with successful in-memory completions. It does not run a media session.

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
