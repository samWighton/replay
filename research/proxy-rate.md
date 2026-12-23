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

### Joining without earlier pictures

Replace `--pace 1500` with `--rejoin` to split the CRF 23 spread
bitstreams at the reported key packets. Each group starts a **fresh**
decoder without any earlier bytes. Compare its full raw Y, Cb and Cr
output with the same range of the uninterrupted decode. The test checks
random access, not packet-loss detection or recovery time on a network.
All 1,128 pictures matched for each profile: 120 fresh decoders at
GOP 10 and 53 at GOP 25, including the short groups at the ends.
