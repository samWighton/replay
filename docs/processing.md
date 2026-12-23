# Colour processing

`replay-processing` is an independent CPU reference implementation for a
subset of [SMPTE ST 2136-10:2026](https://smpte.io/doc/st2136-10/20261116-pub/).
It reads the first uncompressed picture on stdin and writes one picture
on stdout. The result is separate from the captured media. This path makes
no real-time throughput claim. See the [bounded CPU measurements](../research/frame-cost.md)
for serial and parallel row processing and proxy generation.

```sh
cargo run --offline --locked --release -p replay-processing --example mono > /tmp/opencode/mono.clf
cargo build --offline --locked --release -p replay-processing
target/release/replay-lut check /tmp/opencode/mono.clf
target/release/replay-lut /tmp/opencode/mono.clf < input.v210 > /tmp/opencode/mono.v210
```

Use tightly packed 1920×1080 v210 (5,529,600 bytes), not a MOV file.
The demonstration cube removes colour using BT.709 luma coefficients.
Diagnostics go to stderr. XML parsing and cube preparation happen before
reading the picture. `check` loads the complete cube without opening
media and prints the declared profile, transform ID and accepted code
ranges as JSON. A non-UUID name raises a warning rather than blocking
processing. This checks syntax, not uniqueness or provenance.

`short_decimals` counts array values written with fewer than six decimal
places in `[input LUT1D, LUT3D, output LUT1D]` order. An absent curve
counts as zero. This is an advisory check against the precision requirement
in clauses 7 and 8. It counts the position of the last supplied digit
after exponent scaling (`1e-6` has six places, `0.123456e1` has five).
It does not measure numerical accuracy. Short spellings trigger a warning
in preflight, processing receipts and desk comparison. Invalid or missing
samples stop loading with the zero-based curve index or `[R,G,B]` cube
coordinate and output channel.

The `labels` object in preflight and MXL grade receipts contains the
primary `description` and any `input_descriptor`, `output_descriptor`
and `keywords`, each with `language` and `text`. Following Annex C.5,
the first translation of each field is primary. A single untagged
instance defaults to English; repeated instances must all specify
`language`. The reader checks basic subtag syntax (63 bytes maximum
per language tag) and accepts 1–1,024 UTF-8 bytes of trimmed text per
instance. It does not verify registered language codes or translations.
The desk shows the primary description beside the ProcessList ID. Signal
conversion still uses the machine-readable characteristics in `Info`.

### Compare a picture on the desk

After [building the desk](running.md), compare the first picture in a
raw file against the same picture processed through the LUT:

```sh
target/debug/replay-desk --compare /tmp/opencode/mono.clf input.v210
target/debug/replay-desk --compare /tmp/opencode/mono.clf input.v210 --png > /tmp/opencode/comparison.png
target/debug/replay-desk --compare /tmp/opencode/mono.clf input.v210 --waveform > /tmp/opencode/scope.png
target/debug/replay-desk --compare /tmp/opencode/mono.clf input.v210 --vectorscope > /tmp/opencode/chroma.png
```

The original is on the left. `--png` exports the same two 320×180
thumbnails without opening a window and sends full-frame 10-bit component
extrema to stderr. For the monochrome example both output chroma ranges
should read 512–512. Each thumbnail pixel averages a 6×6 block and maps
studio black and white to display black and white. Use the extrema to
check headroom and footroom that the thumbnails cannot show.

`--waveform` exports the desk's Y′ scopes in the same left/right order.
Each column combines six adjacent picture columns across all 1,080 lines.
The vertical axis covers code 0 at the bottom through 1023 at the top,
with guides at 64 and 940. Brighter green means more samples on a
logarithmic scale. Amber means at least one sample outside 64–940,
even when it shares a display bin with nominal samples. This is a
narrow-range guide independent of the LUT's selected clipping mode.

`--vectorscope` plots all 1,036,800 co-sited Cb/Cr pairs per picture.
Cb increases to the right and Cr upwards, with equal scale on both axes.
Neutral `(512,512)` sits at the crosshair. The six coloured boxes mark
75% BT.709 colour bars. Green brightness indicates sample density on a
logarithmic scale. Amber marks any pair with either code outside 64–960,
even if other samples in the display bin are nominal. The monochrome
output should collapse to the centre; a colour cast shifts the neutral
cluster. The boxes are references, not gamut boundaries.

### Correct a known colour cast through MXL

Start with one narrow BT.709 v210 picture. The `balance` example makes two
distinct LUT33 ProcessLists. The first simulates a warm camera by scaling
R′, G′ and B′ about code 64 by 1.08, 1.00 and 0.82. The second applies
the reciprocal gains. These are fixed code-space corrections for this
specific mismatch, not automatic white balance. Each file's `inverseOf`
attribute identifies the other ProcessList. `replay-lut check` and the
MXL example report that link as `inverse_of`; it never triggers a second
transform automatically.

```sh
cargo build --offline --locked --release -p replay-processing --example balance
cargo build --offline --locked --release -p replay-app --example grade
target/release/examples/balance cast > /tmp/opencode/cast.clf
target/release/examples/balance correct > /tmp/opencode/correct.clf
target/release/replay-lut /tmp/opencode/cast.clf < input.v210 > /tmp/opencode/warm.v210
target/release/examples/grade --still /tmp/opencode/correct.clf < /tmp/opencode/warm.v210 > /tmp/opencode/corrected.v210
target/release/replay-lut /tmp/opencode/correct.clf < /tmp/opencode/warm.v210 | cmp - /tmp/opencode/corrected.v210
target/debug/replay-desk --compare /tmp/opencode/correct.clf /tmp/opencode/warm.v210 --png > /tmp/opencode/balance.png
```

`--still` creates two temporary MXL domains in `/dev/shm` with four-Grain
histories. It publishes the warm picture at fixed index 100, runs the same
relay and grade as the live example, verifies the unchanged relay byte for
byte, and writes the downstream graded reader's picture to stdout. The JSON
receipt on stderr identifies the two Flows and ProcessList. No recorder or
running camera is needed. `cmp` checks the MXL result against direct
processing. Comparing against the pre-cast input instead can show differences
from rounding, clipping and repeated 4:2:2 chroma filtering.

To pass the intermediate warm picture over MXL too, explicitly request
both stages:

```sh
target/release/examples/grade --pair /tmp/opencode/cast.clf /tmp/opencode/correct.clf < input.v210 > /tmp/opencode/pair.v210
cmp /tmp/opencode/pair.v210 /tmp/opencode/corrected.v210
```

`--pair` requires distinct ProcessList IDs with reciprocal `inverseOf`
links (exact string matches). The links identify the intended pair, not
a guarantee of mathematical inversion. The second function reads the
first one's graded Flow at Grain 100 and publishes a new Flow in a third
domain. Each stage checks the relay's definition and bytes, the graded
Flow's parent and ProcessList tag, and the downstream component limits.
The `grade_pair` receipt contains both `stages` in order; the first
`graded` UUID is the second `original` UUID.

`from_original.intermediate` compares the second stage's MXL input to
the original picture. `from_original.final` compares the final downstream
picture to that same original. Reproduce each comparison offline:

```sh
target/release/replay-lut diff input.v210 < /tmp/opencode/warm.v210
target/release/replay-lut diff input.v210 < /tmp/opencode/pair.v210
```

Each array is ordered Y′, Cb, Cr. `changed` counts samples with any
difference, `over_one` counts differences greater than one code value,
and `mean_abs` and `max_abs` give absolute differences in 10-bit codes.
`bias` gives the signed mean (candidate minus reference). A positive
Y′ bias indicates a brighter picture on average. Opposite errors can
cancel in `bias` while `mean_abs` remains large. Means include unchanged
samples. Component statistics and the heatmap ignore padding. The
separate `padding_words_changed` field counts 32-bit words where either
of the two high bits differs, once per word. `change_kind` is `identical`,
`samples_only`, `padding_only` or `samples_and_padding`. Check both
the mean and the maximum: even when the average chroma error falls below
one code value, sharp edges can still differ after repeated filtering.

### Locate correction differences

```sh
target/debug/replay-desk --diff input.v210 /tmp/opencode/pair.v210
target/debug/replay-desk --diff input.v210 /tmp/opencode/pair.v210 --png > /tmp/opencode/difference.png
```

Left to right: reference, candidate, peak absolute difference across all
components in each 6×6 block. Dark means unchanged, blue 1, teal 2–4,
amber 5–16 and red 17 or more code values. One changed sample is enough
to colour a block. Use pictures from the same source instant: this tool
compares the first frame of each file without temporal alignment.

`--png` writes the comparison strip and sends the `replay-lut diff`
report to stderr. `peak_xy` in that report and in `grade --pair` gives
the first location of each maximum, or null for an unchanged component.
`peak_codes` gives `[reference, candidate]` at that same location, or
null. For `--verify-grade`, the reference is the recomputed grade and
the candidate is the actual published picture.
Coordinates start at (0, 0) in the upper left of the full 1920×1080
picture. Chroma positions use the co-sited even luma column.

### Try both optional LUT1D stages

The `tone` example uses a shared nine-point contrast curve before the
monochrome cube. Three independent five-point output curves then give
shadows a cool tint and highlights a warm tint.

```sh
cargo run --offline --locked --release -q -p replay-processing --example tone > /tmp/opencode/tone.clf
target/release/replay-lut check /tmp/opencode/tone.clf
target/release/examples/grade --still /tmp/opencode/tone.clf < input.v210 > /tmp/opencode/tone.v210
target/debug/replay-desk --compare /tmp/opencode/tone.clf input.v210 --png > /tmp/opencode/tone.png
```

`check`, `grade_open` and `grade_still` report `curves` in input/output
order. `[[9,1],[5,3]]` means nine shared samples before the cube and five
RGB triplets afterwards. A null entry means the stage is absent. The
comparison window shows the chain alongside the ProcessList ID.

### Try a 65³ broadcast LUT

The `highlights` example progressively reduces saturation above the
midpoint of nominal BT.709 luma, reaching neutral at nominal white.
It uses the clause 8 `Live_Broadcast_LUT65` profile. The parser checks
that the declared profile matches the cube dimensions and sample count.
The processor uses all 274,625 RGB triplets directly.

```sh
cargo run --offline --locked --release -q -p replay-processing --example highlights > /tmp/opencode/highlights.clf
target/release/replay-lut check /tmp/opencode/highlights.clf
target/release/examples/grade --still /tmp/opencode/highlights.clf < input.v210 > /tmp/opencode/highlights.v210
target/debug/replay-desk --compare /tmp/opencode/highlights.clf input.v210 --png > /tmp/opencode/highlights.png
```

The desk displays the cube size in its processing chain. Preflight and
MXL grade receipts include the profile URI for each transform.

### Select RGB 4:4:4 input and output ranges

The offline `rgb` command takes `FILE.clf BITS INPUT_RANGE OUTPUT_RANGE`.
Use one 1920×1080 BT.709 SDR R′G′B′ image, interleaved in that order,
with each code right-aligned in a little-endian 16-bit word. The frame
is 12,441,600 bytes at all three supported depths (10, 12 and 16).
Unused high bits must be zero. For example, `rgb48le` uses 16 bits:

```sh
target/release/replay-lut rgb /tmp/opencode/mono.clf 16 full full < input.rgb48le > /tmp/opencode/mono.rgb48le
target/release/replay-lut rgb /tmp/opencode/mono.clf 12 full narrow < input.rgb12 > /tmp/opencode/mono.rgb12
```

Annex B selects each outer Range independently. Full input maps black
and white to 64/1023 and 940/1023 before the LUT chain. Full output
reverses that scaling afterwards. Narrow signals skip the corresponding
Range and use power-of-two scaling: nominal black/white are 256/3760
at 12 bits and 4096/60160 at 16 bits. Table 2 clipping applies to each
colour channel. Full output accepts `noClip` or `sdiClip` only. The JSON
receipt on stderr reports the inclusive code limits. The raw format is
for offline interchange; MXL still carries narrow 10-bit v210.

### Processing limits

Supported: `Live_Broadcast_LUT33` and `Live_Broadcast_LUT65`, BT.709 primaries, transfer and coding
both ways. For v210, use narrow input and output only. Validate the mandatory noClamp
Range pair but skip their scaling per Annex B. Interpolate co-sited
chroma to 4:4:4, convert to R′G′B′, apply the optional input curve,
sample the blue-fastest cube using tetrahedral interpolation and apply
the optional output curve. Each LUT clamps its input coordinates to
0–1, including footroom and headroom inside that domain. Convert back and
low-pass chroma with a centred 1:2:1 filter before decimation. Apply the declared
clipping after filtering (ST 2136-10 tables 2 and 3). Signal characteristics
must follow the sequence in Figure 3 and use the default SMPTE Labels
Register scope in Figure 4, either implicit or explicit.

| OutputVideoSignalClipping | Y′ | Cb and Cr |
| --- | --- | --- |
| `noClip` | 0–1023 | 0–1023 |
| `sdiClip` | 4–1019 | 4–1019 |
| `narrowClip` | 64–940 | 64–960 |
| `ebur103Clip` | 20–984 | 4–1019 |

Even identity processing
can change sharp chroma edges; true bypass should copy bytes.

### Choose an offline fault picture

By default `replay-lut` stops on a CLF load or processing error without
writing a picture. For the Annex D choices, try a deliberately empty CLF:

```sh
target/release/replay-lut --on-error bypass /dev/null < input.v210 | cmp - input.v210
target/release/replay-lut --on-error black /dev/null < input.v210 | target/release/replay-lut levels
```

`bypass` copies the packed input unchanged; `black` writes neutral studio
black (Y′ 64, Cb and Cr 512). A successful fallback exits zero and emits
a `lut_fault` JSON warning on stderr with `action` and `cause`. Both
require a complete input picture. A short read or output error still
fails. The raw pipe assumes BT.709 narrow v210 and carries no signalling.
These options apply only to the offline filter.

### Verify an actual published grade

Route the relay and its graded Flow to different buses, in either order,
with both showing the same source tick. On a dual-input session with
grade metadata, the desk shows **Grade pair aligned** with the parent
and graded buses and absolute Grain indices, or the reason comparison
is unavailable. This checks publication metadata only. The live view
can advance before capture, so check the saved pair too. Snapshot PNG
exports print the alignment to stderr. Save both pictures together:

```sh
target/release/replay snapshot "$session" > /tmp/opencode/buses.rpl
target/debug/replay-desk --verify-grade "$clf" /tmp/opencode/buses.rpl --json
target/debug/replay-desk --verify-grade "$clf" /tmp/opencode/buses.rpl --png > /tmp/opencode/verified.png
```

The desk uses the two **published** pictures. It requires a direct parent
relationship, matching source ticks and the supplied ProcessList ID.
When present, profile and clipping tags must agree with the CLF. Missing
pictures, deliberate black and substitutions cannot be verified. Pass
`-` instead of a path to read the snapshot from stdin.

Without a flag the window shows the locally recomputed grade, the
published grade and a difference map. `--png` exports that strip even
on a mismatch. `--json` emits a receipt including absolute source and
output Grain indices, Flow IDs and component differences; it exits
nonzero on a mismatch. `first_different_byte` is zero-based within the
v210 picture, or null for a byte match. Padding differences alone can
fail byte comparison without changing any component. In that case the
map stays dark and `difference.change_kind` is `padding_only`. A match establishes
agreement with the local processor for this picture only.

### Check a published picture

```sh
target/release/replay picture /tmp/opencode/last.rpl programme | target/release/replay-lut levels
```

`levels` reads one v210 picture. `extrema` lists inclusive minimum and
maximum codes for Y′, Cb and Cr. Each `outside` entry gives `[below, above]`
counts in that same order. A 1080p 4:2:2 frame has 2,073,600 luma samples
and 1,036,800 samples of each chroma component. These are code excursions,
not counts of pixels changed by a LUT or a gamut compliance test.

The desk shows totals outside nominal narrow range and flags samples
outside SDI range in amber. `grade --still` reports both `input_levels`
and `output_levels`, checking the actual downstream MXL picture against
the declared clipping mode before writing it. For example, a highlight
at Y′ 1004 exceeds narrow and EBU R103 limits but is allowed by `sdiClip`.

### Scope

This is not a schema validator or a complete profile implementation.
Each optional LUT1D must be 32f with linear interpolation, 2–65,536
entries and either one shared channel or three RGB channels. Half-domain,
raw-half and hue-adjusted curves, other colour spaces and full-range v210
are outside this path. The caller must know the input range. XML is
limited to 16 MiB and 8,192 nodes; DTDs are disabled.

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

Replay schedules from the most recent elapsed TAI boundary. At 50 Hz
this is `floor(TAI nanoseconds / 20,000,000)`. The SDK's nearest-index
conversion can point to the next Grain from +10 ms onward. Using that
index for dispatch could start a read early or discard a still-valid
publication. Replay uses the SDK TAI clock directly for this calculation.
The recorder's tick loop waits on the absolute boundary with `until`.

The final argument is how many ticks **behind the clock** to sample the
input. It must exceed the input's declared publication offset (zero by
default) by a positive number of ticks no greater than producer history
minus two. One slot holds the head; the SDK reserves another for the
writer. Allow another
768 MiB free in `/dev/shm` including headroom for a receiver. The
`grade_open` JSON line gives `domain`, `original`, `graded` and the
`process_list` ID. In another terminal, assign the first three to
`out`, `a` and `b`. Check definitions without starting recording:

