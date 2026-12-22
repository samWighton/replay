# Colour processing

`replay-processing` is an independent CPU reference implementation for a
subset of [SMPTE ST 2136-10:2026](https://smpte.io/doc/st2136-10/20261116-pub/).
It reads the first uncompressed picture on stdin and writes one picture
on stdout. The result is separate from the captured media. This path makes
no real-time throughput claim.

```sh
cargo run --offline --locked --release -p replay-processing --example mono > /tmp/opencode/mono.clf
cargo build --offline --locked --release -p replay-processing
target/release/replay-lut /tmp/opencode/mono.clf < input.v210 > /tmp/opencode/mono.v210
```

Use tightly packed 1920×1080 v210 (5,529,600 bytes), not a MOV file.
The demonstration cube removes colour using BT.709 luma coefficients.
Diagnostics go to stderr. XML parsing and cube preparation happen before
reading the picture.

Supported: `Live_Broadcast_LUT33`, BT.709 primaries, transfer and coding
both ways, narrow input and output only. Validate the mandatory noClamp
Range pair but skip their scaling per Annex B. Interpolate co-sited
chroma to 4:4:4, convert to R′G′B′, sample the blue-fastest cube using
tetrahedral interpolation, convert back and low-pass chroma with a
centred 1:2:1 filter before decimation. Clamp cube coordinates to its
domain; keep footroom and headroom inside that domain. Apply `noClip`
(0–1023) or `sdiClip` (4–1019) after filtering. Even identity processing
can change sharp chroma edges; true bypass should copy bytes.

This is not a schema validator or a complete profile implementation.
Other colour spaces, shapers, other clipping modes and full-range video
are outside this path. The caller must know the input range. XML is
limited to 4 MiB and 8,192 nodes; DTDs are disabled.

## An independent MXL function

`grade` is a separate example process. It reads a validated 1080p50
BT.709 narrow SDR Flow and creates a private output domain in `/dev/shm`.
Two downstream readers can compare the original with the grade at exactly
the same absolute Grain index:

```text
                          ┌─ byte-for-byte relay (same Flow UUID)
external MXL → exact read ┤
                          └─ CLF transform → new Flow UUID, parent = original
```

With the example CLF above and a running producer, take the domain and
one video Flow ID from its `--input` line. For instance, use the wide
angle from the [practice producer](../tools/virtual-basketball-camera-generator/).

```sh
cargo build --offline --locked --release -p replay-app --example grade
target/release/examples/grade "$domain" "$flow" /tmp/opencode/mono.clf 3
```

The final argument is how many ticks **behind the clock** to sample the
input. It must be positive and less than producer history. Allow another
768 MiB free in `/dev/shm` including headroom for a receiver. The
`grade_open` JSON line gives `domain`, `original`, `graded` and the
`process_list` ID. In another terminal, assign the first three to
`out`, `a` and `b`. Check definitions without starting recording:

```sh
target/release/replay inputs "$out" "$a" "$b" --lag 8
```

`grades` lists any advertised `replay:clf:process-list` tags and parent
Flow IDs. The tag is a local convention, not part of ST 2136-10. The
receiver's lag is measured **from the original tick**, not from the time
the transform completes. It must cover sampling and processing and fit
inside output history. Eight is illustrative, not a verified budget.

This is a sparse reference producer, not a continuous programme. It samples
at most one current candidate per turn, skips intervening ticks if behind,
and publishes neither picture for an unavailable input. The two commits
are sequential, not atomic; intersect coverage before comparing. A writer
error stops the example. Stop receivers before pressing Ctrl+C in `grade`;
the `grade_stop` report distinguishes published pairs, missing input and
skipped ticks. Its temporary domain is removed at normal shutdown.

To exercise the real MXL interfaces without a live clock loop or disk
recording, run `cargo test --offline --locked --release -p replay-app --example grade`.
The fixed-index test publishes pictures 100 and 102 and checks that both
output readers see a hole at 101.
