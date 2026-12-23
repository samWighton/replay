# Is there enough compute to recover lost lead?

### Camera return versus HQ processing delay

On a local recorder with two external 50 Hz rehearsal sources, HQ offset
50, B delivered in groups of four, capture lag 54 and replay delay 100,
we checked 70 replies per window over a persistent local bridge. These
are desktop estimates from source boundary to JPEG decode, then to just
before the next reply, **not** sensor-to-screen measurements. No real
SSH encryption, WAN, GPU display or camera acquisition was in this test.

| Dedicated proxy request | p95 age at decode | p95 age before next reply | Unsampled ticks |
| --- | ---: | ---: | ---: |
| One tick back, aligned | 36.56 ms | 56.55 ms | 1 |
| Current, aligned | 16.11 ms | 35.42 ms | 0 |
| Current, fixed | 25.62 ms | 45.69 ms | 1 |
| Current, aligned | 18.70 ms | 38.84 ms | 1 |

All 280 pairs decoded, zero repeats, 748/748 recorded HQ pictures and
no recorder output faults. The producer prepared these proxies **before**
their boundary. With a physical source only available on the boundary,
4 ms may be too early. Compare the [eight-input test](eight-camera.md)
before choosing [current sampling](../docs/remote-desk.md#use-paired-mxl-camera-flows).

To isolate producer timing, a second test used synthetic recorder status,
real MXL proxy writers, the local native bridge and desk decoder. A
published at the boundary; B published 8 or 16 ms later. With a 4 ms
aligned request and B at +8 ms, immediate current sampling decoded
only **1/80** B pictures. Waiting for the exact pair until +12 ms
decoded **80/80** with p95 estimated decode / held age 14.03 / 34.05 ms,
versus 30.24 / 50.48 ms one tick back. With B at +16 ms the bounded
wait decoded only **1/80**; one tick back still decoded 80/80. Request
phase is a target, so an occasional late request can succeed even when
the producer consistently exceeds the wait budget. Never choose the
lowest age without checking how many pictures contributed.

The paired `replay inputs --current-wait` preflight isolates that decision
without requiring a recorder or a desk connection. With synthetic local
MXL pictures and publication of B at +8 ms, all 100 current pairs were
available (peak completion 8.175 ms). With B at +16 ms **none** of the
100 B pictures were available to the current check (peak pass 12.608 ms).
The very same 200 B indices were all available one tick back. Both HQ
inputs passed at lag three, with no probe overruns. These are direct
reads, before encoding or transport; +12 ms is a shared wait cutoff,
not a guaranteed finish.

### Compute reference

23 December 2026 · Ryzen 7 3700X, Linux x86-64, release defaults, processing
code at `b3f685b`. The single-worker reference grade cannot sustain even one
50 Hz programme here. Eight workers achieved about **1.67×** on these stills,
not the **2×** idealisation in the [rehearsal](../docs/delayed-production.md).

```sh
cargo build --offline --locked --release -p replay-processing --example frame_cost
prlimit --cpu=60:60 target/release/examples/frame_cost look.clf < input.v210
```

One packed 1080p50 picture in memory, three warmups then 40 unpaced
wall-clock samples per case. Each multi-worker case splits one frame into
horizontal bands on persistent threads, includes dispatch and joining the
results, and checks the final 5,529,600 bytes against the serial reference.
No frame-level parallelism. No CPU pinning. No input read, CLF load, thread
creation, output comparison, JPEG coding, storage, MXL, or network in the
measurements. The proxy case produces 320×180 BGRA. Percentiles are nearest
rank; fps is 1,000 / mean milliseconds.

| Fixture | Operation | Mean ms | p50 | p95 | Max | >20 ms | fps |
|---|---|---:|---:|---:|---:|---:|---:|
| Warm frame 510 | Proxy | 2.312 | 2.323 | 2.345 | 2.396 | 0 | 432.45 |
| Correction 33³ | Serial | 62.859 | 62.663 | 63.354 | 65.273 | 40 | 15.91 |
| Correction 33³ | 4 workers | 17.378 | 16.872 | 20.369 | 22.981 | 3 | 57.55 |
| Correction 33³ | 8 workers | 11.896 | 11.905 | 12.003 | 12.505 | 0 | 84.06 |
| Original frame 510 | Proxy | 2.353 | 2.342 | 2.433 | 2.509 | 0 | 425.01 |
| Highlights 65³ | Serial | 63.795 | 63.552 | 64.607 | 65.888 | 40 | 15.68 |
| Highlights 65³ | 4 workers | 17.146 | 17.086 | 17.220 | 19.327 | 0 | 58.32 |
| Highlights 65³ | 8 workers | 11.999 | 11.786 | 13.165 | 15.372 | 0 | 83.34 |

Both inputs are from basketball rehearsal media. ProcessList UUIDs:
`2f3d2168-0b67-48c7-822d-61c237d6d4ac` and
`274c4888-347c-4d2b-b8ba-d81d1621d0ac`, respectively. Different inputs and
looks: this does not isolate the cost of changing cube size.

At 84 fps, replacing 12 lost frames while sending 50 fps takes at least
353 ms on average (12 / 34). At 57.55 fps it takes 1.59 s. A 10 s delay
only helps if the frames have already arrived and the decision remains valid.
At 400 pictures/s for eight cameras the slower measured proxy mean alone
consumes about 94% of one core, before encoding or transport. Budget proxy
generation separately and avoid grading every ISO speculatively. Do not
add isolated test rates as if all eight cores were available twice.

These short, warm, repeated stills cannot establish sustained capacity,
latency tails, multi-camera performance or a safe admission threshold.

## Proxy follow-up

`target/release/examples/frame_cost --proxy < input.v210` isolates the
thumbnail step. Compare the full-row float unpacker with direct integer
accumulation over four packed words per proxy column, same release settings
and 40 samples. Original frame: **2.324 → 1.660 ms** mean, **2.343 → 1.680**
ms p95. Warm frame, reverse run order: **2.277 → 1.623 ms** mean,
**2.283 → 1.639** ms p95. About 29% less elapsed time for this step; the
400-picture/s arithmetic now corresponds to ~66% of one core. This excludes
JPEG and SSH. The new path is used by the picture bridge. A separate
full-picture test checks every BGRA byte against the old unpack-and-average
method with nonzero padding and varying luma and chroma codes.

Using the same exact half-code rounding as the HQ packer reduced
thumbnail BGRA mean time from **1.630 to 1.442 ms** on the scaled wide
fixture and **1.636 to 1.467 ms** on isolation (reverse order, 40 samples
per case). `--proxy` now also measures direct RGB for the JPEG bridge:
1.530 and 1.533 ms respectively after the change, excluding encoding.
Two other accumulation layouts were slower here: summing three complete
word planes before unpacking took about 2.9 ms and combining Cb/Cr into
halfwords took about 1.6 ms for BGRA. Keep the compact per-column sums.

With release overflow checks enabled, explicitly using `wrapping_add`
on the three bounded accumulators removed another cost. The input block
has six rows with six ten-bit luma samples and three of each chroma
component per row. The largest sum is 36,828, so no `u32` wrap is
possible. The noisy-padding reference test checks every BGRA output,
RGB order, packed v210 codes and trailing padding. No global compiler
flags or safety policies changed.

`--proxy` also measures `small_frame` (1080p v210 to 320×180 v210)
and `small_rgb` (small v210 to RGB). Mean of two 40-run medians per
case, reversing the executable order:

| ms/picture | Wide before → after | Isolation before → after |
| --- | ---: | ---: |
| BGRA thumbnail | 1.448 → 0.976 | 1.437 → 0.976 |
| RGB thumbnail | 1.453 → 0.976 | 1.438 → 0.976 |
| Small v210 | 1.121 → 0.656 | 1.113 → 0.654 |
| Small v210 to RGB | 0.534 → 0.530 | 0.531 → 0.531 |

The last stage does not use the accumulator. Changing the half-code
rounding through a signed intermediate gave little further benefit and
was discarded.

### Saturating display conversion

For the eight-bit desk image, convert twice the display code to a
saturating unsigned 16-bit integer, round the half-code upwards with
integer ceiling division and cap the result at 255. Negative values
become zero. This keeps values immediately below a half-code on the
correct side without adding 0.5 in floating point. The HQ grade and
the small v210 picture do not use this display conversion.

Alternating the two binaries in both orders (four calls each, 40
pictures per call), median of call medians for small v210 → RGB fell
from 0.533 to 0.380 ms wide and 0.531 to 0.382 ms isolation. Direct
full-size → RGB thumbnails went from 0.820 to 0.778 ms wide and
0.818 to 0.778 ms isolation. These are local conversions excluding
JPEG, MXL and transport. Compare against floating-point rounding on
each decoded channel, including the chroma shared by each pixel pair.

Separating chroma-pair conversion from byte quantisation saves another
21% on the 320×180 v210 → RGB path. Write one row of 320 RGB float
triples (3,840 bytes of stack scratch), then quantise the 960 channels
in order. Mean of four call medians per binary, each measuring 40
pictures in alternating orders: **0.381 → 0.301 ms** wide and
**0.381 → 0.300 ms** isolation. The same independent noisy-padding
and per-channel rounding checks passed. The small v210 generation
medians stayed within 0.004 ms. This measures local display conversion,
not end-to-end JPEG latency.

A 16 KiB pair of tables indexed by ten-bit Cb and Cr preserved
the matrix results bit for bit at luma 0 and 940 across all
1,048,576 chroma combinations. Each entry stored the red or blue
offset and its weighted contribution to green. Full noisy-padding
checks passed. Repeating the alternating test above, `small_rgb`
went from 0.303 to 0.308 ms wide and 0.299 to 0.309 ms isolation.
The arithmetic implementation stays in use.

Converting doubled display codes to signed 32-bit integers,
clamping to 0–510 and then rounding with an integer shift passed
the half-code checks. It raised the median of four call medians
for `small_rgb` from 0.304 to 0.344 ms wide and 0.299 to 0.344 ms
isolation. Direct RGB thumbnails also took about 8% longer. Keep
the unsigned 16-bit conversion.

Separating the two luma positions into six contiguous colour planes
before quantisation also passed but slowed `small_rgb` by 17% on
both pictures (0.298/0.300 to 0.350/0.350 ms).

### Accumulate vertically before separating luma and chroma

For each six-pixel group take the same four words from six successive
lines. Each ten-bit position totals at most 6,138. Shift the top sample
down four bits after masking off padding and keep the bottom sample in
place, so the two sums occupy independent 16-bit halves. The middle
sample sums separately. Only separate Y′, Cb and Cr after all six lines.
Combining two outer-word sums before splitting still fits (12,276 per
half). This keeps the accumulators local to one column, unlike the
earlier full-plane experiment. Full-scale, isolated chroma and noisy
padding tests check the integer totals and packed outputs.

Four 40-sample median measurements per executable per fixture, in
old/new/new/old then reversed order. Median of medians, ms/picture:

| Stage | Wide before → after | Isolation before → after |
| --- | ---: | ---: |
| BGRA thumbnail | 0.979 → 0.819 | 0.971 → 0.817 |
| RGB thumbnail | 0.983 → 0.821 | 0.967 → 0.820 |
| Small v210 | 0.657 → 0.494 | 0.646 → 0.491 |
| Small v210 to RGB (unchanged) | 0.533 → 0.534 | 0.528 → 0.534 |

This saved about one quarter of the local downsampling time on both
fixtures. The measurements exclude MXL copies, scheduling and encoding.

### Keep packed fields in place for three rows

A later version avoids moving the high field of every word. After
masking padding, three rows total at most 3,069, which fits the top
12 bits. Sum two such groups separately and combine after extraction.
The middle field can stay shifted left by ten across all six rows.
The same alternating comparison against the previous accumulator,
with the newer display rounding in both binaries, gave:

| Stage | Wide before → after (ms) | Isolation before → after (ms) |
| --- | ---: | ---: |
| BGRA thumbnail | 0.768 → 0.704 | 0.773 → 0.706 |
| RGB thumbnail | 0.777 → 0.711 | 0.781 → 0.708 |
| Small v210 | 0.489 → 0.420 | 0.493 → 0.420 |
| Small v210 to RGB (unchanged) | 0.380 → 0.384 | 0.382 → 0.384 |

This saves about 14% of isolated small-picture creation time. It
does not measure whether an exact proxy read met its deadline.

One subsequent experiment accumulated contiguous words across eight
groups before reducing channels. Despite avoiding strided loads in
the inner loop, the extra intermediate arrays lost time. Mean of
four alternating run medians, wide small v210 0.423 → 0.499 ms,
isolation 0.423 → 0.501 ms. Reducing to two groups still cost
0.421 → 0.439 and 0.427 → 0.439 ms. Both passed full-scale and
noisy-padding checks; neither tiled implementation was retained.

Instead load the four little-endian words in pairs. Within each u64,
the two independent 32-bit halves hold the same masked partial sums.
The high ten-bit field in either half still only accumulates three
rows before extraction. No unsafe or architecture-specific operations
are required. Full-scale, isolated chroma and randomized packed-image
comparisons passed. Four alternating 40-picture call medians per binary,
averaged (ms):

| Conversion | Wide before → after | Isolation before → after |
| --- | ---: | ---: |
| BGRA thumbnail | 0.704 → 0.608 | 0.700 → 0.605 |
| RGB thumbnail | 0.675 → 0.583 | 0.672 → 0.578 |
| Small v210 | 0.421 → 0.327 | 0.418 → 0.325 |
| Small v210 to RGB (unchanged) | 0.301 → 0.303 | 0.301 → 0.299 |

Shifting the high field down one bit within each 32-bit half
allowed all six rows to use the same accumulator. The extra
mask and shift per pair cost more than the final split. Small
v210 rose from 0.326 to 0.410 ms wide and 0.324 to 0.412 ms
isolation (median of four alternating call medians). The paired
three-row sums remain faster.

For small v210, each final luma or shared chroma code represents
36 samples. The largest numerator, including half-up rounding,
is 36 × 1,023 + 18 = 36,846. Store the totals in a `u16` row,
quantise its contiguous active portion and widen for packing.
The padded words stay zero. The existing full-picture comparison
checks all active codes against floating-point averages, the top
two padding bits of every word and the unused codes at line end.

Median of four alternating 40-picture call medians per binary,
two runs (ms): wide 0.3225 → 0.2960 and 0.3275 → 0.2985;
isolation 0.3235 → 0.2965 and 0.3270 → 0.2990. This saves
8–9% on the conversion alone. Keeping 32-bit totals with a separate
quantisation loop saved 3–4%. Regrouping the earlier partial sums
had no consistent benefit.

Moving the division by 1,023 from RGB conversion to the contiguous
display quantisation loop preserved the rounding tests but cost time.
Across four alternating 40-frame medians, small v210 to RGB went
from 0.302 to 0.341 ms wide and 0.302 to 0.339 ms isolation.
Full-frame RGB thumbnails went from 0.580 to 0.611 and 0.580 to
0.609 ms respectively. Keep normalisation with colour conversion.

## Picture bridge: pair latency

```sh
REPLAY_PROXY_FRAME=input.v210 cargo test --offline --locked --release -p replay-app --features bridge --bin replay proxy_pair_cost -- --ignored --nocapture --test-threads=1
```

Two independent buffers containing the same original frame 510, one warm
pair then 100 pairs. Includes thumbnail conversion to RGB, JPEG at quality
78 and returning both buffers. Excludes MXL copy, control, SSH, desk decode
and display. Both buses must return the same nonempty JPEG throughout.

| Two returns | Mean ms | p50 | p95 | p99 | Max |
|---|---:|---:|---:|---:|---:|
| Serial, reusable RGB scratch | 6.441 | 6.402 | 6.611 | 6.631 | 6.632 |
| Concurrent, one persistent helper | 3.298 | 3.284 | 3.320 | 3.405 | 4.811 |

About 49% lower mean **pair latency**, not half the CPU work. Direct RGB
conversion alone made little difference in a separate run (6.84 vs 6.92 ms)
but avoids expanding then compacting a 230,400-byte BGRA intermediate per
bus. The helper exchanges ownership of the existing copied Preview buffer
using zero-capacity channels. No speculative reads or additional frames
in flight. At the current 40 ms request interval, 13,512 bytes per JPEG
would be 5.40 Mbit/s for both pictures before report and protocol bytes.
Content changes that figure. A 40 ms request interval is not a 40 ms
glass-to-glass latency guarantee.

### Development desk receive path

Use [`--measure-remote HOST SESSION 50`](../docs/remote-desk.md) to time
the picture request through decode. In this Linux test the SSH executable
was replaced by a local exec adapter launching the actual release bridge.
The recorder used its generated dual 1080p50 inputs, a 64-slot anonymous
NVMe ring and 12 ticks of delay. The development desk ran headlessly.
Each run used a separate session; setup is excluded from percentiles.

| Desk profile | Median ms | p95 ms | Peak ms | Longest arrival gap ms |
|---|---:|---:|---:|---:|
| Development, previous | 37.03 | 38.38 | 40.21 | 42.64 |
| Development, `image` + `zune-jpeg` opt-level 2 | 20.87 | 21.81 | 22.03 | 44.87 |
| Same, direct YCbCr JPEG → BGRA | 12.32 | 13.03 | 15.17 | 42.97 |

The direct path asks the same JPEG library for GPUI byte order instead
of decoding to RGB, expanding to RGBA and swapping red/blue in a separate
pass. A full-picture regression checks each channel against the old path.
All 50 pairs decoded in each run. Recorder status after each sample window
showed zero capture gaps, misses or late outputs. The desk still requests
at 40 ms intervals. This comparison measures development build overhead,
not a change in release performance, SSH latency or presentation delay.

### How old is the return between updates?

Four consecutive 50-pair windows on one local run, same adapter and
development desk, 80 disk slots, 12 writes per camera, six feed ticks,
12 ticks of delay. Each window excluded one setup request. The last two
columns are **estimated upper bounds** from the scheduled output boundary
using [bridge and desk timestamps](../docs/remote-desk.md), not camera age.

| Request interval | Request p95 | At decode p95 | Before next reply p95 |
|---|---:|---:|---:|
| 40 ms | 15.73 ms | 23.34 ms | 63.32 ms |
| 20 ms | 14.76 ms | 24.00 ms | 44.00 ms |
| 20 ms | 13.22 ms | 27.15 ms | 47.15 ms |
| 40 ms | 14.58 ms | 26.87 ms | 66.85 ms |

All 200 pairs decoded. No repeated ticks within windows, capture gaps,
misses or late outputs. The shorter interval mainly reduced how long a
picture was held. It doubles requests, so test with the actual footage,
transport and display before enabling `--50fps` on a live desk.

For a separate deterministic basketball proxy fixture, ten framed replies
totalled 295,947 bytes at either cadence: 5.92 Mbit/s at 25 Hz or
11.84 Mbit/s at 50 Hz before transport overhead. This is a payload
comparison, not a sustained network test or an eight-camera projection.

### Read a paired MXL Flow instead of repeatedly reducing the HQ picture

`practice paired` publishes two 320×180 progressive 50 Hz v210 Flows
alongside their full-size partners. The pinned SDK rounds a line to
48-pixel groups, so the proxy takes 896 × 180 = 161,280 bytes per
Grain versus 5,529,600 bytes. At 50 Hz this is 8.064 MB/s per camera
in shared memory. Each proxy luma sample averages 6×6 input positions
in code space. Each chroma pair averages 6×6 input chroma positions.
Rounding to 10 bits and sharing chroma across adjacent luma samples
means the resulting JPEG need not match one made directly from HQ.

On this Linux host, two persistent native JPEG bridges sampled the
same two-camera rehearsal while an 80-slot recorder captured both
production Flows. Alternated request order over 100 periods. All 100
comparisons had matching Grain indices and both JPEGs on both paths.

| Reader | Median service | p95 | Peak |
|---|---:|---:|---:|
| 1080p inputs | 6.127 ms | 8.012 ms | 9.834 ms |
| 180p proxies | 2.198 ms | 3.032 ms | 3.559 ms |

Service includes the recorder status request, MXL copies, conversion
and JPEG encoding. It excludes producer work and desk transport.
The producer prepares both sizes before the boundary from looped
rehearsal footage. Three additional local desk checks decoded both
angles with estimated upper ages of 28.8–30.8 ms. Reversed proxy IDs
and production IDs in place of proxies were refused. The recorder
confirmed 280/280 pictures with no gaps, bus misses or late outputs.
This short run tests the local read path, not independent WAN links.

With `practice paired … --hq-lag 5`, the producer held back HQ by
100 ms and the recorder sampled it at 120 ms. At 100 matching early
indices, direct HQ thumbnail requests returned **zero** complete
camera pairs; the dedicated proxy Flows returned **100**. The recorder
subsequently confirmed 274/274 captures without gaps, misses or late
outputs. An early reader seeing no HQ is not evidence of a recording
gap. The proxy bridge median in this trial was 4.599 ms, p95 4.912 ms.

Separate `verify-pairs` runs at 0, 5 and 8 ticks of producer delay each
verified 150 pictures per angle, including a loop boundary: 900/900
matched the regenerated proxy bytes. No verification pass crossed a
tick. Deliberately testing the five-tick producer with zero allowance
failed all 24 HQ reads while all 24 proxy reads succeeded.

### Separate the publication offset from MXL history

With a second decoder per angle, the local producer can now publish
HQ seconds later without queuing seconds of full-size frames. The
recorder checks the configured offset against both Flow declarations
and requires the remaining sampling slack to fit both histories.
This is a fixed clocked handoff, not a jitter buffer.

- **One-second offset, real recorder:** 50 ticks to HQ publication,
  51 to sampling and 70 to output. Both ten-slot MXL histories were
  sufficient. All 288 attempted captures recorded, 108 evictions,
  zero gaps, bus misses, late outputs or dropped events. The early
  reader obtained 100/100 proxy pairs and no complete HQ pair at the
  same 100 indices. Proxy bridge median/p95 were 1.806/2.091 ms.
- **Nine-second offset, independent verifier:** the first serial
  decode run missed both HQ angles at picture 4. Moving each decoder
  to a bounded four-buffer worker yielded 300/300 matches, but the
  verifier crossed 26 deadlines. This failed the timing check.
  After adding wake and work timing and skipping idle probes, a
  further run passed 300/300 with a 9.988 ms peak finish offset.
  The previous overruns remain unexplained. This test used no disk
  recorder. All 300 proxies were sampled before HQ availability.

An offset of 450 ticks and ten-slot histories admitted recorder lags
451–459. Omitting the offset, sampling at the offset or using the
entire ten-tick history as slack were all refused.

At **29 seconds** (1,450 ticks), the independent verifier sampled
150 simultaneous proxy pairs, then retrieved the matching HQ Grains.
All 300 comparisons passed, with no early HQ or deadline overruns.
Peak wake offset was 0.153 ms and peak verification finish 8.737 ms.
This measured two three-second windows separated by the configured
offset, not 29 seconds of continuous verification or disk capture.
The two ten-slot histories admitted recorder lags 1,451–1,459. At
1,451 ticks a 30-second programme leaves 980 ms after capture sampling.

### Fixed-offset recorder trial

With those timings, the Linux recorder reserved only the 50 published
feed pictures per angle, plus 12 write slots and 18 discretionary slots.
The dual recording file was 884,736,000 bytes. This moves the 29-second
wait upstream: the rehearsal producer decoded the original loop again
on schedule. It does not eliminate the need to retain live originals
or reduce the sustained raw bandwidth once capture starts.

Over 1,642 ticks (142 after feed startup), both inputs recorded 191/191
pictures, with 222 evictions total and no reported capture gaps, bus
misses, late outputs or dropped events. Both buses' latest source ticks
matched their output tick minus 1,500. A shared mark on pictures 15–24
survived ring wrap, leaving eight extra slots on each camera. Of 100
matching early indices, dedicated proxies delivered 100 complete pairs
and the production Flows delivered none, as scheduled. Proxy bridge
service took 1.826 ms median, 2.100 ms p95. This short local trial
checked scheduling and capture counters, not sustained continuity,
network jitter or byte-exact bus output.

### Bounded arrival variation

`practice paired … --hq-lag 50 --burst-b 4` grouped B's production
pictures into ordered bursts while A and both proxies kept their
normal cadence. Sampling at source + 51 verified 60/60 A but only
23/60 B. Sampling at +54 verified 150/150 on both, including across
the loop boundary. Neither pass missed any proxy. A separate six-picture
burst at zero nominal offset verified 10/60 B with one tick of slack
and 150/150 with six. These are observations, not a formula: producer
and verifier can race at an exact release boundary.

With four-picture bursts, the actual recorder at +54 and a two-second
output delay recorded 190/190 per angle over 244 ticks with no reported
gaps, misses, late outputs or dropped events. All 100 early proxy
pairs were available. The additional three ticks of sampling slack cost
60 ms of downstream time. This was a local, ordered burst rehearsal;
neither reordering nor transport loss was simulated.

The read-only `replay inputs … --sample 100` preflight on a fresh
four-picture burst producer showed why checking history alone is
insufficient. All three lags passed format and history checks. A was
available in every pass. The windows were consecutive, not identical.

| Capture lag | B unavailable at sample | Of those, seen next tick | Peak probe finish |
|---:|---:|---:|---:|
| 51 | 75/100 | 25 | 5.625 ms |
| 53 | 25/100 | 25 | 5.713 ms |
| 54 | 0/100 | 0 | 4.091 ms |

There were no probe overruns. Unlike `verify-pairs`, the input check
does not regenerate proxy references before sampling B. Different
sampling phases can change the observed count at a contested boundary.

### Live colour processing with bounded catch-up

This path uses actual MXL input, full-frame relay and graded publication.
The Linux rehearsal producer runs both angles and their proxies; only B
is graded. B releases four HQ pictures together at nominal offset 50.
The CLF function samples at +54 and the separate `inputs --sample`
receiver at +58. The remaining 80 ms must cover any late start,
processing and publication. No recording or disk reads are involved.

| LUT33 execution | Published pairs / observed ticks | Skipped | Receiver check |
|---|---:|---:|---|
| Serial | 45/164 | 119 | failed |
| Eight bands, latest only | 160/163 | 3 | missed one pair of 150 |
| Eight bands, recover up to three ticks | 162/162 | 0 | 150/150 |
| Same, longer window | 1,510/1,510 | 0 | 1,500/1,500 |

The longer run started 224 turns at least a period behind, at most two
periods. Latest completed pair was 57.301 ms after its nominal input
sample. The receiver's slowest pass finished 10.713 ms into its 20 ms
period. The downstream check copied exact indices, not pixel references.
Separate tests compare nonuniform seven-band output with every byte of
the serial transform and inject a row failure between two good pictures.
See [processing](../docs/processing.md) for arguments. These are local
rehearsal measurements of one transform, not a continuous service bound.

Publishing the completed scanline groups directly into a single MXL
Grain eliminates a 5,529,600-byte assembly buffer and one full-frame
copy per publication (276.48 MB/s of copied payload at 50 Hz).
In another 30-second window, the processor published 1,512/1,512
pairs and the receiver sampled 1,500/1,500 with no overruns. Late
starts fell from 224 to 36 in these two runs, with a peak of two
periods and a worst pair finish of 55.217 ms. The removed copy is
deterministic; the observed change in late starts is not a guaranteed
speedup. A separate MXL readback test compared both seven-band
publications to the serial grade and rejected incomplete and misaligned
scanline groups before opening a Grain.

Two further 30-second windows compared dispatching the eight bands
after the relay copy versus letting them work during that copy. Both
published 1,513 pairs and passed 1,500 downstream samples. With the
relay first, 17 turns took ≥20 ms but 30 finished ≥20 ms after the
scheduled sample, 12 ≥40 ms and three ≥60 ms. With overlap the counts
were three, ten, zero and zero respectively. Worst finish was 61.580
versus 37.950 ms, both **before** the downstream observation window
started. Include startup when sizing headroom. These are two local
observations, not controlled estimates of tail probability.

### Balance rows without another frame buffer

Instead of reserving 135 rows for each of eight workers, let idle
workers claim groups of eight or nine rows. All 128 groups together
still hold one picture. The coordinator can still relay the original
while grading; MXL commits the ordered groups once all workers succeed.
See [reproduction](../docs/processing.md) (`frame_cost --bands` takes
the CLF path before the option). Timings are milliseconds for the
in-memory grade, 40 timed pictures per setting after checking all eight
fixture pictures byte for byte against serial output.

| Workers : bands | Wide cast 33³ mean / p95 | Isolation highlights 65³ mean / p95 |
| --- | ---: | ---: |
| 8:8 fixed | 9.996 / 10.529 | 9.772 / 10.038 |
| 8:32 | 9.405 / 9.465 | 9.353 / 9.469 |
| 8:64 | 9.273 / 9.975 | 9.073 / 9.790 |
| 8:128 | 9.458 / 9.697 | 8.010 / 8.374 |
| 8:8 fixed again | 10.130 / 10.389 | 10.434 / 10.476 |

Repeated the live MXL test at input +54 and receiver +58 with
`--catch-up 3`, alternating the order of fixed and dynamic assignment.
Each trial used one camera with an unchanged relay and a 33³ rendition.

| Workers : bands | Published pairs | Work ≥20 ms | Finish ≥20 ms | Worst finish |
| --- | ---: | ---: | ---: | ---: |
| 8:8 | 1,512 | 14 | 30 | 64.945 ms |
| 8:128 | 1,512 | 5 | 7 | 29.285 ms |
| 8:128 | 1,513 | 8 | 16 | 33.444 ms |
| 8:8 | 1,513 | 7 | 16 | 38.227 ms |

All 6,000 receiver checks passed and neither mode skipped an input.
Both dynamic runs stayed inside two periods even including startup;
one fixed run did too. Smaller groups helped on these fixtures, but
do not remove the need to allow more than one tick for processing.

### Follow a proxy through delayed HQ and a live processor

Using the [paired and receiver probes](../docs/processing.md#compare-the-processor-with-the-paired-input),
join on the original HQ Flow, camera Source and absolute 50 Hz Grain.
Use the moving practice pair with a four-picture burst on B. The input
probe checks current proxies with a shared +12 ms wait cutoff, both
proxies again at +20 ms, then both HQ inputs four ticks after the
nominal offset. Process B with the LUT33, 128 row groups, catch-up 3.
The receiver checks the unmodified relay and its child Flow.

At **29 seconds** nominal offset, eight workers and receiver lag 1458,
all 1,500 input sets and all 1,450 receiver sets passed. The receiver
covered input positions 17–1466 inclusive. No probe overruns. The
current proxy check peaked at 6.040 ms. The processor published 1,460
pairs with no skips, peak finish 35.605 ms against 80 ms between the
HQ sample and receiver checks. Sampling at +29.160 s leaves a nominal
840 ms to a +30 s presentation, **before** paying for the receiver
read, storage, remaining processing and publication. This was a local
availability test; it did not exercise those remaining stages or
check rendered pixels.

At one second nominal offset, four workers failed despite **all**
1,500 paired sets passing in each run. With one tick to the receiver
the relay missed 1,403 first checks and the grade missed all 1,450.
In a separate run with four ticks the relay missed 146 and the grade
1,410; 1,342 of those grades were seen one tick later. Neither run
had probe overruns or reported missing processor input, but the
processor skipped 24 and 49 indices respectively. Extra receiver
time alone cannot compensate for sustained throughput below 50 Hz.

### Compare two receiver lags on the very same pictures

Two simultaneous local receivers sampled at lags 55 and 58 with HQ
offset 50, processor input lag 54 and the same paired preflight.
That gives 20 versus 80 ms after the scheduled HQ check. The second
reader adds real MXL copies. Restrict all counts to the intersection
of the three windows and count any missed first sample against that
Grain, including the current proxy check. `--later … --json` reports
absolute indices so shifted starting positions cannot look like gains.

With eight workers, 1,402 of 1,447 common sets passed at lag 55 and
1,444 passed at 58. The later reader saw all 29 missed relays and
all 42 missed grades. That gained **42 complete sets**, not 71:
some checks concern the same source pictures. Three sets still failed
because of current proxy misses. The +20 ms proxy baseline passed
throughout. The processor published 1,460 pairs without skipping,
peak finish 72.063 ms. Neither receiver nor the paired probe overran.

In a fresh five-worker trial the two receivers shared 1,447 input
positions. Zero complete sets at lag 55 became 1,277 at lag 58.
All paired inputs passed but the later receiver still missed 170 grades
and six relays. Four processor skips; peak finish 106.499 ms. The
earlier five-worker trial overlapped a build and is excluded here.

After [batching the CLF conversion](#batch-colour-conversion-within-a-scanline),
repeat the same 55/58 comparison, 128 row groups, B burst four, 54-tick
input sampling, catch-up three. The [1 MiB copy experiment](eight-camera.md#large-copy-policy-on-linux)
applied to **all** processes in those runs. Each row is one run.

| Workers | libc threshold | Complete at 55 → 58 (of 1,447 common) | Finishes ≥20 ms (of 1,460) | Peak finish |
|---:|---|---:|---:|---:|
| 8 | Default | 1,442 → 1,447 | 12 | 41.297 ms |
| 8 | 1 MiB | 1,446 → 1,447 | 4 | 24.331 ms |
| 5 | 1 MiB | 1,447 → 1,447 | 7 | 36.394 ms |
| 5 | Default | 1,382 → 1,447 | 137 | 38.507 ms |

No processor skips or probe overruns. In the eight-worker 1 MiB
run the first paired source failed both current, baseline and HQ
checks, outside the common window. It did not pass full preflight.
Finish offsets are against the scheduled clock; receiver checks occur
after waking, and the counts also cover different windows. Do not
interpret every ≥20 ms offset as a failed first check.

For example, the five-worker default peak began 17.971 ms after its
scheduled sample. The read took 6.224 ms, the interval to relay commit
2.952 ms, remaining wait 9.936 ms and corrected publication 1.423 ms.
These intervals belong to one Grain. The relay overlaps worker activity.
The data do not isolate the effect of changing libc on any single process.

An eight-worker repeat published 1,460 pairs without skips but peaked
at 85.701 ms. The later receiver missed one grade and saw it one tick
later. The paired probe took 20.860 ms on turn 337. The desk rejected
the comparison because that probe overran, even though all its reads
succeeded. Keep these as separate observations. A clean proxy check,
a completed transform and a timely receiver read are different tests.

Next compare lag 58 with 59 using eight workers. Lag 59 is the last
admissible setting for offset 50 and ten-Grain histories. The first
trial read every original and grade but the later reader overran
twice (peak 21.523 ms). Reject the timing comparison. A repeat had no
overruns and neither receiver missed on 1,449 common pictures, but
one current proxy B check failed across the full 1,500 inputs.
The later receiver's slowest turn finished at 14.263 ms: awake at
3.746 ms, first HQ complete at 11.354 ms, second at 14.262 ms. These
are elapsed intervals including any scheduling delays, not isolated
copy costs. Keep lag 58 as the comparison point. An extra tick spent
waiting for HQ leaves 20 ms less for downstream work.

## Eight paced proxies competing with one eager HQ programme

```sh
cargo build --offline --locked --release -p replay-processing --example frame_cost
prlimit --cpu=300:300 target/release/examples/frame_cost correction.clf --mixed < warm.v210 > mixed.jsonl
```

The [mixed experiment](../processing/examples/frame_cost/mixed.rs) runs
each configuration for three seconds. One continuously backlogged grade
uses persistent row workers; the proxy lanes each own an equal subset of
eight independent input buffers. All buffers repeat warm frame 510. Every
20 ms each lane converts its inputs to RGB thumbnails and encodes quality
78 JPEGs. In the baseline (`latest: false`) no tick is skipped.
A delayed lane catches up in order, so the
last proxy's age includes any backlog, wakeup delay and a JPEG byte check.
The 150 reported ages are measured from **scheduled release**, not the
time a worker actually woke up. This is a deliberately demanding 400 JPEG/s
test, not the desk's current two-return sampling rate.

HQ fps counts only completed frames inside the window. The ordered
`grade_us` costs include the final operation that crosses its end. The
`model` field replays these measured service times on a hypothetical
single serial programme processor with one new job every 20 ms. After each
job, outstanding work is `max(0, previous + service − 20000)` µs. Peak
outstanding work is the extra lead required **beyond** one period to cover
that trace, assuming no cancellations, drops, input waits or publication
cost. Idle time earns no credit. A finite trace cannot establish a safe
buffer size, especially if sustained throughput falls below 50 fps.

Ryzen 7 3700X, warm 510 / correction 33³, same Linux host and release
profile as above. No affinity, external capture, MXL, storage, transport,
decoding or display. Each grade result at the end of a case matched the
serial reference. The last proxy is the slowest of the eight for each tick.

| HQ workers | Proxy lanes | HQ fps | Grade p99 ms | Last proxy p99 ms | Last proxy max ms | Proxy ticks >20 ms |
|---:|---:|---:|---:|---:|---:|---:|
| 8 | 0 | 87.33 | 11.71 | — | — | — |
| 8 | 2 | 84.67 | 14.98 | 147.20 | 148.09 | 147/150 |
| 8 | 4 | 84.33 | 13.02 | 16.22 | 17.19 | 0/150 |
| 8 | 8 | 86.00 | 14.72 | 12.20 | 12.88 | 0/150 |
| 6 | 4 | 70.67 | 15.72 | 15.24 | 17.74 | 0/150 |
| 4 | 4 | 56.67 | 21.84 | 17.78 | 19.98 | 0/150 |

**HQ throughput hid a serious proxy backlog.** Two and four proxy lanes
both left roughly 84 graded fps, but the former queued stale pictures.
In an earlier run the two-lane peak was 87 ms, also well over budget.
Treat the 20 ms threshold as a compute checkpoint, not the acceptable
end-to-end delay. Measure capture-to-display age per Source, reserve proxy
capacity and discard superseded unstarted previews rather than delivering
every picture late. Keep the HQ recording independent of that policy.

With four workers and four lanes, eight of 171 measured grades exceeded
20 ms. In the ordered replay that produced **14 late results** with a
one-period budget: a slow frame can make its neighbours late too. One
extra prepared tick absorbed all 3.925 ms of peak excess in this trace.

The second fixture (original 510 / highlights 65³) cautions against
provisioning at that margin. Four HQ workers plus four proxy lanes managed
**48.67 fps**; the replay accumulated 74.474 ms of excess in just three
seconds. Four extra ticks could cover that finite sample but cannot repair
a persistent rate deficit. With eight HQ workers, two/four/eight proxy
lanes exceeded 20 ms on 86/2/0 of 150 ticks, respectively; peaks were
66.37/30.33/13.03 ms. Eight lanes is a useful next test configuration,
not a production sizing claim.

### Bounding proxy backlog

The additional two-lane `latest: true` case skips a batch **before**
starting it if a newer release already exists. It never interrupts work in
progress. Each lane makes its own decision for its four cameras. A `null`
entry in `last_proxy_us` indicates an incomplete eight-camera set; those
ticks are excluded from latency percentiles. `skipped_pictures` counts
individual missing proxies, not entire sets. Consumers must retain source
timestamps and cannot assume that independently refreshed tiles match.
No HQ job is dropped by this experiment.

In a follow-up warm 33³ run, two lanes processing every tick reached
78.95 ms peak with 68/150 sets over 20 ms. Latest-only reached 41.84 ms
peak but skipped 28/1,200 pictures, leaving seven incomplete sets, and
129/143 complete sets exceeded 20 ms. The runs had independent scheduling
jitter, not identical service traces. The policy limits how old a job can
be **when it starts**, not how quickly it finishes. Four lanes in that
run delivered every set within 16.34 ms. Prefer enough proxy capacity;
skipping stale work is a fallback, not a substitute.

## Whole-frame workers with a real 50 Hz handoff clock

The [paced trial](../docs/delayed-production.md#pace-a-private-render-pool-at-50-hz)
uses a different execution strategy: each persistent worker grades a
whole picture independently. This trades higher single-picture latency
for the ability to work on several future timestamps concurrently. The
coordinator checks for completions and issues new work once per tick.
It reserves five periods per grade and one for downstream handoff.

Same Ryzen host, release profile, correction 33³ on repeated original
and warm basketball stills. Each run covers 150 handoffs, with two
12-period interruptions to new starts and a three-frame B insert.
Job time runs from dispatch to completion, **not** from capture.

| Workers | Extra lead | Handoffs verified | Job p95 ms | Job max ms | Peak ready |
|---:|---:|---:|---:|---:|---:|
| 6 | 0 | 126/150 | 67.70 | 81.77 | 1 |
| 6 | 12 | 148/150 | 68.40 | 94.11 | 13 |
| 6 | 16 | 150/150 | 72.40 | 88.33 | 17 |
| 6 | 20 | 150/150 | 69.14 | 95.43 | 21 |
| 8 | 12 | 150/150 | 78.32 | 86.01 | 13 |
| 8 | 20 | 150/150 | 94.27 | 96.04 | 21 |

**No grade finished late, yet two configurations missed pictures.**
With six workers and 12 extra ticks, the second interruption cost
frames 75 and 76: the team could not start them by the conservative
dispatch cutoff. At 16 ticks the same team verified every picture
including the revised insert and return. The separate initial control
with six workers, no interruption and no extra lead also verified 150.
Peak ready can exceed requested lead because grades can finish earlier
than budgeted. At 20 ticks the private pool has 25 slots (138.24 MB).

Across the table, maximum clock wake delay was 0.917 ms. All delivered
results matched their serial reference byte for byte, verification
ending at most 1.605 ms after the scheduled handoff boundary. These
short trials exclude live I/O, proxy load and public publication.
The lead values are neither service guarantees nor evidence that
whole-frame workers should replace low-latency proxy processing.

### Does catch-up delay camera proxies?

Repeated the 20-tick lead, two 12-tick interruptions and three-frame
insert with `--features bridge` and `--proxy-lanes`. Each run now
includes 176 releases of eight JPEG encodes, including 26 preroll ticks.
The bridge encoder processes separate copies of the two fixture frames
in alternating order. The warmup, input distribution and HQ scheduling
differ from the earlier continuously backlogged band-worker experiment.

| HQ workers | Proxy lanes | HQ job p95 ms | Last proxy p95 ms | Last proxy peak ms | Sets >20 ms |
|---:|---:|---:|---:|---:|---:|
| 6 | 4 | 84.47 | 15.04 | 18.06 | 0 |
| 6 | 8 | 73.91 | 11.72 | 11.86 | 0 |
| 8 | 8 | 90.31 | 11.86 | 13.02 | 0 |
| 8 | 4 | 88.38 | 15.02 | 18.99 | 0 |
| 6 | 2 | 90.10 | 26.92 | 31.91 | 30 |

All five runs verified all 150 HQ pictures, discarded three superseded
results, stayed inside the one-period verification allowance and skipped
no proxy images. One eight-worker grade took **104.88 ms** but still
finished before handoff because it started early. The two-lane proxy
case exceeded 20 ms throughout the edit window (handoff offsets 91–102,
mean 27.28 ms), despite clean HQ. This overlap is observed, not proof
of causation. Use simultaneous per-path acceptance checks: excellent
programme continuity alone would hide a poor camera return.

The 65³ highlights fixture also verified all HQ pictures and all 176
proxy sets within budget at 20 ticks of extra lead with six or eight
workers and four or eight proxy lanes. Peaks for the slowest proxy
were 18.04–19.04 ms with four lanes versus 12.59–12.79 ms with eight.
The slowest individual grade took 105.47 ms. These four runs used the
same original and warm stills and do not establish sustained capacity.

In a follow-up 65³ run with `--require-clean`, six HQ workers and
eight proxy lanes passed at 16 and 20 extra ticks but failed at 12:
frames 72–76 did not start. Eight HQ workers passed at 12 ticks. Six
workers with 20 ticks and **two** proxy lanes failed despite 150 valid
HQ handoffs: 43 complete proxy sets exceeded 20 ms, peaking at 41.17 ms.
`finish_margin_us` for that run showed 90.76 ms still available at
the HQ insert. Extra HQ slack is not usable proxy slack.

### What if every HQ picture needs two functions?

Used two linked 33³ CLFs (cast then correction), a packed scanline
between functions, eight whole-frame workers and 20 ticks of eager lead.
Compared each delivered picture against serial full-frame intermediates.
With **no** pauses or proxy load, the first B picture still missed by
37.91 ms at a five-tick render budget and 24.97 ms at eight ticks.
The edit arrived ten ticks before presentation. After a one-tick read
and one-tick publication allowance the replacement had at most **160 ms**,
even though earlier pictures had several hundred milliseconds of lead.
Measured job p95 was 183.58 and 185.44 ms respectively.

Adding eight JPEG lanes with an eight-tick budget, the no-pause run
verified 148/150 HQ pictures: B100 never started and B101 finished
6.86 ms late. With two 12-tick pauses, only 130/150 verified (ten
never started, ten late). All 179 proxy sets in each run met 20 ms.
This is the converse failure to a clean HQ path hiding poor proxies.

With the same eight proxy lanes, changing notice to 15 ticks (300 ms)
and render budget to ten verified 150/150 with no pauses, including
91–110 ms of margin at the insert and a 12.11 ms proxy peak. At 25
ticks of notice with both interruptions, 20 lead missed frames 78–81;
24 lead passed once. Repeating the latter with 40 ticks of notice
lost five frames, including 81. Neither 24-lead run cancelled any
prepared A pictures. The difference cannot be attributed to edit
timing alone. A short pass after preroll does not prove steady state.

Extended the no-pause 20-lead, ten-tick render, 25-tick notice
configuration to 1,500 consecutive handoffs (`--frames 1500`). The
first 150 all passed. First miss: **235**. Across 30 seconds, 68 jobs
never started and one finished 130 µs late; 1,431 pictures verified.
Median margin among started jobs fell from 392 ms in the first three
seconds to 51 ms in the last three. All 1,531 proxy sets completed;
two exceeded 20 ms (29.44 ms peak). The coordinator only checked for
free workers every 20 ms.

### Refill a free worker without waiting for another picture tick

Compared the previous 30-second run with two `--refill` runs and
another tick-only run, in that order. Same two-function chain,
eight HQ workers, eight proxy lanes, no pauses. Each wake can start
already eligible private jobs. Publication still has one scheduled
handoff per tick. All delivered pictures passed byte and revision
checks within the downstream allowance.

| Dispatch | Starts between ticks | HQ verified / 1,500 | Job p95 ms | Last proxy peak ms | Sets over 20 ms / 1,531 |
|---|---:|---:|---:|---:|---:|
| Tick | 0 | 1,431 | 186.93 | 29.44 | 2 |
| Refill | 725 | 1,500 | 189.06 | 26.14 | 1 |
| Refill | 1,292 | 1,500 | 190.23 | 28.14 | 3 |
| Tick | 0 | 1,436 | 187.03 | 20.14 | 1 |

Refill recovered the HQ handoffs without making individual grades
faster. Median finish margins among starts in the last three seconds
were about 431 and 328 ms with refill versus 51 and 59 ms without.
**None** of the two-stage runs passed both budgets. One single-stage
control with refill passed both: no between-tick starts, 77.77 ms
job p95, 16.06 ms proxy peak. Keep the private scheduling decision
independent of public release and measure camera returns under load.

### Reducing the cost of the 10-bit boundary

For finite v210 code values, clamp to the integer output limits first,
double exactly, truncate and round the resulting integer up on division
by two. This retains ties-away-from-zero after clipping. Tested each
half-code and the floats immediately on either side in all four modes
for both luma and chroma. Both full frames matched prior graded bytes.

Compared against `14e2a52` with `frame_cost`, two passes reversing
binary order. Means in ms, 40 frames per cell per pass:

| Fixture | Serial before → after | Four bands | Eight bands |
|---|---|---|---|
| Correction 33³ | 64.32 → 56.67 | 17.06 → 15.30 | 12.05 → 7.95 |
| Correction 33³ reversed | 63.85 → 56.70 | 17.17 → 15.40 | 11.76 → 10.24 |
| Highlights 65³ | 65.18 → 58.07 | 17.34 → 15.73 | 12.10 → 8.54 |
| Highlights 65³ reversed | 65.03 → 58.83 | 17.28 → 15.51 | 12.30 → 9.58 |

Repeated the four 30-second two-stage trials above after changing
packing. **All 6,000 HQ handoffs verified**, with no verification
overruns and at least 315 ms remaining at grade completion. HQ job
p95 ranged from 157.72 to 161.02 ms. Tick-only runs had two and four
proxy sets over 20 ms (23.17 and 27.24 ms peaks). Both refill runs
passed both budgets (13.13 and 18.97 ms peaks), with just 38 and 66
between-tick starts. No skipped pictures. These few outliers cannot
establish whether dispatch mode affects proxy timing. This is still
warm repeated footage, no interruptions, no live I/O or transport.

### Selecting the CLF tetrahedron

In a CLF 3D LUT the first and last points of the tetrahedral walk are
opposite corners of the cell. Pick the interior points by stepping from
the low corner along the largest fractional axis, and back from the
high corner along the smallest. This removes the need to sort three
coordinate/stride pairs for each pixel. Preserve RGB tie order, the
order of the four weighted terms, blue-fastest storage and any curves
before and after the cube. Inline the colour transform and cube lookup.
An independent sorted walk checks all three floating-point results bit
for bit over 4,096 inputs per cube size, including ties and clipped inputs.

On the wide 33³ cast and isolation 65³ highlights fixtures, specialising
the two grid sizes with a branch per pixel **regressed** serial means
to 69.89 and 69.10 ms. Padding the samples to four floats gave 56.80
and 55.70 ms, too small a gain to justify a third more LUT memory.
Keep three channels and a runtime edge length.

Retesting grid specialisation **once per 64-pixel batch** instead of
per pixel preserved twelve full-picture outputs byte for byte. It still
did not help. In a baseline / specialised / specialised / baseline
sequence, serial means averaged 47.06 → 47.75 ms on wide 33³ and
45.13 → 45.65 ms on isolation 65³. Four-worker means were 13.94 →
14.01 ms and 13.06 → 13.47 ms. Retain the runtime edge here too.

Separating coordinate generation from the irregular vertex loads was
more effective. Clamp and scale the 192 contiguous channels of each
64-pixel batch, keeping the fractions in place and only 192 bytes of
extra cell coordinates. Then interpolate in the same order. The scalar
and batch paths both match the independent sorted walk bit for bit and
all twelve full v210 references matched, including two ordered grades.

| 1080p mean, ms · before → after | One worker | Four bands | Eight bands |
|---|---:|---:|---:|
| Wide 33³ | 45.39 → 30.47 | 13.30 → 8.57 | 8.06 → 6.90 |
| Isolation 65³ | 43.57 → 29.88 | 12.72 → 8.21 | 8.36 → 6.49 |

Same baseline / change / change / baseline order, 40 frames each.
The serial 31–33% saving is still insufficient for one 20 ms slot.
Eight-band tails varied; for example wide p95 reached 10.47 ms in one
new run versus 9.68 ms in the slower of the two baseline runs.

Extending the contiguous pass to precompute the four vertex indices
and sorted fractions cost another 1,024 bytes per batch. All twelve
outputs still matched. In a paired repeat, serial means regressed
30.33 → 31.77 ms wide and 29.66 → 31.19 ms isolation. Four bands
also regressed and eight bands disagreed across fixtures. Keep the
vertex selection and blend together.

Moving the division by 1023 into its own pass over 192 RGB channels
also preserved all twelve references. The serial means moved in opposite
directions (30.22 → 31.05 ms wide and 30.01 → 29.86 ms isolation)
and neither four-band mean improved. Keep the division in the matrix.

### Linear CLF curves before and after the cube

The largest accepted LUT1D has 65,536 entries. Its maximum index
fits in `u16` and is exact in `f32`. Reuse the converted index to
calculate the fractional weight, preserving the original order of
the two weighted terms. Tests compare float bits at each sample
boundary, adjacent floats, intermediate points and clipping limits
against the previous `fract` implementation.

`frame_cost` with a shared nine-entry input curve, a 33³ cube and
a five-entry RGB output curve, old/new/new/old, 40 pictures per run.
Each cell gives the two measured means in milliseconds:

| Fixture | Workers | Before | After |
|---|---:|---:|---:|
| Wide | 1 | 77.584 / 77.883 | 51.708 / 51.229 |
| Wide | 4 | 20.577 / 20.888 | 13.603 / 13.487 |
| Wide | 8 | 17.392 / 17.355 | 11.687 / 11.848 |
| Isolation | 1 | 75.719 / 77.098 | 49.912 / 49.066 |
| Isolation | 4 | 20.159 / 20.448 | 13.179 / 13.025 |
| Isolation | 8 | 15.798 / 16.699 | 11.185 / 10.938 |

Four-band runs exceeded 20 ms on 146 of 160 pictures before and
zero after. This measures isolated processing. The ordinary eight-camera
rehearsal uses cube-only transforms and skips both optional curve stages.

Sixteen complete v210 outputs matched the prior executable byte for
byte: two wide, two isolation, two seeded noise and two constant-byte
pictures through both the curve transform and the 65³ cube-only control.

For a separate test, use the curve transform as the revised look over
all 70 mixed-speed replay presentations. Run eight 1080p50 cameras for
800 ticks with four grade workers, early Programme copy and a 15-tick
grade lead. Both earlier runs failed, staging seven and five black
pictures. Both revised runs passed, sharing 45 of 70 grades and
delivering 788 outputs and independent returns. Final insert render
and transfer CPU totalled 2.873/2.741 s before and 1.812/2.133 s
after. The three proof JPEGs matched throughout. The changed return
images were exactly the black substitutions. The new build also
included mixed demand lookup changes; this rehearsal uses only one
immediate storage requirement at a time.

Two follow-up experiments kept all sixteen complete outputs byte
identical. Neither improved the four-band path. The table gives mean
milliseconds per 40-picture run in forward and reverse order.

| Four bands | Current LUT1D | Duplicate endpoint | Separate coordinates |
|---|---:|---:|---:|
| Wide | 13.519 / 13.601 | 15.941 / 15.790 | 14.540 / 13.628 |
| Isolation | 12.925 / 12.944 | 15.202 / 15.506 | 13.295 / 13.517 |

Duplicating the endpoint allowed a two-entry slice at every index.
This increased serial time too, from about 51 to 58 ms on wide.
Separating coordinate generation from interpolation for each
64-pixel curve batch saved less than 1 ms on average in serial
wide runs. With four bands it exceeded 20 ms on three of 160
pictures, versus zero with the current code. Keep the contiguous
coordinate pass for the 3D cube only.

### Direct full-frame confidence JPEG input

For a full v210 picture, keep the 6×6 code-space averages, then quantise
one row of 960 contiguous RGB channels before choosing the destination
byte order. Four samples per binary and fixture in repeated ABBA order
gave mean RGB thumbnail times 0.712 → 0.676 ms wide and 0.705 → 0.674 ms
isolation. BGRA was essentially flat at 0.708 → 0.706 and 0.699 → 0.700 ms.
These are conversion times without the JPEG encoder or MXL reads.

`frame_cost` means in ms for 40 pictures per case, repeated in reverse
order. The release reference used the original sorted axes and the
same proxy optimisations. All twelve complete MXL `grade` outputs
matched that prior grade path byte for byte: two frames each of wide
and isolation with cast, highlights and linked cast → correction.

| Fixture | Serial before → after | Four bands | Eight bands |
|---|---:|---:|---:|
| Wide 33³ | 64.27 → 57.18 | 18.30 → 16.03 | 10.90 → 10.31 |
| Wide reversed | 63.76 → 56.93 | 18.39 → 15.89 | 11.17 → 10.33 |
| Isolation 65³ | 63.02 → 56.97 | 18.19 → 15.36 | 9.47 → 10.55 |
| Isolation reversed | 62.19 → 55.90 | 17.56 → 15.49 | 9.62 → 10.24 |

Serial and four-band means improved, but **eight bands regressed on
isolation** even as p95 improved (11.60 → 10.54, 13.22 → 10.32 ms).
Do not infer a universal speedup from single-worker measurements.

Two further paced trials used eight whole-picture workers, both 33³
stages, two 12-tick interruptions, refill, eight moving JPEG angles
with eight native lanes and MXL loopback. Leads 20 and 24 each verified
1,500/1,500 HQ outputs. All 1,531 and 1,535 proxy sets met 20 ms
(peaks 11.869 and 15.356 ms); peak publication offsets were 4.438
and 4.437 ms. Minimum completion margins were 156.107 and 132.083 ms
respectively. These are separate warm runs, not evidence that adding
lead reduces margin. No live input, storage or network was involved.

### Batch colour conversion within a scanline

Process 64 pixels at a time with 768 bytes of RGB scratch. Separate
conversion, optional input curve, cube, optional output curve and
conversion back. Keep the previous odd chroma and look ahead across
blocks; repeat only at the edges of the full row. An impulse regression
checks the 1:6:1 response across word and block boundaries. Twelve
complete v210 pictures matched the earlier executable byte for byte:
two frames each of wide and isolation, with the cast, highlights and
ordered cast → correction transforms.

`frame_cost`, 40 pictures per run, old/new/new/old, mean ms per picture:

| Input | Serial | Four bands | Eight bands |
|---|---:|---:|---:|
| Wide 33³ | 58.68 → 48.35 | 15.94 → 13.89 | 10.50 → 8.91 |
| Wide reversed | 57.90 → 47.31 | 16.02 → 13.92 | 10.63 → 9.10 |
| Isolation 65³ | 56.82 → 46.12 | 15.44 → 13.38 | 10.48 → 8.96 |
| Isolation reversed | 57.04 → 46.04 | 15.42 → 13.30 | 10.22 → 8.69 |

The means improved in all cases. Eight-band wide p95 in the reversed
run rose from 10.69 to 11.91 ms. These in-memory figures exclude MXL,
competing capture traffic and publication deadlines.

Keeping a fourth float per cube vertex did not pay for its 33% extra
table storage. Two more 40-picture comparisons in opposite orders
matched the same twelve v210 references. Serial wide improved from
47.25 to 47.02 ms and 47.90 to 46.75 ms, but isolation regressed from
45.79 to 46.19 ms and 45.17 to 46.36 ms. Four-band isolation also
regressed in both orders. Keep three floats per vertex.

Checking all 3,840 output samples for finite values with a boolean
reduction instead of exiting on the first failure saved 0.94–1.10 ms
per serial wide picture and 0.66–1.11 ms on isolation. Four-band means
improved in both orders on both fixtures. Eight-band isolation was
mixed (7.98 → 8.55 and 8.50 → 7.92 ms). Same 40-picture comparison,
same twelve byte-exact reference checks. A non-finite sample still
rejects the entire row before the first output word is written.

### Clip packed HQ codes in the integer domain

Double each finite float and use a saturating conversion to `u16`.
Round up the resulting integer divided by two, then clamp to the
selected luma or chroma limits. The saturation points can only affect
values already outside the final 0–1023 range. This preserves the float
immediately below every half-code, ties and extreme finite values.
All four clipping modes passed the half-code sweep. The twelve full
v210 references still matched byte for byte.

Mean milliseconds per picture, averaging two 40-picture runs in
opposite orders on the same host:

| Fixture | Serial | Four bands | Eight bands |
|---|---:|---:|---:|
| Wide 33³ | 47.43 → 46.09 | 13.93 → 13.49 | 8.21 → 8.29 |
| Isolation 65³ | 44.99 → 44.31 | 13.08 → 12.82 | 8.36 → 8.47 |

Keep the change for serial whole-picture workers and four-band work.
Eight-band means were slightly worse; the improvement does not apply
to every worker layout.

Next, quantise 192 consecutive alternating chroma/luma codes at a
time before grouping into 64 packed words. The 768-byte temporary
block ends on both a pair and a word boundary. The half-code sweep
and twelve complete v210 references passed again. Two 40-picture
runs per binary, reversing order, gave mean serial 46.05 → 45.24 ms
wide and 43.96 → 43.52 ms isolation. Four-band means fell from 13.52
to 13.31 and 12.83 to 12.65 ms respectively. Eight-band performance
was mixed: 8.52 → 7.89 ms wide but 8.32 → 8.39 ms isolation, with
isolation p95 reaching 11.50 ms. The main target remains the serial
whole-picture worker.

Separating the inverse RGB matrix from the cross-pair chroma filter
in the 64-pixel scratch passed the same twelve full-picture checks
but raised mean serial time from 45.22 to 46.01 ms wide and 43.19
to 44.35 ms isolation. Four- and eight-band means also rose in both
cases. Retained the fused conversion and filter.

Repeating the final chroma pair in a 16-byte extension to the
unpacked scanline made forward interpolation uniform across all
64-pixel batches. This matched all 24 byte comparisons (cast,
highlights and tone curve on motion, noise and extreme inputs).
In a reference / extended / extended / reference comparison with
40 pictures per case, serial wide means rose from 30.285 to
31.029 ms and isolation from 29.683 to 30.087 ms. Four bands
went from 8.454 to 8.554 ms wide and 8.303 to 8.309 ms isolation.
Keep the existing clamped lookahead.

### Clock the prepared pictures through MXL

Added an isolated MXL output and synchronous readback to the timed
loop. With six HQ workers, a single 33³ cast, eight proxy lanes,
refill and two 12-tick pauses, 20 ticks of eager lead verified and
published all 150 pictures. Publication finished at p95 +2.308 ms,
peak +4.212 ms relative to the scheduled TAI boundary. At zero lead
all 150 Grains still read back but **24 were black substitutions**,
exactly the missed handoffs. Transport continuity alone is insufficient.

Repeated the 30-second two-stage refill case with no interruptions.
All 1,500 scheduled Grains read back correctly with no black, skips,
late publications or verification overruns. Publication p95 +1.270 ms,
peak +3.803 ms. One of 1,531 proxy sets took 21.595 ms, so the joint
check failed. These offsets exclude readback, distribution and display.
Input capture and storage were not exercised.

### Rehearse a recorded loss through the output boundary

Used `--arrivals` with the stopped-session trace containing the measured
seven-picture A/B loss at indices 67–73. Six workers, one 33³ cast,
20 ticks of lead, refill, no pauses, eight JPEG lanes and MXL loopback.
The shared residency model gated starts, but reads were simulated
and input pixels were repeated stills. 193/200 HQ pictures verified;
all 200 MXL Grains read back, black exactly at the seven gaps.

In a separate synthetic trace, A100 and B103 gaps were outside the
selected camera and caused no substitutions. Missing B101 and A113
recorded one tick too late produced exactly two black Grains. A124
recorded at its latest read start still verified. With every input
missing, no grade began, 200 black Grains read back and acceptance
failed. Proxy sets met 20 ms throughout all three trials.

### Eight different moving camera fixtures

Used eight synchronised eight-frame loops (basketball rehearsal archive,
506–513, tracking data © SkillCorner). Wide and isolation feed A and B;
overhead, corner, baseline, backboard, right and tight feed C–H. These
are **320×180 JPEGs scaled to 1080p v210 for compute testing**, not
camera originals. All eight inputs change each period, but the same
160 ms repeats. Only the A/B edit uses the HQ path.

Six whole-frame workers, cast 33³, 20 extra ticks, two 12-tick pauses,
refill and MXL loopback. All three trials verified 150/150 HQ handoffs
and read back every scheduled Grain.

| JPEG lanes | Complete sets | Complete >20 ms | Skipped images | Worst camera p95 | Last complete set peak |
|---:|---:|---:|---:|---:|---:|
| 2 | 175/176 | 24 | 4 | H 31.78 ms | 41.21 ms |
| 4 | 176/176 | 0 | 0 | F 13.93 ms | 17.40 ms |
| 8 | 176/176 | 0 | 0 | A 11.78 ms | 13.97 ms |

The two-lane case showed the cost of fixed camera order: E–H p95
15.18, 20.53, 26.62 and 31.78 ms. Do not generalise from the first
camera on a lane. With all pictures encoded, the eight JPEG payloads
totalled **49.39 Mbit/s** at 50 Hz before framing and transport.

One 30-second run with eight workers, cast then correction, no pauses,
20 lead, ten render and 25 notice ticks, refill and eight proxy lanes
passed all checks. 1,500 MXL readbacks (publication p95 +2.95 ms,
peak +4.01 ms); 1,531 complete sets (12,248 JPEGs, peak +13.13 ms).
This does not measure live eight-camera ingest, disk I/O or WAN latency.

Reintroduced both 12-tick dispatch interruptions on the same long
two-function workload. Eight proxy lanes missed HQ start 81 and two
proxy sets exceeded 20 ms. Four lanes missed starts 80 and 81, overran
verification at 1009 and had eleven slow proxy sets. Readback confirmed
black at exactly the missed starts in each run. Neither passed. The
clean no-interruption case does not establish recovery capacity.

With eight lanes and two stages a further 20-lead run again missed
start 81. Increasing lead to 24 verified all 1,500 HQ frames, but four
proxy sets exceeded 20 ms. Extra private results can protect HQ during
an interruption without protecting the live camera path.

Compared proxy rounding on that same 24-lead trial in old/new/new/old
order. All 6,000 HQ handoffs verified and read back. Last-of-eight
proxy p95 was 12.025, 11.227, 11.211 and 12.032 ms respectively.
Each trial encoded 189,529,310 JPEG bytes. Both implementations had
one clean trial and one with two slow sets: the ~7% p95 improvement
did not eliminate the tail.

### Native JPEG as an optional bridge feature

**Reusing the destination.** The bridge now recycles the two JPEG
vectors after flushing a reply. Neither an absent camera nor a failed
conversion can expose the previous picture. Rehearsal lanes can reuse
one destination immediately after counting the payload. With
`native-jpeg` the warm Rust encoder made zero Rust heap calls while
alternating full and reduced inputs for 16 encodes (`allocations`
test). This excludes libjpeg's own C allocations, channels and reports.

After the thumbnail optimisations, ran `proxy_pair_cost` with
`native-jpeg`, alternating fresh (`REPLAY_PROXY_FRESH=1`) and recycled
(unset) destinations in ABBA order, 100 image pairs per run. Mean of
the two paired-worker medians was 1.000 → 0.993 ms wide and 0.975 →
0.968 ms isolation. Corresponding p95s were 1.032 → 1.362 ms and
1.383 → 1.220 ms. No consistent tail improvement. Each wide JPEG
was 17,604 bytes and each isolation JPEG 13,796. Keep the change for
bounded reuse, not a throughput claim.

Compared `--features bridge` (`image` 0.25.10) with `--features native-jpeg`
(system libjpeg-turbo 3.1.3). Same averaged RGB thumbnail, 320×180,
full chroma and nominal quality 78. On two identical wide frames at
506, the persistent pair encoder took **3.24 → 1.81 ms median**,
**3.27 → 1.82 ms p95** over 100 pairs. Bytes per image rose from
17,472 to 17,604. This excludes MXL acquisition, transport and decode.

Decoded both versions of all 64 rehearsal thumbnails and compared
against their pre-JPEG RGB bytes. Pooled RGB PSNR was 36.75 dB
(`image`) and 36.77 dB (libjpeg); worst images 35.20 and 35.22 dB.
Totals were 987,770 and 994,694 bytes respectively. This checks the
proxy encoder, not fidelity to an original camera or visual equivalence.

Mixed 30-second runs in table order, eight moving ISO fixtures, two
CLFs, eight workers, 24 extra ticks, 10 render ticks, 25 notice ticks,
two 12-tick interruptions, refill, real MXL loopback. All 6,000 HQ
handoffs verified and read back, no skipped proxies.

| Encoder | Lanes | Last proxy p95 | Peak | Sets over 20 ms | MXL publication p95 |
|---|---:|---:|---:|---:|---:|
| libjpeg | 8 | 8.31 ms | 19.94 ms | 0 | +1.27 ms |
| libjpeg | 4 | 12.21 ms | 26.30 ms | 2 | +0.90 ms |
| image | 4 | 13.50 ms | 20.10 ms | 1 | +0.94 ms |
| image | 8 | 11.26 ms | 29.38 ms | 2 | +3.25 ms |

Only the first trial passed combined acceptance, with just 59 µs to
spare at the worst proxy release. The improvement in typical service
time does not justify reducing proxy capacity. Encoded payload was
49.73 Mbit/s for libjpeg and 49.39 Mbit/s for `image`.

One isolated 80-slot recording with generated inputs, 12 ticks delay,
12 writes and six feed ticks ran four consecutive 50-pair samples at
20 ms request cadence (local exec in place of SSH, development desk).
`image` / libjpeg / libjpeg / `image` request-to-decode medians were
12.06 / 9.94 / 9.85 / 12.10 ms and p95s 14.24 / 10.74 / 11.05 /
12.88 ms. All 200 pairs advanced and decoded; all 470 camera captures
recorded without gaps, late outputs, misses or event drops. Estimated
age immediately before the next reply had p95s of **43.52 / 45.96 /
46.43 / 48.09 ms**. Faster encoding did not consistently lower held
picture age: request phase relative to publication matters too.

### Align picture requests to the output boundary

Using the same local recorder setup and 50-pair windows, ran fixed /
aligned / aligned / fixed per encoder. Each cell shows **p95 estimated
upper age immediately before the next reply** in ms with the initial
2 ms phase target. The measured
boundary is scheduled MXL publication, not camera exposure or display.

| Encoder | Fixed 20 ms | Aligned | Aligned | Fixed 20 ms |
|---|---:|---:|---:|---:|
| libjpeg | 50.98 | 35.98 | 37.12 | 50.42 |
| image | 52.55 | 37.27 | 44.17 | 52.78 |

All 400 pairs decoded and advanced with no expired replies. The four
aligned windows each covered 50 consecutive ticks. Each fixed window
spanned 51 ticks for 50 samples. Neither recording reported capture
gaps, bus misses, late outputs or dropped events. This favours testing
`--align50` on the intended link; it does not measure SSH or WAN jitter.

The initial target broke down under synthetic variation. In a local
adapter with independent uniform 3 ± 2 ms sleeps each way, 3 ms of
simulated service and real rehearsal JPEG decoding, 7/100 aligned
requests repeated a tick. Reply rate rose to 53.44/s. An arrival just
before a boundary was treated as late in the previous period and the
next request sent even earlier. The revised loop aims for +4 ms,
lengthening the interval when it lands just before a boundary.

| Injected delay each way | Repeats fixed → aligned | Fresh pairs/s fixed → aligned | Held age p95 bound (ms) fixed → aligned |
|---|---:|---:|---:|
| 1 ms | 0 → 0 | 49.63 → 49.90 | 43.78 → 32.77 |
| 3 ± 2 ms | 5 → 0 | 47.12 → 50.03 | 52.32 → 39.51 |
| 5 ± 4 ms | 6 → 3 | 46.17 → 48.64 | 57.71 → 51.76 |
| 14 ± 7 ms | 0 → 0 | 28.83 → 28.85 | 94.61 → 94.71 |

100 replies per cell, same seed, synthetic clock and delays. At the
longest delay no correction applied and both runs skipped 73 ticks.
Zero repeats alone is a poor measure of delivery. Short windows can
report slightly above 50/s because first and last reply latency differ.

Back on the real local recorder with libjpeg, the revised fixed /
aligned / aligned / fixed trial returned all 200 decoded pairs. Each
window had one unsampled tick, no repeats and 5.37–5.46 Mbit/s observed
framed payload. Held-age p95 bounds were 50.48 / 35.67 / 35.46 / 50.54
ms. Both cameras recorded 235/235 pictures, with no late or missed
outputs. This path still uses local exec rather than SSH.

### Input confidence before the replay delay

Two external MXL producers replayed 141-frame loops of the wide and
isolation rehearsal angles. The dual recorder used a 20-tick delayed
feed and waited three ticks for capture. Sampling the same input
Grain as capture gave estimated upper ages of 74.8–88.1 ms across
three independent camera checks. Sampling both cameras one tick back
instead gave **34.6–35.6 ms**. Each check confirmed advancement and
decoded both pictures. On the latter run the recorder completed all
80 captures with no misses or late outputs. The sample index was two
ticks ahead of recording and 19 ahead of the nominal delayed feed.

These are short local Linux checks with actual MXL, local exec, native
JPEG and development desk decoding. They do not include screen refresh,
camera electronics or network transport. The fast view can legitimately
miss an input that arrives in time for recording.

### Direct reads into private grading workers

Recorded 150 pictures per angle from the eight-frame motion loops into
a 1,703,116,800-byte anonymous NVMe ring before each timed run. The
first attempt to reserve exactly 150 disk slots per camera failed
admission: 150 demands would consume the four-slot ingest reserve.
The fixture now allocates 154 per camera. The production admission
rule is unchanged.

One CLF, eight workers, lead 20, render budget eight ticks, notice 12,
no pauses: 150 A and three B reads, three invalidated results, 150
verified returns. A contended trial during a desk build failed the
strict check: verification overran on 93, 108 and 109 despite correct
MXL readbacks. Peak input copy was 14.141 ms. After touching private
buffers before dispatch and running in isolation, peak copy was
0.898 ms and all checks passed. The two changes prevent attributing
the improvement to page faults alone.

With two ordered CLFs, lead 24, ten render ticks, notice 25, two
12-tick dispatch pauses, eight workers and eight native JPEG lanes:

* 147 A and three B direct reads, 150 independent worker copies,
  1.096 ms peak copy. The edit preceded the affected A reads.
* 80 ticks had reads waiting for slots. No selected input was missing
  at its latest start. Smallest measured render margin: 82.834 ms.
* 150/150 graded pictures verified, 150/150 MXL readbacks, no black,
  skips or late publications. All 185 eight-angle proxy sets finished
  within 20 ms, worst 9.918 ms.

This short test demonstrates why pressure alone should not be shown as
lost pictures. It measures pre-recorded direct reads alongside live-paced
processing, not mixed capture writes, continuous operation or eight HQ
input streams. Proxy generation still uses memory-resident fixtures.

### Rolling mixed I/O under the same processing workload

Repeated the two-stage paused case with `--rolling recordings` in
place of `--disk recordings`. Both camera histories wrapped more than
twice: 14 prefilled and 185 timed writes per camera, 135 evictions each,
zero capture gaps. This exercised the same `io_uring` queue for capture
and selected reads with 64 disk slots per camera. Synthetic HQ arrived
one second before presentation. The recorder daemon was not running.

The trial issued 148 A and three B reads for 150 jobs. All 150 HQ
handoffs verified, minimum grade margin 104.891 ms, with no missing
inputs at latest start despite 74 read-pressure ticks. All 185 proxy
sets met 20 ms (peak 10.360 ms). All 150 MXL publications read back
correctly without substitutions, skips or late outputs. Peak measured
publication offset was 10.934 ms; the coordinator finished verification
as late as 15.024 ms into its 20 ms allowance. A clean three-second
excerpt is not evidence of sustained tail latency. It does show the
coordinator has much less spare time than the private grade margin
alone would suggest.

Moved the already-staged MXL publication ahead of the two new capture
copies. Repeating that case gave p95/maximum publication offset
1.626/2.806 ms versus 4.288/10.934 ms previously. The capture pass,
including publication and loopback readback, finished at 4.831/8.047 ms
(p95/maximum from the tick boundary). Verification peaked at 9.293 ms;
all capture, grade, proxy and publication budgets passed. These are two
short observations, not a stable estimate of improvement. The revised
acceptance criterion also checks that the coordinator services capture
within the period, independent of eventual storage success.

### Same input, revised processing

With rolling dual capture, eight workers, 24 extra ticks, no pauses,
eight render ticks and 14 ticks of notice, switched the grade on A at
100–102 and restored it at 103. No proxy workload in this case. Three
private pictures were invalidated. The cold path issued 153 A reads
and zero B reads for 153 jobs. All 150 outputs matched the intended
grade byte for byte and passed MXL readback. Finish margins for the
three replacements were 164.138, 185.316 and 206.469 ms. Picture 103
retained its prepared result with 568.388 ms to spare.

Repeating with `--retain 20` pinned all three exact A inputs. This
removed three reads and three 5,529,600-byte copies (150 reads for
153 jobs), with all 150 MXL outputs still verified. Replacement margins
were 189.451, 208.656 and 229.393 ms. One read period was avoided;
the remaining difference includes normal timing variation. The cost
was a 31-picture processor input pool versus eight without retention,
an extra 127,180,800 bytes. This is a tradeoff for rapid same-input
changes, not an argument for retaining every camera at every tick.