```sh
target/release/replay inputs "$out" "$a" "$b" --lag 8
```

`grades` lists advertised `replay:clf:process-list` tags and parent
Flow IDs. The grade producer also sets `replay:clf:profile` to the SMPTE
profile URI and `replay:clf:output-clipping` to the exact
`OutputVideoSignalClipping` token. These tags are local conventions,
not part of ST 2136-10. Preflight, grade receipts, `inputs` and monitor
use `clipping` for the token. Unknown or ambiguous tags are omitted.
The probe and monitor include `profile` only for a single recognized URI;
the desk shows LUT33 or LUT65 accordingly. Older tagged Flows still show
their ProcessList ID without a cube-size claim.

For saved `.rpl` pictures the desk checks each **present** publication
against its camera's declared clipping limits. It counts individual
Y′, Cb and Cr samples outside those limits and highlights violations in
amber. PNG and waveform exports print the count to stderr. Planned black
and black substitution have no camera picture to check, even when the
miss identifies a graded input. A zero count confirms only the code
limits, not the identity or correctness of the transform.

`status.input_grades` and `monitor.inputs[].grade` report the metadata
read at startup. The desk matches the parent UUID against the configured
Flows and labels a match A or B. A missing tag means unknown processing
history. A present tag with ambiguous or invalid metadata shows unavailable
fields: the live view expects one distinct parent UUID and a single
nonblank ProcessList ID of at most 256 UTF-8 bytes without control characters.
These are producer declarations, not proof of which transform ran.

