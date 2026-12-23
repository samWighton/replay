# How much of a remote desk link do eight camera tiles use?

23 December 2026 · Offline transport experiment. No recorder, changes
to storage, network service, deployment or live codec selection.

**Test short closed GOPs on a continuous camera return first.** Keep
independently decodable stills for arbitrary seeks, reconnection, forensic
inspection and as the current live reference. The present SSH desk can
skip ahead freely; sending predicted frames over its request/reply API
without changing decoder state and loss handling would break that property.

## What it costs

One additional copy to the Internet at the [Sydney example price](eight-camera.md#what-if-only-a-rolling-history-is-needed)
of USD 0.114 per decimal GB costs $0.0513 per hour per Mbit/s. Include
startup bytes in the short sample. For comparison only, the right-hand
column adds $4.937/h `i4i.12xlarge` and the separate 24 Mbit/s example
output. It assumes enough spare CPU for the codec, **which is untested**.

| Eight tiles | Mbit/s | Pooled / worst Y dB | Tiles USD/h | Combined USD/h |
| --- | ---: | ---: | ---: | ---: |
| Existing archive JPEGs | 42.354 | reference | 2.17 | 8.34 |
| AVC CRF 18, all intra | 21.354 | 35.33 / 33.60 | 1.10 | 7.26 |
| AVC CRF 18, spread 10 | 12.144 | 38.75 / 34.92 | 0.62 | 6.79 |
| AVC CRF 23, spread 10 | 6.159 | 35.03 / 31.90 | 0.32 | 6.48 |
| AVC CRF 23, spread 25 | 5.051 | 35.04 / 31.91 | 0.26 | 6.43 |

Going from 10 to 25 at CRF 23 saves roughly **six cents per desk-hour**
but stretches key-picture spacing from 200 to 500 ms. This alone can
consume the desk's freshness budget after loss. Prefer 10 for the next
test. A damaged reference must blank dependent pictures until a valid
refresh; do not treat decoder concealment as an exact camera sample.
Keep epoch, Source, Flow and original index with each decoded picture.
Do not use arrival order as an edit timestamp.

## Don't size the link from average rate alone

At CRF 23 with ten-frame GOPs, synchronised and spread refresh cost
almost the same (6.195 vs 6.159 Mbit/s). But the largest **subsequent**
set falls from 73,470 to 20,773 bytes. On a 25 Mbit/s payload-only
FIFO, **15 of 141** synchronised sets took ≥20 ms to transmit, versus
**one** spread set. The exception was the common initial picture:
102,977 bytes needs 32.95 ms. Plan for join time or stagger subscription
before the operator needs the pictures. Do not shift source ticks.
At 50 Mbit/s both variants passed the payload test with a 16.48 ms
peak. That leaves little startup margin for anything else.

At CRF 18 the spread profile still had three late sets on 25 Mbit/s,
one on 50 Mbit/s. The archive JPEGs missed every turn on 25 Mbit/s
and none on 50 Mbit/s, but took up to 17.45 ms there. If telemetry
or commands queue behind any of these bursts on a constrained uplink,
separate SSH channels alone won't solve the issue. Reserve control
bandwidth and measure its queue delay under load.

## Reproduce

```sh
rustc --edition 2024 -O research/proxy-rate.rs -o /tmp/opencode/proxy-rate
/tmp/opencode/proxy-rate 450 141 "$dir"/{wide,isolation,backboard,baseline,corner,overhead,right,tight}-%d.jpg
```

Use eight aligned sequences of 320×180 full-range 4:2:0 JPEGs. The
arguments are the first number, count (25–500), then eight local
patterns. This run used FFmpeg/ffprobe 8.1.4 and the basketball
rehearsal archive, 141 consecutive pictures per angle at 50 Hz.
It is a short **2.82 s** sample, already compressed. The first row
counts the actual input JPEG files; it does not re-encode them using
the bridge. Each AVC profile encodes the decoded pictures using
libx264 `veryfast`, `zerolatency`, one thread, closed GOP, one reference,
no scene-cut insertion, lookahead or B pictures. The tool checks each
packet's key flag, total bytes and decoded frame count. Luma PSNR pools
squared error across all angles; worst is the single worst picture.
It measures additional loss relative to decoded JPEG, not original
camera fidelity, chroma quality, or whether an operator can see the ball.

`g10-spread` means that after the common initial picture, key pictures
fall on ticks `floor(camera × 10 / 8)` modulo 10. No camera timestamp
moves. The FIFO model enqueues each eight-angle set together every 20 ms,
retains backlog and counts sets whose last bit takes at least 20 ms from
release at 25 or 50 decimal Mbit/s. It charges the simultaneous startup
burst. There is no packet overhead, retransmission, encryption, encoder
time, propagation, other traffic or decoder. It is an optimistic payload
screen; `zerolatency` is an encoder setting, not a latency measurement.

### Local paced loopback

```sh
/tmp/opencode/proxy-rate --pace 1500 450 141 "$dir"/{wide,isolation,backboard,baseline,corner,overhead,right,tight}-%d.jpg
```

Eight persistent FFmpeg processes, each with one x264 thread and a
local loopback decoder (`-dec 0:0`), take predecoded YUV pictures on
the same 20 ms clock. The Rust client checks sequential PTS and DTS,
duration, byte count and frame count on the decoded `framecrc` output.
Timing ends at the last of eight complete reports, including local pipe
and checksum overhead. Exclude the first 50 and final five turns to
avoid process startup and end-of-stream flush. The 141-frame clip loops.
No resizing, MXL, network, SSH, GPUI or HQ workload runs in this test.

At CRF 23, GOP 10, all 1,500 sets finished inside 20 ms in each
configuration on the Ryzen 7 3700X. Simultaneous refresh took
2.939 / 5.304 / 6.400 ms median / p95 / peak, spread refresh took
3.997 / 5.097 / 5.735 ms. Spreading refresh puts an expensive picture
on more ticks. Its main benefit here is smaller link bursts, not faster
typical CPU processing. Do not add these percentiles to the FIFO results
as if they were a measured end-to-end distribution.
An additional 100-set smoke check overlapping desk work missed one
simultaneous-mode set (26.295 ms, seventh angle, phase 5) and no
spread sets. This does not isolate the cause; local timing is not a
hard guarantee even before adding transport.

### Separate decoders behind a shared rate limit

```sh
/tmp/opencode/proxy-rate --wire 1500 25 450 141 "$dir"/{wide,isolation,backboard,baseline,corner,overhead,right,tight}-%d.jpg
```

Here `25` is a **simulated** shared 25 Mbit/s payload link. Each encoder
flushes packets into a separate NUT stream over a local pipe. Eight
forwarders reserve time on one serialization clock in chunks of at most
1,400 bytes. Each waits until its reserved finish to write to its own
decoder pipe. This interleaves busy cameras without letting a single
stream reserve a whole GOP. Pipe backpressure, thread wakeups and
demuxing cost real time. The framing is experimental, not a proposal
to put NUT in MXL or use it as the desk protocol.

Each of eight independent decoders must produce the full picture count
with 1/50 time base, sequential presentation and decode indices, unit
duration, expected byte size and a parseable frame checksum. Checksums
are not compared to the lossy encoder input. The same last-of-eight
deadline includes feeding, encoding, shaping, decoding and receiving
the report. `first_set_us` is separate; `stream_mbps` includes NUT
framing, startup and tail, averaged over the nominal source duration.
Late counts by phase use the original tick modulo ten. Camera counts
can overlap on a single late set. The simulation adds no propagation,
loss, retransmission, IP headers, SSH, competing traffic or display.

| Shared Mbit/s | Refresh | First set ms | Warm median / p95 / peak ms | Warm sets ≥20 ms / 1,500 |
| ---: | --- | ---: | ---: | ---: |
| 25 | Together | 44.644 | 5.046 / 28.244 / 30.148 | 150 |
| 25 | Spread | 46.426 | 7.916 / 9.837 / 15.021 | 0 |
| 50 | Together | 26.621 | 3.599 / 15.620 / 16.946 | 0 |
| 50 | Spread | 26.247 | 5.851 / 7.449 / 9.580 | 0 |

**At 25 Mbit/s every simultaneous refresh was late** and no other
warm set was late. The two streams cost almost exactly the same in
aggregate (6.011 vs 6.013 Mbit/s). Spreading traded a higher median for
about 18 ms less p95 at that rate. Even doubling bandwidth did not
deliver the **first** complete set in 20 ms. Start receivers ahead of
use and visibly confirm fresh advancing pictures before enabling a
camera workflow. A warm 15 ms peak is only 5 ms away from the budget
before any actual WAN path or display work.

### Sharing the link with delayed output

```sh
/tmp/opencode/proxy-rate --share 1500 40 450 141 "$dir"/{wide,isolation,backboard,baseline,corner,overhead,right,tight}-%d.jpg
```

Keep the eight real encoder/decoder pairs with spread refresh. Now add
the **synthetic** 24 Mbit/s programme and returns example to the same
FIFO: 60,000 bytes every 20 ms. Compare queuing all those bytes at
the tick, pacing 3,000 bytes every millisecond, and queuing the whole
batch 8 ms into the tick. Background releases use their nominal time,
even if no proxy forwarder was runnable then. There is no background
codec, real programme, network stack or packet overhead. The FIFO
models already queued competing bytes, not a preemptive link.

The last column measures background serialization from the **original**
tick, including warmup and tail (1,555 releases). The proxy columns
measure 1,500 warm sets. At 40 Mbit/s the competing batch takes 12 ms
on its own: a release at +8 ms cannot finish **before** +20 ms. Only
shift output whose receiver has explicitly budgeted that extra time.
Keep time-critical returns separate if they cannot tolerate it.

| Link Mbit/s | Competing release | Proxy median / p95 / peak ms | Proxy sets ≥20 ms | Other peak ms / count ≥20 ms |
| ---: | --- | ---: | ---: | ---: |
| 40 | At tick | 16.791 / 18.245 / 21.280 | 4 | 13.982 / 0 |
| 40 | Every ms | 9.858 / 12.850 / 19.583 | 0 | 24.331 / 3 |
| 40 | +8 ms | 6.284 / 7.899 / 23.312 | 5 | 22.141 / 1,555 |
| 50 | At tick | 13.791 / 15.039 / 20.372 | 1 | 11.196 / 0 |
| 50 | Every ms | 7.477 / 9.612 / 14.406 | 0 | 22.504 / 2 |
| 50 | +8 ms | 5.843 / 7.460 / 19.820 | 0 | 19.327 / 0 |

Each trial carried the same 23,375,327 proxy stream bytes (6.013
Mbit/s). On 50 Mbit/s the +8 ms offset recovered nearly the uncontended
proxy p95 of 7.449 ms, but left only **180 µs** at the peak. A single
slow camera can still get stuck behind a full batch. For a delayed
outbound feed test paced release first: it had the lowest proxy peak
at both rates. Allow for the output queue in its presentation budget
and measure the receiver separately. First complete proxy sets still
took 64.6–69.3 ms at 40 and 41.9–47.6 ms at 50. A 10–30 second HQ
deadline buys scheduling freedom, not additional sustained bandwidth.

### Joining without earlier pictures

Replace `--pace 1500` with `--rejoin` to split the CRF 23 spread
bitstreams at the reported key packets. Each group starts a **fresh**
decoder without any earlier bytes. Compare its full raw Y, Cb and Cr
output with the same range of the uninterrupted decode. The test checks
random access, not packet-loss detection or recovery time on a network.
All 1,128 pictures matched for each profile: 120 fresh decoders at
GOP 10 and 53 at GOP 25, including the short groups at the ends.

## What would a dedicated Programme confidence path need?

Use a [seven-lane rehearsal](eight-camera.md#five-minutes-with-a-bounded-programme-return)
with all independent Programme JPEGs received. This separate FIFO
contains **only** that return. No camera tiles, outbound contribution
or competing packets. It models the time until the last bit leaves
the link, starting from the original presentation tick. A return
already late locally cannot be rescued by infinite link speed.

```sh
rustc --edition 2024 -O research/return-rate.rs -o /tmp/opencode/return-rate
set -o pipefail
jq -r '.grade.programme.monitor.turn_us | to_entries[] |
       [.key, .value[2], .value[3]] | @tsv' seven.json |
  /tmp/opencode/return-rate 14988
```

Supply the expected picture count (input turns minus twelve). The
screen requires every completion, in order, with nonzero bytes. It
uses the measured release of each JPEG, not a fixed encode delay or
mean picture size. It keeps unfinished service across ticks. Compare
payload only with an illustrative 80 extra bytes for every 1,200 bytes
of payload or part thereof. This is a sizing assumption, not a trace of
SSH, RTP or any specific wire format. Rate is decimal Mbit/s. Count
an exact deadline hit as late before rounding peak time up to µs.

The 17, 14 and 12 ms columns of the experiment leave 3, 6 and 8 ms
respectively within one 20 ms interval for propagation, decoding and
display. These allowances are hypothetical. A 40 ms budget instead
permits a second interval. `local` means at least one JPEG was still
unavailable at the chosen deadline; `>1000` means none of the screened
whole link rates passed. Neither case permits reporting a feasible
minimum. This screen does not inspect the picture content or establish
that the production was successful.

For a check independent of FIFO simulation, when the deadline is at
most one turn, every successful send must finish before the following
turn starts. A passing trace therefore has no carry into the next
turn. With `b` bits and `s` positive microseconds left at release,
the minimum whole Mbit/s is `floor(b / s) + 1`. Take the maximum
over pictures. The `+1` matters even on exact division. This shortcut
does **not** work at 40 ms: an earlier picture may still occupy the
line when its successor arrives.

### Measured releases, simulated delivery

Each five-minute trial below had 14,988 returned pictures. Payload
averaged 6.258 Mbit/s, or 6.693 with the illustrative overhead. The
table uses overhead and gives **minimum whole Mbit/s** for every
picture to finish strictly before the indicated time:

| Trial | 40 ms | 20 ms | 17 ms | 14 ms | 12 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10 s, immediate +8 ms | 8 | local | local | local | local |
| 30 s, +2:12 ms, original | 8 | 21 | 34 | 109 | local |
| 10 s, +2:12 ms, paired loads | 8 | 22 | 37 | 143 | local |
| 30 s, +2:12 ms, paired loads | 8 | 20 | 40 | local | local |

On the two paired-load traces, **25 Mbit/s** met the 20 ms wire
deadline for every picture but left just 1.139 and 1.320 ms at the
peaks. Reserving 3 ms for everything after transmission produced
15 and 10 misses. At **50 Mbit/s** both cleared 17 ms, peaking at
15.910 and 16.393 ms. Test that rate for a dedicated return with
a small downstream budget; don't infer a 20 ms display guarantee.
With a 6 ms reserve the second trace cannot pass even on an idle
line: source 12980 was not encoded until +14.106 ms. The earlier
immediate +8 ms trial similarly had a JPEG at +21.364 ms.

All four long traces and six shorter phase comparisons were checked
against an independent absolute-time FIFO at 10/25/50/100 Mbit/s and
the one-turn formula above. The wire estimate excludes retransmission,
packet loss, other streams and subscription/request overhead.
