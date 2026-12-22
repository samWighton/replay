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