The receiver's lag is measured **from the original tick**, not from the time
the transform completes. The relay and grade keep the input's upstream
Source UUID when declared, its original Grain indices and its nominal
publication offset. The grade receives a new Flow UUID. The downstream
sampling slack must cover input sampling and processing and fit inside
output history. Eight is illustrative, not a verified budget.

For example, with the practice producer at `--hq-lag 50 --burst-b 4`,
let it warm up for a little over a second. Pass `54` to `grade` for
camera B. Inspect the resulting pair with
`replay inputs "$out" "$a" "$b" --offset 50 --lag 58 --sample 150`.
This leaves four ticks between grade input and receiver sampling.
Both Flows should name the same `input_sources` UUID. They are two
renditions of one camera, not two independently captured angles.
The serial reference path is too slow for continuous output here:
in a local LUT33 trial it published 45 pairs and skipped 119 indices
over 164 source periods. It reported zero missing inputs on attempted
reads. The downstream probe completed every pass inside 20 ms but
found gaps on both Flows. Sampling later cannot restore skipped work.

### Compare the processor with the paired input

Run two probes **concurrently**. Use the original producer domain for
the first and the processor's domain for the second. For example,
with the offsets above and a running grade on B:

```sh
replay inputs "$domain" "$A" "$B" --offset 50 --lag 54 \
  --proxies "$PA" "$PB" --current-wait --sample 1500 > inputs.json &
probe=$!
replay inputs "$out" "$a" "$b" --offset 50 --lag 58 --sample 1500 > receiver.json
wait "$probe"
replay-desk --pipeline --inputs inputs.json --graded receiver.json
```

A failed availability check can still emit a useful report. Save both
outputs. The first probe starts near source time, the second in history:
their frame zeroes generally differ. The desk aligns the common absolute
Grains, requires matching Source, original Flow, child parent and offset,
and rejects clock overruns. It shows availability only within the overlap.
**M** visits incomplete sets. A grade seen on the diagnostic follow-up
does not pass its first check. A relay miss and a grade miss together
do not identify a transform failure. Check `grade_stop` for skipped
indices and missing input before changing the receiver lag.

With a 29-second HQ offset, start the paired probe first and allow
the source to warm up before starting the processor and receiver.
Use lags 1454 and 1458 respectively. Starting both probes together at
that offset leaves only about a second in common for 1,500-frame probes.

To test whether extra receiver time helps, start two receiver probes
against the **same running processor** at different lags, e.g. 55 and
58 for the one-second example. Include the paired input probe as above.

```sh
replay-desk --pipeline --inputs inputs.json --graded near.json --later far.json
```

Press **L** or click the lag beside the complete-set count or the
comparison line to switch receiver lag while keeping the same absolute
Grain selected. Hover to identify a frame and Grain without moving the
selection. The final page uses the same time scale as earlier pages.
**M** follows the active
receiver's incomplete sets. The comparison includes only the three-way
intersection and checks the full ProcessList ID and grade Flow, not the
abbreviated label. It counts complete sets gained, lost and incomplete
at both lags. A proxy miss counts at both lags even when the grade
arrives. When a current proxy missed but both proxies passed the
+20 ms check, the diagnosis names each affected camera if HQ, relay
and grade also passed. Append `--json` to export these three lists of absolute Grains
and the two complete-set counts without opening a window.

Saved probes can include the previous, larger `maximum_lag`.
When the physical `history` counts are present, the inspector limits
its advice to the shortest count minus two, plus the publication
offset. A legacy sample beyond that limit keeps its measured results
but needs retesting before use. A later receiver cannot repair an
earlier camera miss.

### Parallel grading and bounded catch-up

Use `--bands 8 --catch-up 3` after the input lag to test faster
processing with bounded recovery. `--bands` (1–16, default 1) splits
one picture into independent groups of complete scanlines. Persistent
workers share the input and immutable transform. A fault on any row
withholds the entire grade; all workers must return the input before
the next read. While they work, the coordinator publishes the unchanged
relay from that same immutable input. Only one picture is in flight.
Once all bands succeed, the MXL writer copies their rows into one
Grain and commits it once. No intermediate assembled frame is needed.

To balance variable row costs, try `--bands 8:128` with the same
`--catch-up` setting. This keeps eight workers but divides the picture
into 128 bands of eight or nine rows each. A free worker claims the
next band without waiting for the coordinator. The workers can finish
out of order; the writer still receives the rows in raster order.
`--bands 8` retains fixed assignment, one band per worker. A parallel
configuration takes 2–16 workers and between that many and 128 bands.
The opening report distinguishes `workers` from `bands`. Output memory
still totals one packed picture, plus per-band and worker bookkeeping.

For an in-memory comparison, feed **eight** consecutive 1080p v210
pictures to the processing example:

```sh
cargo build --offline --locked --release -p replay-processing --example frame_cost
target/release/examples/frame_cost grade.clf --bands 8 < eight.v210
```

It checks all eight against the serial transform at each setting,
then times 40 grades cycling through the pictures. Fixed assignment
runs first and last. Timings include worker dispatch and completion
but exclude verification, MXL reads and publication.

`--catch-up` (0–8, default 0) allows starting an unattempted Grain
that many periods behind its scheduled sample. The sum of sampling
slack and catch-up together must leave at least two input history
slots. A slow turn can be
followed by back-to-back turns without queuing copies, retrying a
missing input or changing the original timestamps. Leave time to
render before the downstream sampler. For example, four ticks between
samplers allow 80 ms total, including any catch-up. `grade_stop`
reports `behind_at_start` (count of such starts), `peak_behind_ticks`
and `peak_pair_finish_us` from scheduled input sample to successful
publication of both pictures, including lateness. `peak_pair_grain`
names that input. For successful pairs only, `pair_work` counts elapsed
time from starting the read through both commits, and `pair_finish`
includes time already spent waiting to start. Each counter counts all
pairs reaching or exceeding its threshold (20, 40, 60 or 80 ms).
Do not sum the counters. Compare them with `skipped`, `missing_input`
and `relay_only`: a fast finish on the surviving pairs can hide holes.

`slowest_pairs` keeps at most 32 successful pairs by scheduled finish
offset, earliest Grain first on ties. `start_us` and `finish_us` are
relative to the input sampling boundary in TAI. The remaining offsets
use a monotonic clock starting immediately before the input read:
`read_us` ends after copying and checking the input, `relay_us` after
committing the original, `ready_us` when both the relay and grade
are ready, and `work_us` after committing the corrected picture.
With bands, rendering overlaps the relay; `ready_us - relay_us` is
only the remaining wait. Compare counters within one Grain. Receiver
availability still requires an independent probe of that Grain.

This is a sparse reference producer, not a continuous programme. It samples
at most one candidate per turn, skips ticks beyond its catch-up allowance,
and publishes neither picture for an unavailable input. It publishes the
unchanged relay first. If processing fails, the original remains available
and the graded Flow has a gap at that exact index. The two commits are
sequential, not atomic; intersect coverage before comparing. A writer
error stops the example.

Live `grade_fault` reports the first failed Grain and cause. The next
successful pair emits `grade_recovered` with both indices. Missing and
skipped inputs can intervene, so do not infer the number of failures from
the interval. `relay_only` counts processing failures cumulatively.
`grade_stop` also reports `published_pairs`, `missing_input`, `skipped`
and the first fault awaiting recovery (`unrecovered_fault`, otherwise null).

`grain_range` covers the processor's observation window `[first, next)`
in absolute MXL indices. `original_gaps` and `corrected_gaps` use the
recorder's gap fields: `gap_runs`, `consecutive_gaps`, `longest_gap`,
`last_gap_range` and `longest_gap_range`. Missing inputs and skipped
indices interrupt both outputs. A processing fault interrupts only the
corrected Flow. Adjacent gaps merge across causes, so `corrected_gap` on
`grade_recovered` can begin before `first_fault`. For example, with input
101 missing, 102–103 skipped, a fault on 104 and recovery on 105, the
original gap is `[101,104)` and the corrected gap is `[101,105)`.
These describe local publication, not downstream reception.

Stop receivers before pressing Ctrl+C in `grade`; its temporary domain
is removed at normal shutdown. `--still` and `--pair` require successful
processing before writing any picture to stdout.

To exercise the real MXL interfaces without a live clock loop or disk
recording, run `cargo test --offline --locked --release -p replay-app --example grade`.
The fixed-index test publishes pictures 100 and 102 and checks that both
output readers see a hole at 101.
