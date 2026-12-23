# Two deadlines, one edit

The production objective is to let a team respond to the action immediately
while giving the final picture 10–30 seconds. The proxy must not wait for HQ,
and an HQ miss must never silently promote a proxy. The current desk's sampled
returns monitor replay buses; **they are not a low-latency contribution path**.
The [planner](../pipeline/src/lib.rs) is offline, separate from the running
two-camera scheduler.

## Choose a pipeline check

Start with the question, then open the relevant evidence with
`replay-desk --pipeline` and the arguments below. None of these views
sends edits to a running recorder.

| Question | Arguments | What to inspect |
|---|---|---|
| Would a longer delay help this edit? | [No arguments](#pipeline-rehearsal) | **L** compares timing settings in the simulator. Check missing HQ before applying a change. |
| Did the early picture and both originals arrive? | [`--inputs inputs.json`](running.md#external-mxl-inputs) | **M** finds an incomplete set. **R** opens a separate simulated cut when the sample is long enough and the probe kept time. |
| Did the processor publish that picture in time? | [`--inputs inputs.json --graded receiver.json`](processing.md#compare-the-processor-with-the-paired-input) | Compare the relay and grade at the same absolute Grain. Add `--later far.json` to switch between two measured receiver lags with **L**. |
| Did a timed revision meet its deadline? | [`--paced trial.json`](#inspect-measured-handoffs-and-proxies-together) | Inspect private handoff, proxy and clocked output separately. |
| Did a mixed eight-input trial keep up? | [`--window trial.json`](../research/eight-camera.md#inspect-an-eight-input-trial) | Click a fault count or the longest programme gap. A read-back black picture is still a failure. |

The two `trial.json` files come from different experiments. A successful
probe establishes local availability, not disk residency. A passing
simulation establishes feasibility under its assumptions, not a measured
timing guarantee. Keep the source index when comparing stages; report
positions can differ when probes started at different times.

## What the decision means

An operator cuts to Source B on the displayed source timestamp, not on SSH
receipt time. Resolve a presentation tick on the session clock. In a straight
10 s delay, source tick 100 is due at 600. Replay can map that same tick to
several presentation ticks. Capture the transform version effective at each
output tick, including changes with no cut. Resolve proxy and HQ through the
session's Source registry, retaining the same timestamp but distinct Flow
UUIDs. The planner assumes time-aligned pairs; a resampled proxy needs an
explicit mapping to original time first.

Treat every rendered result as private until publication. Check session,
decision revision, presentation, HQ Flow and timestamp, and immutable
transform identity before using it. A grade change invalidates speculative
output even if the angle never changed. Do not write speculative revisions
to a public Flow under the same timestamp. A new public rendition needs
its own Flow. Keep the production clock advancing by one Grain each 20 ms.
This follows the project's [MS-04 model](../CONTEXT.md); the budget and
edit protocol are application policy, not a requirement of MXL.

## Work backwards from the output

| Example deadline | Session tick | Owner |
|---|---:|---|
| Presentation | 600 | Clocked MXL publisher |
| Independent result ready | 599 | Renderer, reserving one tick for handoff |
| Encoded input resident | 596 | Storage, leaving three ticks for processing |
| Last safe read dispatch | 594 | Two ticks of read budget |
| Earliest allowed dispatch | 592 | Two ticks of optional extra lead |

The subscription is `[592,599)`, delivery due 596. Release input sooner if
the processor owns an independent copy. Revisions after 594 fail this cold
path; keep the old booking. Earlier edits still require actual capacity and
source availability checks. A reservation protects against eviction, **not**
against a late contribution, device failure or overcommitted compute.

Use long disk retention but short storage windows. The default eight read buffers
per Flow cannot hold a 500-picture delay. Keep speculative **results** in a
separate bounded pool. For 20 ticks ahead, budget 110.592 MB of completed
v210 pictures per output plus in-flight work and handoff. Prefer reusable
source-local stages before a cut; defer expensive angle-dependent composites
until likely to survive. Deadline work precedes speculation. Stop speculative
dispatch when a required read, proxy or output would lose its reservation.

### What happens when eight storage buffers must serve 20 ticks of lead?

The [handoff test](../pipeline/tests/handoff.rs) asks actual `Residency`
for 32 consecutive Grains with 20 ticks of eager lead, a synthetic two-tick
read and three ticks allowed for processing. Retaining each read until the
original render deadline delivers the first eight 20 ticks early, then
**only three ticks early** for the remaining 24. No disk slowdown is needed
to lose 340 ms of safety margin: the consumer is tying up the buffers.

When the sole consumer takes independent ownership immediately and revises
its subscription to remove that demand, **all 32** arrive 20 ticks early.
A separate disk hold preserves all originals through rolling overwrites;
the first picture can still be fetched again for a later recut. These are
simulated completion ticks, not NVMe measurements. A real processing function
must budget its copy or actual consumption time. If buses share a Grain,
remove only the finished consumer's demand and recompute the aggregate.

The [private result pool](../pipeline/src/renders.rs) takes preallocated
buffers from its caller. One pool belongs to one session and output.
The rehearsal uses frame indices as payloads and `ahead + 1` slots (the
extra one covers the picture due next). Workers return a unique lease on
success **or** failure. Cancelling a completed result frees it immediately;
cancelling work in progress retires its slot until the worker returns it.
A lost worker therefore reduces available capacity. Never manufacture a
replacement completion. A new pool cannot accept an old pool's lease.

Advance the pool clock before processing events. Invalidate the changed
suffix before collecting completions and handing off the next picture.
Handoff borrows the matching result for the exact tick, closes that output
even on a miss and forbids a second attempt. The downstream publisher must
finish copying before the borrow ends. This is not an asynchronous DMA
lease or evidence that a downstream consumer received the picture.

## Pipeline rehearsal

`cargo run --locked --manifest-path desk/Cargo.toml -- --pipeline`

Use **↑ ↓** to select a setting and **← →** or the chevrons to change it.
The diagram and model update together. **R** restores the default scenario.
No recorder, files, SSH or MXL endpoints are opened by the model.

1. Start at **Render ahead**. Press **↓** and step **←** through capacity.
   Compare **84**, **57** and **50 fps**. Note the first missed frame.
2. Press **↑** and reduce lead to zero. Compare the amber spans against
   the just-in-time row. A short bar means little time in reserve; amber
   means no completed render at handoff.
3. Reset. Switch **Edit** to Grade. Notice that the input stays on A but
   some renders are still discarded. Reduce **Edit notice** to two frames:
   the model refuses the edit and removes the previous result.
4. Reset and set **HQ arrival** equal to **Output delay**. Even 100 fps
   cannot make the deadlines. Increase the delay to recover.
5. Reset. Increase **Read time** to 180 ms. The new cut requires 11
   frames of notice. Press **Enter** to set that minimum and expose a separate
   problem: even after admission the eight read slots cannot sustain
   nine ticks per read at one picture per tick.

The chart runs from frame 0 to 199. Height shows how many ticks early each
result finished, blue before the edit and green after. Peak ready counts
completed results held ahead of handoff, excluding the one due now. Memory
is a payload estimate, not a measurement. The comparison rows keep all
other settings fixed.

**L · Compare lead and delay** tests all 51 settings from zero to 50 frames
in the background. It keeps the arrival trace, edit, return and worker
settings fixed. A candidate must preserve every picture delivered by the
current recipe, even when moving a miss elsewhere would reduce the total.
Among those candidates the desk chooses the fewest misses, then the
smallest lead. Press **L** again to apply that minimum. When every
picture can succeed, **H · Headroom** offers the smallest lead that
maximises the *worst* render margin across all 200 pictures, if different.
Compare the additional prepared frames against the spare milliseconds.
The margin is time before handoff, not extra edit notice. Changing the
recipe discards an obsolete result.

Below the comparison table, a separate test holds the **current** lead
fixed and tries every whole-second output delay from 10 to 30. Close
frame inspection with Esc to see it. It rules out new misses, minimises
total misses, then maximises the worst margin for a complete sequence.
Ties favour shorter delay. **D** applies the proposed delay alone.
This is a timing rehearsal: check retention and capacity separately on
the recorder. After changing one, compare again before changing the other.

If neither adjustment alone can deliver every picture, the desk looks
for a **combined fix**. **J** applies both settings in one undoable edit.
The search prefers the shortest passing whole-second delay. At that
delay it maximises the smallest margin, breaking ties with the lowest
lead. For example, try `DMFP1:10:500:1:0:100:12:cut:100:10`: ten seconds
is too short for HQ, but a longer delay alone still leaves no prepared
frames to bridge stalls. **L** then **J** selects 11 seconds and 19
frames. No timing change can recover a missing selected Grain.

```sh
replay-desk --pipeline --sweep | jq '.lead_sweep'
replay-desk --pipeline DMFP1:10:50:1:20:84:12:cut:100:10 --sweep | jq '.lead_sweep'
replay-desk --pipeline DMFP1:10:500:1:0:100:12:cut:100:10 --sweep | jq '.lead_sweep.joint_rescue'
```

`--sweep` extends the original recipe's JSON with `misses_by_lead` and
`new_misses_by_lead` indexed by lead, plus `best_lead` and `best_misses`.
`minimum_margin_ms_by_lead` uses `null` for any run with a miss. If no
lead delivers the full sequence, `margin_lead` is also `null`.
`delay_at_current_lead` contains all 21 delay results with `seconds`,
`misses`, `new_misses` and `minimum_margin_ms`. `best_delay_seconds`
is the separate delay recommendation. `joint_rescue` is `null` unless
both individual searches failed to deliver every picture and the combined
search found a passing `{seconds, lead, minimum_margin_ms}`.

The combined search skips delays too short to record, read, process
and hand off a selected picture. It also stops once every possible
arrival precedes even the earliest speculative read: another whole
second then shifts all work equally, including the interruption and
edit. This shortcut depends on the rehearsal's fixed 50 Hz clock,
whole-second delay steps and fixed arrival trace.

The default pair of 12-tick interruptions needs 12 frames at 100 fps
and 16 at 84 fps to avoid misses in these 200 simulated pictures. Both
minima leave at least one frame with **zero** spare time. At 19 and 23
frames respectively, the minimum margin reaches 140 ms. Each alternative
costs seven additional output slots (38.7 MB at 1080p v210). No further
lead improves the minimum in either rehearsal. A declared input
loss remains lost at every lead.

More lead can also hurt. In `DMFP3:10:50:8:20:57:9:grade:73:15:5:101`,
18 frames of lead delivers all 200; at 20 the grade change misses
frames 73 and 74. With read time increased from eight to nine ticks,
the original 20-frame lead misses 126. A 29-frame lead misses only 104
but introduces a new miss at frame 75. The comparison instead offers 27
frames, with 108 misses and no new ones. This overloaded case still
needs a shorter read time or a different pipeline.

Inspect frame 73 in the eight-tick case with **M**. At lead 20 the
original render had already taken the input. Changing the grade at tick
558 needs the same HQ Grain again. It becomes resident at 566, but
the second interruption blocks both remaining start opportunities
(566 and 567). Frame 74 never gets its input by the deadline. At lead
18 the input for 73 is still available when the edit lands and the
revised worker starts at 558. The JSON records `superseded_start` and
`superseded_hq_flow` for discarded jobs. `capacity_wait` and `pool_wait`
count eligible ticks **after residency** without a worker start or a
private result slot, respectively. They exclude time waiting for reads.

### Can the processor reuse an input after a grade change?

Set **Retain HQ inputs** to one, then two. In the same frame-73
rehearsal, two immutable input slots (11,059,200 bytes of v210 payload)
reduce the simulated misses from two to zero. One slot retains only
frame 74 and leaves one miss. With both, the revised jobs start at 558
and finish at 563. The invalidated renders are still discarded.

```sh
replay-desk --pipeline DMFP4:10:50:8:20:57:9:grade:73:15:5:101:2 --json
```

`DMFP4` appends a processor input count (1–16) to the DMFP3 fields.
Use return frame 200 for no return. Off uses earlier codes. The model
keeps the last N actual starts in the same fixed processor history as
the recut example, in dispatch order,
including starts beyond the insert. Only exact production Flow and
timestamp matches may skip the second storage read. `reused_input`
marks each hit; `resident` then means available from the processor at
edit time. A hit stays pinned until consumed or expired. A cut to B
cannot borrow A, and admission still assumes cold reads.

This is a single-edit simulation, not a live cache. It assumes immutable
input references can be shared with an outstanding worker. It does not
charge extra copy bandwidth or allocate real picture payloads. The
recorder releases read buffers as before. The optional HQ export grades
the selected fixture from source, not from a cancelled job's pixels.

**Click the chart** to inspect a frame. Press **I** or click **Set edit**
to move the cut or grade change there. The white line marks the first
revised frame. Use **[** / **]** to nudge by one frame (Shift
for ten). The presentation clock stays fixed while the model recalculates
which work survives the change.

The pink line
tracks inspection. **M** cycles through misses (or frames with the
least spare time when all succeed), **,** and **.** step by
one frame, and **Esc** returns to strategy comparisons. The inspector
shows session ticks for HQ availability, render start and completion
alongside the latest safe start, handoff and presentation. A dash marks an
unreached stage. With `--sample`, the result monitor follows inspection;
the copied recipe and CLI export still use the edit point.

**Undo** and **Redo** (Ctrl/Cmd+Z and Ctrl/Cmd+Shift+Z) remember up to
64 recipe changes, including pasted recipes, applied lead comparisons
and resets. Inspecting frames does not consume a history entry. When
every frame succeeds, check the least spare time and edit margin: a
successful render at the deadline has no protection against another
tick of delay.

**Schedule a return to A.** Inspect a frame after the edit and press
**O** or click **Return to A**. The blue line marks the first original
picture, excluded from the insert. Click **Clear** beside the return to
remove it. Moving the edit stops before the return; clicking at or beyond
the return inspects that frame. Both boundaries are booked together.
Already prepared A pictures at and after the return remain valid.

```sh
replay-desk --pipeline DMFP3:10:50:1:20:100:0:cut-grade:100:8:2:103 --json
```

`DMFP3` appends a render duration and an exclusive return frame to the
`DMFP1` fields. This example grades B on 100–102 and resumes ungraded A
at 103. Only three private results are discarded. `return_at` and
`return_handoff` are null for a recipe without a return. The return
handoff can fail independently of the first insert picture.

**Copy recipe** and **Paste** (Ctrl/Cmd+C and Ctrl/Cmd+V) transfer all
settings, including the edit frame and failures. Invalid codes leave the
current scenario intact. To reopen a recipe or inspect it without a window:

```sh
replay-desk --pipeline DMFP1:15:88:2:25:84:5:grade:30:12
replay-desk --pipeline DMFP1:15:88:2:25:84:5:grade:30:12 --json
```

`DMFP1` fields in order: output delay (seconds), HQ arrival (ticks),
read time (ticks), lead (ticks), capacity (fps), duration of each stall
(ticks), `cut`, `grade` or `cut-grade`, first revised frame and notice (ticks). This is
a local rehearsal format, not a DMF interchange standard or a live command.
The JSON includes all 200 plans and their observed model ticks. `null`
means a stage was not reached. `resident` is the first observed availability
under the selected revision. The compact numeric Source, Flow and transform
IDs are fixture-local. A refused edit reports `edit_too_late` and minimum
notice instead of inventing an output trace. Malformed codes exit with an
error and no JSON.

Capacity here means aggregate render starts per second under backlog,
not threads. The 16, 57 and 84 fps choices approximate the
[measured serial, four- and eight-worker means](../research/frame-cost.md)
for one 33³ correction. They are scenarios, not calibration. A fractional
accumulator distributes starts over 50 ticks; stalls earn no credit and
unused whole starts expire. **Render time** sets latency independently of
throughput. A processor can accept a new picture every 20 ms but take
80 ms to return each one if it overlaps four pictures. Interruptions stop
new starts; already accepted work completes on its original clock. This
is a fixed-latency model, not a reconstruction of measured latency tails.

For render times above one tick, `DMFP2` appends the render duration in
ticks to the `DMFP1` fields. Try `DMFP2:10:50:1:20:50:0:grade:100:5:4`.
Five ticks of notice is too late. Press Enter for six: dispatch at 594,
start at 595, finish at 599, present at 600. All 200 pictures meet handoff,
but the grade change consumes the prepared lead. The private result pool
has `lead + render duration` slots. At 20 + 4 this is 132.7 MB of v210
payload per output including work in progress; the chart's 110.6 MB counts
only ready results. Cancelled jobs keep their slots until completion.

### Rehearse uneven HQ delivery

`--arrivals` loads a JSON array of 200 `[A, B]` pairs, one per source
tick (16 KiB maximum). Each integer is **extra** delay in 20 ms ticks
above **HQ arrival**; `null` means a known loss. Use a base of zero for
absolute transport delays. Each Flow records in timestamp order: a late
picture holds following pictures on that Flow, while a declared gap is
skipped. The model allows an instantaneous recording burst on recovery.
It does not simulate a reorder buffer, loss detection or write bandwidth.
Proxy timing is independent.

```sh
jq -n '[range(200) | [0, (if . == 100 then 450 elif . == 110 then null else 0 end)]]' > arrivals.json
replay-desk --pipeline DMFP1:10:50:1:20:100:0:cut:100:10 --arrivals arrivals.json --json
```

This synthetic B interruption misses frames 100–102 and 110. At 11 seconds
only 110 misses; grading A instead misses none. More render capacity cannot
repair an absent recording. Press **M** in the desk to inspect each miss.
`recorded` is the modelled local recording tick (even beyond playout);
`resident` is when the read result became usable within the start window.
All comparison runs, resets and pasted settings retain the loaded trace.
Share it separately from the recipe, or extract `arrival_offsets` from
the JSON report. Put `--arrivals` before `--sample` when combining them.

To use a stopped dual recorder's retained events, choose the first
source tick of a complete four-second window:

```sh
replay events "$session" --arrivals 1800 > observed.json &&
replay-desk --pipeline DMFP1:30:0:1:20:100:0:cut-grade:70:10 --arrivals observed.json
```

Frame 0 now corresponds to source tick 1800. The recorder exports observed
availability including capture lag and write completion, so **HQ arrival**
starts at zero in this recipe. The rehearsal applies its ordering rule even
if physical writes completed out of order. It does not reproduce the original
read contention, edits or output clock. The copied recipe contains no media
or session identity; keep the epoch and start tick with the trace.

### Test a cut or grade with local pictures

Supply two 1920×1080 v210 files and a supported CLF. `--sample` repeats
the first picture of each file throughout the rehearsal. The screen
shows both ungraded proxies and a scaled view of the simulated edit's HQ
handoff. Select **Edit** and use Left/Right to choose B, graded A or
graded B. `cut-grade` changes Source and transform on the same tick.
Use measured capacity and latency for the combined path. Move
the edit into a stall or reduce notice: if the revised frame cannot be
handed off, its monitor goes blank while both proxies remain available.

```sh
recipe=DMFP2:10:50:1:20:50:0:grade:100:6:4
replay-desk --pipeline "$recipe" --sample A.v210 B.v210 correction.clf
replay-desk --pipeline "$recipe" --sample A.v210 B.v210 correction.clf --json
replay-desk --pipeline "$recipe" --sample A.v210 B.v210 correction.clf --hq > result.v210
```

**Compare two ordered colour functions.** Append `--then SECOND.clf`
after the first CLF. With Grade A or Grade B selected, press **G** or
click the grade order to cycle through both in order, first only,
second only and both reversed. The input proxies stay ungraded. A cut
without a grade and the return to A both bypass the chain.

```sh
replay-desk --pipeline DMFP3:10:50:1:20:100:0:grade:100:12:5:103 \
  --sample A.v210 B.v210 cast.clf --then correct.clf
```

The functions must have distinct ProcessList IDs. The second consumes
the packed v210 output of the first, including its clipping and chroma
filtering. Processing uses a single 5,120-byte intermediate scanline.
This preserves the boundary between two functions without allocating a
second 5,529,600-byte picture. Neither function is inferred from `inverseOf`.
The paths and interactive order are local fixture settings; a copied
recipe carries only the timing and edit. Set **Render time** and
**Capacity** for the complete chain. They are not inferred from the
offline preview. For `--hq`, put the files in the intended order on
the command line. `--json` reports ordered `sample.stages` with the
ProcessList IDs, grid sizes and clipping modes.

For moving pictures replace `--sample` with `--clips`. Each regular file
must contain exactly 200 consecutive packed pictures (1,105,920,000 bytes,
four seconds at 50 fps). Align the two files to the same first Source tick
as each other and any arrival trace. Raw v210 carries no clock or Flow
identity; the desk cannot check alignment. Keep files immutable while open.

```sh
replay-desk --pipeline DMFP3:10:50:1:20:100:0:cut-grade:100:8:2:103 \
  --clips camera-a.v210 camera-b.v210 correction.clf
```

Step across the edit and return with comma and period. The desk reads
the selected pair by offset, skipping intermediate requests during a
scrub. Both ungraded proxies can appear before the selected HQ grade.
The desk keeps one displayed pair, at most one incoming pair and one
grade job. It blanks stale pictures rather than showing the wrong tick.
`--json` reports `sample.mode` and the frame used for comparison.

**Copy test** captures the recipe, inspected frame, arrival trace, fixture
type and selected CLF order as `replay-test-1` JSON. Save the clipboard
as `test.json` or use `--test-json` to produce the same format from a
command. **Paste** (Ctrl/Cmd+V) a copied test into a rehearsal to open a
separate comparison window. It starts with its own history and inspection
point. Tests with media require matching local fixture type and ProcessList
IDs in the receiving window; the new window shares the immutable fixture,
with independent picture and grade jobs. Tests without media open without
pictures. Pasting a **Copy recipe** code instead changes only timing and
edit in the current rehearsal and can be undone.

```sh
replay-desk --pipeline "$recipe" --sample A.v210 B.v210 cast.clf \
  --then correct.clf --test-json > test.json
replay-desk --pipeline --test test.json --sample A.v210 B.v210 cast.clf \
  --then correct.clf --hq > inspected.v210
```

Supply media locally: the test contains no file locations or pixels.
The desk checks stills versus clips and resolves the selected stages by
ProcessList ID, including reversed order or second only. IDs are not
content checksums. Use the same immutable media, CLFs and alignment.
An embedded trace cannot be overridden with `--arrivals`. With `--test`,
`--hq` defaults to the inspected frame if saved. `--json` keeps the
candidate comparison at the edit and adds `inspection_frame` separately.

Otherwise `--hq` writes the first revised picture by default. `--hq FRAME` selects
one picture (0–199), including the original before or after an insert.
Both write exactly 5,529,600 bytes or fail with empty stdout on refusal
or a miss there. Other frames can still miss. To verify the return:

```sh
replay-desk --pipeline DMFP3:10:50:1:20:100:0:cut-grade:100:8:2:103 \
  --sample A.v210 B.v210 look.clf --hq 103 > returned.v210 &&
cmp A.v210 returned.v210
```

`--json` compares the candidate against A even when the edit fails; check
`status` and `edit_handoff` for the timing outcome. The grade runs on
the full picture on demand, outside simulated time. This checks actual
pixels and simulated routing, not live processing speed. Recipe codes do
not contain file paths or CLF data; supply the same files to reproduce.

## Reproduce the scheduling experiment

`cargo test --offline --locked --release -p replay-pipeline`

[Rehearsal](../pipeline/src/rehearsal.rs) models 200 output ticks. One read
tick, one render tick, one handoff tick. Two render interruptions of 12 ticks
start 25 ticks apart. A cut or grade change at picture 100 arrives ten ticks
before presentation. HQ arrives 50 ticks after capture. The example has a
ten-second production delay.

| Strategy | Missed handoffs |
|---|---:|
| Just in time, two starts per tick | 24 |
| 20 ticks ahead, one start per tick | 4 |
| 20 ticks ahead, up to two starts per tick | 0 |

At 1×, the first interruption consumes 12 of the 20 prepared frames and
there is no spare throughput to rebuild them. At 2× the 13 uninterrupted
ticks between stalls suffice. More generally, rebuilding `n` frames with
capacity `r > 1` takes at least `ceil(n / (r − 1))` ticks while output
continues. Variance can consume savings; faster processing cannot fix source
material that misses the last dispatch instant.

These are deterministic model outcomes, not machine speeds. Each rehearsal
uses two instances of the recorder's portable `replay-residency` state machine
with synthetic completions, eight read buffers per camera and enough disk
slots for the four-second sample. **Read pressure** counts ticks when at
least one eligible recorded Grain is waiting for a slot after dispatch.
Pressure alone is not a miss. Stalled renderers can fill the input buffers
even when storage is fast. **No HQ** counts missed handoffs without a
resident input by the last render start; **No render** counts misses where
the input was available. These describe the stage reached, not a root cause.

The model releases read demand when a render starts, assumes instantaneous
input transfer to private processing memory and uses a fixed latency per
read. A recut revises both Flows together. Cancelled reads still own slots
until completion. Same-Flow grade changes can reuse eligible resident inputs
but never prior output renders. No device bandwidth ceiling, other workloads,
temporal dependencies or downstream jitter are simulated. Verify actual
publication independently of command acceptance.

## Pace a private render pool at 50 Hz

The [paced example](../app/examples/paced.rs) replaces simulated grade
duration with actual elapsed time. Supply two distinct 1920×1080 v210
pictures and one CLF. The last three arguments are whole-frame worker
count (1–8), extra lead (0–24 ticks) and duration of **each** of two
dispatch interruptions (0–20 ticks).

For a bounded motion fixture put `--loop N` after the pause argument
and before any `--then`. Each file must contain exactly N tightly packed
1080p v210 frames (1–8; default one). Choose different camera pictures
at every position. Workers select by **source timestamp modulo N**;
the desk displays the loop position starting at one. The B insert and
return do not restart the loop. The proxy lanes use the current capture
tick, not the timestamp of the intentionally delayed programme.
Preloading input, serial references and eight independent proxy copies
at N=8 uses 506.25 MiB before result buffers and scratch space.

```sh
cargo build --offline --locked --release -p replay-app --example paced
target/release/examples/paced look.clf A.v210 B.v210 6 0 12
target/release/examples/paced look.clf A.v210 B.v210 6 20 12
```

The clock begins at first read eligibility, skipping the idle part of
the ten-second programme delay. Each input is an already loaded still,
eligible one tick after its planned read opens. A worker grades one
entire frame into its leased result buffer. There is no worker backlog.
The coordinator samples completions every 20 ms and pauses new starts
at handoff offsets 35 and 60. In-flight grades continue. By default at tick 590
an edit replaces A with B at presentations 600–602, leaving the return
at 603 intact. Only the affected private jobs are invalidated.

To time a second colour function on **every** HQ picture, put `--then`
after the pause argument. The serial references use full intermediate
pictures; the workers use the packed scanline path. `--render-ticks`
sets the budget for the entire chain, default five (100 ms). A larger
budget advances the latest permissible start and increases pool size.
Use `--notice` to move edit receipt earlier or later without moving
the insert. Notice is relative to first **presentation**, one tick
after the handoff. Allow one read, 1–16 render and one handoff tick,
up to 50 ticks total notice. The default ten-tick notice therefore
permits at most eight render ticks. It does not reserve a worker.

```sh
cargo build --offline --locked --release -p replay-app --features bridge --example paced
target/release/examples/paced cast.clf A.v210 B.v210 8 20 0 \
  --then correct.clf --render-ticks 10 --notice 25 --proxy-lanes 8 --require-clean
```

The report records the ordered `stages` and `render_ticks`. In the
desk's measured view the proxy preroll is `lead + render_ticks + 1`.
Older `replay-paced-1` files without `render_ticks` use five.

To check whether preroll is hiding a throughput deficit, add
`--frames 1500` before `--proxy-lanes` for 30 seconds of handoffs
(range 150–3000, default 150). This extends the tail after the same
single insert and two optional pauses. It does not repeat the startup
credit, grow the result pool or record footage. Use the final seconds
to check for eroding margins even when the initial insert succeeded.

Alternatively use `--arrivals TRACE.json` in place of `--frames`.
This selects 200 handoffs with the same A/B recording-delay trace as
the deterministic rehearsal. Each selected HQ Grain must arrive in
order on its own Flow, then complete a simulated one-tick read through
the shared bounded residency model. The worker can only start once
that exact Grain is ready. Pauses block worker starts, not reads.
The CLFs still operate on the two supplied stills; no original recording
is needed. `arrival_trace.recorded_at` is the effective recording tick
of the final selected camera at each index, not the wall clock. Null
means a declared gap. `pressure_ticks` counts ticks with recorded
reads blocked after dispatch. If no jobs start, duration statistics
are null and strict acceptance still fails.

To revise a processing parameter without changing camera, replace
`--then SECOND.clf` with `--switch-grade ALTERNATE.clf`. This selects
the alternate ProcessList **instead of** the original for pictures
100–102, then restores the original at 103. Both files need distinct
IDs and visibly different outputs in the sense of different packed
bytes at every fixture position. The input stays A throughout. B is
still a capture and proxy workload, never a fallback for missing A.
The desk labels the alternate and restoration points. `grade_insert`
names the alternate; `stages` describes the original transform.

With either disk mode, put `--retain 0..24` immediately after the
directory to keep recent processor inputs (default zero). For example:

```sh
target/release/examples/paced cast.clf A.v210 B.v210 8 24 0 \
  --loop 8 --switch-grade correct.clf --render-ticks 8 --notice 14 \
  --rolling recordings --retain 20 --refill --mxl-loopback --require-clean
```

The FIFO follows actual dispatch order. At edit time, pin only exact
production Flow and timestamp matches for the three revised plans. A
pin survives FIFO eviction and can start on the edit tick without a new
read. It cannot change camera or satisfy a different revision. Cold
admission still applies; retaining an input does not guarantee an idle
worker or an output slot. The processor preallocates
`workers + depth + min(depth, 3)` picture buffers. Shared immutable
ownership ends when all workers, reservations and history release that
buffer. `disk.private.reused` lists actual warm starts, not lookup hits
that never ran. Each job accounts for either a copy or a warm start.

For real direct reads, use `--disk DIR` after the optional `--frames`
instead of an arrival trace. Supply an existing idle recording directory
on a supported filesystem. The trial takes the recorder's directory lock,
preallocates an anonymous ring with four spare write slots per angle and
requires a 20 GB free-space reserve. This mode accepts 150–200 handoffs
(up to 2,256,076,800 bytes allocated). The ring disappears on close.

```sh
target/release/examples/paced cast.clf A.v210 B.v210 8 20 0 \
  --loop 8 --render-ticks 8 --notice 12 --disk recordings \
  --refill --mxl-loopback --require-clean > disk.json
replay-desk --pipeline --paced disk.json
```

Both angles are recorded before the paced clock starts. During the trial
the selected Flow and timestamp drive real `io_uring` reads, including
the B insert and return to A. The coordinator only admits completed
reads at tick boundaries. It copies the registered input into one
reusable buffer per worker before releasing the read demand. Job time
includes this copy. The reference remains in memory for independent
byte comparison. Proxies still come directly from the motion fixtures.
This tests timed read, grade and output together, without concurrent
ingest or a live recorder session.

`disk.unready_at_delivery` lists missing inputs at the last permissible
worker start. A paused worker can miss a start even with its input ready.
`pressure_ticks` counts ticks with eligible reads waiting for a slot,
not device latency. `reads` includes work superseded by the insert.

### Capture while grading earlier pictures

Replace `--disk DIR` with `--rolling DIR` to write two new pictures
every 20 ms while reading the selected angle. Use the same 150–200
handoff limit and free-space reserve. Each camera has 64 disk slots,
four registered writes and eight reads. Total ring size: 707,788,800
bytes. Input clips loop in memory, but each synthetic timestamp gets
its own actual write, completion and disk location until displaced.

The fixture models HQ arriving 450 ticks after its source timestamp,
leaving one second before presentation on the ten-second timeline.
It prefills the history before the first planned read, then drives
capture from the paced clock through the last private handoff. This
compresses startup; the nine seconds of inbound delay are arithmetic,
not a network measurement. Future Grains do not reserve the entire
disk. A selected input can only dispatch from its completed direct read.

`disk.rolling.first_source` is the first timed capture. `gap_masks`
contains one entry per release, bit 0 for A and bit 1 for B. Any refused
capture fails strict acceptance, even on an unselected angle. The desk
marks it at capture time, separately from any subsequent handoff miss.
`evictions` counts overwritten pictures including prefilled history.
The previous staged output publishes before the new capture copies.
`submit_us` measures elapsed time from this tick's boundary through
the capture pass and ring poll, including MXL publication and readback
when enabled. A pass taking 20 ms or longer fails strict acceptance,
even if both writes later succeed. This is a coordinator deadline,
not a bound on disk completion. Older reports omit this measurement.
An I/O error or drain timeout stops the trial. The last MXL publication
has no corresponding capture release.

`--refill` after the input options enables completion-driven private starts.
Workers signal a capacity-one wake channel after returning their lease.
A wake lets the coordinator collect all results and immediately reuse
idle workers for already eligible inputs with time left to start.
`between_tick_starts` counts these starts. Inputs still open on ticks,
both dispatch pauses apply, edits and handoffs stay clocked, and no
future public Flow is written. Omit the flag for tick-only dispatch.

`missed` lists zero-based picture indices without a valid result at
handoff. `finished_late` counts jobs whose measured finish exceeded
their scheduled handoff, including any obsolete work. `invalidated`
includes ready and in-flight cancellations; `unkept_completions` counts
discarded worker returns, not already completed results. Every delivered
picture is checked against its serial reference and revision. Verification
runs inside the one-tick publication allowance. Check
`verification_overran_presentation` separately from missing results.
By default the handoffs are in memory only.

### Exercise a real MXL output clock

```sh
target/release/examples/paced cast.clf A.v210 B.v210 6 20 12 \
  --refill --proxy-lanes 8 --mxl-loopback --require-clean > trial.json
replay-desk --pipeline --paced trial.json
```

`--mxl-loopback` creates one temporary programme Flow with a four-Grain
history under `/dev/shm`. It uses a fresh UUID, the SDK TAI clock and
a second endpoint for immediate byte-for-byte readback. The domain
is removed on normal exit. Inputs, read eligibility and edits are still
fixtures. `--disk` and `--rolling` use physical reads. No running recorder or
external receiver is involved.

At handoff the coordinator swaps the verified picture for the staging
buffer. The next render can reuse the spare without touching the
picture awaiting publication. This avoids a 5,529,600-byte copy per
successful handoff (276.48 MB/s at 50 fps). The MXL publication and
independent readback still copy bytes. If no valid result was ready
the coordinator stages narrow-range black. At
the **next** tick it publishes only for the current TAI index. Expired
indices are skipped rather than backfilled. `mxl.first + i` identifies
the intended Grain for frame `i`. Each `mxl.offset_us[i]` measures TAI
time since that boundary immediately after publish, before readback.
Null means skipped, ≥20,000 means late. `mxl.black_staged` identifies
substitutions even when the reader got exactly the staged bytes.
`--require-clean` fails on any of these three faults. A readback
mismatch aborts the trial. The measured desk aligns MXL by wall time:
the last output follows the last handoff and has no further proxy set.

### Check proxy and HQ budgets together

For an [eight-input shared MXL trial](../research/eight-camera.md#inspect-an-eight-input-trial)
use `replay-desk --pipeline --window trial.json`. This view requires
the separate `ram_window` example's clocked programme, paired proxy
and desk lanes. It shows local processing and publication, with an
explicit fault for black even when readback succeeded. The two-input
`--paced` inspector below instead includes timed edits and returns.

For an eight-angle rotation, select a camera change with **J** or a
missed cut with **C**, then **R** to [test that pair in a separate
lab](../research/eight-camera.md#test-one-camera-change-in-the-pipeline-lab).
The lab models a single cut with the measured capture gaps. It does
not reproduce the original load or output stalls. A simulated success
does not overturn the measured verdict. Timing changes keep the same
inspected Grain; **Esc** closes the frame detail for sweep results.
For probe tests **R** inside the lab resets timing and edit settings to
the opened test. Undo still applies. It does not move the inspection.

#### See what the rehearsal actually published

Append `--proof 213` after `--programme` and any publication timing
option on a bridge-enabled `ram_window` run. In the window inspector,
press **P** to compare output from sources 212, 213 and 214. These
are reduced pictures from the local MXL receiver. A black substitution
has a picture and publication time. A skipped Grain has neither. The
camera name is the planned angle even when the output is black.
Choose **Inspect timing** beneath a picture to follow it to Programme
on the current clock. **Esc** returns to the original selection.

With `--desk-us` the top picture is the camera JPEG sampled at the
original source time. Click it to inspect the Desk JPEG lane, or
hover for the Grain, Source and both Flow IDs. From a replay
proxy, **H** returns to that replay position on Programme. While
tracing an input, the desk hides **O** because the ordinary output
for the same source time can show a different camera.

Compare the proxy with Programme below. **Proxy not sampled** can coexist with a good
Programme picture. Conversely, a clear proxy can sit above black
when a camera's HQ mark is incomplete. **HQ captured** refers to
that picture alone. Use **HQ gap** for the first missing picture
anywhere in the mark.

The **P** comparison covers three positions. No source files or
bank are needed to view them. Older reports can show Programme
alone. Leave off `--proof` for timing-only reports.

**Review slow motion.** In the eight-camera rehearsal, `½×` and `¼×`
repeat each recorded picture twice or four times. `131 (2/4)` means
the second presentation of original picture 131. In the Space viewer,
Left and Right step through individual outputs. Up and Down move one
original picture back or forward while keeping the same repeat number.
J lands on the exact angle change, even between repeats of the same
timestamp. A single missing camera sample can affect several outputs;
each Programme return has its own deadline and receipt.

For a longer insert, the strip shows one second at a time. The
numbers to its left identify the visible outputs. Page Up and Page
Down move by 50 outputs inside the comparison. J and N search the
whole insert, including other pages. A full second of recorded
material lasts four seconds at quarter speed.

For longer inserts, the row above the strip shows each second's
output numbers and camera. Cut times are relative to replay entry.
An amber count includes each affected output once, even if several
checks failed there. A single missing camera sample can affect
several repeats. Click a section to visit its first affected output,
otherwise its first cut or first picture. **J** cycles through the
cuts inside the insert, wrapping to the first after the last.
For a scripted edit the shot line shows the selected angle, shot
duration and output position within that shot. Click the named
cut to inspect its incoming picture. Cut times run from replay
entry; a 40 ms shot is two outputs even at quarter speed.
Restarting a scan at the end stops on the first picture if that
picture has a fault.

For three shots use, for example, `--replay-cut B:97:F:151:H`.
Both numbers count **output ticks from entry**. B plays for 97
outputs, F for 54 and H for the remainder. The last camera can
also return to B. At quarter speed `B:97:F:99:B` shows F for
two presentations of the same original picture between views
from B. Each selection still requires the complete protected mark.
These two-cut rehearsals use `replay-window-11`. The scheduled
first and second changes appear in
`grade.replay_cut` and `grade.second_cut` as absolute output
ordinals, independent of the incoming camera timestamps.

Use `--replay-cut B:97:F:151:H --recut B:97:F:169:A:1` to
change the last shot while the insert is playing.
The notice of one tick is measured back from dispatch of output
151, the first output on which the schedules differ. The change
must be admitted before that dispatch, even though the incoming
A shot starts later. The receipt preserves both requested and
previous cuts. The rehearsal accepts one replacement with the same
number of cuts. J follows the angles that actually took effect.

**Local recut decision (Linux rehearsal).** To choose between
the two prepared edits during playback, bind a Unix datagram
socket in a private directory before starting `ram_window`. Set
`REPLAY_WINDOW_DECISION_SOCKET` to its absolute path and use
`--recut` with 1–250 ticks of notice (up to five seconds). The
automatic rehearsal without a socket still permits 0–25 ticks.
At the start of this window
a separate thread sends one JSON datagram with `dispatch_grain`,
`first_change`, `previous`, `requested`, `previous_second` and
`requested_second`. Cuts use the report's absolute output ordinals
and zero-based cameras. `dispatch_grain` is the 50 Hz TAI index
at which the first changed read is due.

The native Linux desk can own the listening socket. Start
`replay-desk --decide-local /absolute/private/directory/edit.sock`
before the trial, using an unused name inside a directory with mode
0700. Use that path for `REPLAY_WINDOW_DECISION_SOCKET`. The desk
shows both shot sequences and the first affected camera and time.
It shows how long the first camera substitution lasts. If another
substitution continues to the end, it names both cameras and gives
that duration too. Otherwise it totals later changes, excluding any
unchanged pictures. These durations count Programme time, including
slow-motion repeats.
Press **T** to request the proposed edit or **K** to keep the
original. Clicking the corresponding row does the same thing.
Repeated key events are ignored. This window handles one proposal.
The selected row requires an acknowledgement from the rehearsal.
Confirm the actual pictures in the independent Programme return.
The `held` mask in the proposal counts only complete marks. The
desk names missing cameras and disables Take for an incomplete
proposal. If the original is incomplete, the desk warns that
keeping it may put black on Programme. The countdown turns amber and
identifies which action carries that risk or is unavailable. It rounds
down to tenths and shows `<0.1 s` for the final fraction. The displayed
time is an estimate; admission checks protection and the deadline
again when the recorder receives a take.

For a visual comparison, run the rehearsal with `--desk-us`
and `REPLAY_WINDOW_DECISION_PROXIES=1`. The two stills show the
original camera samples for the first output that would change.
Both use the same source index, including a cut between slow-motion
repeats. They precede grading. A missing still leaves that camera
labelled unavailable; it has no bearing on HQ eligibility.
The optional `comparison` object carries `source`, `cameras` and
`jpeg_base64` in original/proposed order. Allow 128 KiB for the
datagram. Each of the two JPEGs is limited to 44 KiB and becomes
null if absent or larger. Sampling never waits for the controller.

The comparison may also carry `mark` (first and exclusive end
original indices) and `first_missing` (eight optional original
indices, A–H). When one required angle lacks HQ the desk identifies
the first observed gap in that mark. The comparison still can show
a later proxy from the same camera. A null gap entry alone does
not prove a hold: eligibility always uses the recorder's held mask.
The recorder snapshots this mask before sending the offer and uses
the same snapshot for admission and the recut receipt. A later
confirmation cannot enable a camera while the operator is deciding.

`comparison.timing` supplies the presentation count per original
(`repeats`: 1, 2 or 4) and optional slow-motion `section` as a pair
of offsets within the mark, end exclusive. The desk reconstructs
the insert and rejects a different output count or a still from
the wrong original. **¼× 2/4** means the first change occurs on
the second of four presentations of that picture. Normal-speed
handles show **1×**. Older offers without timing have no speed label.
After acknowledgement the header counts down to the scheduled
picture. The independent monitor confirms what actually returned.

With the comparison enabled, `output_grain` identifies the first
affected Programme presentation. During a decision the header
estimates time to or since the scheduled replay entry. A suffix
change can remain open after entry. The larger countdown is time
left to decide. Both use the recorder's estimated dispatch deadline;
only the independent return confirms actual output.
After acknowledgement, the desk
shows the selected camera proxy beside the independent return for
that presentation. The time shown is from presentation to JPEG
availability on the recorder. It excludes subsequent pixel checks,
delivery and display. The return checks one output, so a verified
picture can coexist with gaps later in the shot.

The recorder sends a second, best-effort JSON datagram after two
presentation ticks. It carries both Grain indices, `status`,
`finish_us`, `verified` and `jpeg_base64`. The status distinguishes
a checked picture (`verified` with `[camera, source]`), confirmed
black substitution (`black`) and an unsuccessful observation
(`missing`, with no time or image). Each image uses the same 44 KiB
limit. An absent or inconsistent datagram leaves the return
unconfirmed. It cannot change the earlier edit receipt. The desk
waits up to 500 ms beyond the estimated presentation for this
evidence.

When the proposal includes `comparison.insert_returns: true`, a
final datagram follows two ticks after the last presentation. It
contains `dispatch_grain`, `first_grain` (Programme at replay entry)
and `returns` in presentation order. Each row is `[finish_us, camera]`,
with a null camera for verified black and two nulls for a missed
observation. The desk checks the length, angles, held mask, Grains
and consistency with the first return. It shows the first incident
and counts of black, missed and late pictures. Black can also be
late. A missing observation says nothing about what was on air.
This covers the insert only. Review the report for capture timing,
camera proxies and continuity before and after the replay.

From the same socket, reply to the sender with exactly `take G`
or `keep G`, replacing G with that decimal dispatch index. Send no
newline. Only the first datagram counts. A take still needs the
complete camera marks and must beat dispatch. A keep retains the
original schedule. No reply, malformed data, the wrong index or a
communication error retains the original and fails the decision
check. The reader never waits for this thread. `grade.recut`
records `dispatch_grain`, `controller` and the effective outcome;
`start_us` measures the start of admission after the reply or
failure, relative to window opening. Treat this as a trusted local
test interface. It has no network listener or operator authentication.

The native countdown uses `deadline_mono_us`, a same-host monotonic
estimate supplied with `entry` and `outputs`. The recorder still
uses TAI and the dispatch gate to close admission. A best-effort
acknowledgement gives `accepted`, `kept`, `unheld` or `late`,
a space and the dispatch index. A missing receipt leaves the choice
unconfirmed on the desk. Never retry based on that absence.

After validating the marks and edit, the controller claims the gate
and samples TAI again. The claim is invisible to the edit readers.
If this sample reaches dispatch, the original edit stays in force.
A capture shard may close the gate on the original edit while the
controller is checking the clock. The controller cannot override
that choice. `finish_us` includes the final state transition; if
the thread is interrupted after the check, a late finish still
fails timing even when the edit was accepted.

To slow just the action, use `--replay-at 600:100:25
--replay-speed quarter:5:20 --replay-cut B:5:F:65:H`. The speed
offsets count **original pictures** from the start of the mark,
with an exclusive end. Pictures 100–104 play once, 105–119 play
four times each and 120–124 play once. That makes 70 outputs in
1.40 seconds. The cut offsets still count **outputs**, so F covers
the slow section and H starts as normal speed resumes.

In the Space viewer press **S** or click the speed link to jump to
the next speed boundary. Up and Down step by original, keeping the
repeat number when available and landing on the only presentation
of a normal-speed picture. `replay-window-12` records the original
offsets in `grade.slow_section`. A section spanning the whole mark
uses the existing constant-speed format.

**Mark after the action.** Insert `--mark-after 39` immediately
after `--replay-at 600:100:25` to request protection on capture
163, 39 ticks after the final picture at 124. With 23 extra ticks
the 64-slot ring still contains original 100. One more successful
capture could overwrite it. The maximum delay is 16 plus the extra
ticks. A missing picture anywhere in 100–124 excludes that camera.
This is a scheduled rehearsal of a retrospective decision. No slot
is held before that decision. By default, Programme copies its input
so that a pending loan cannot tie up a subsequently protected slot.

With `--loan` and `--mark-after`, `REPLAY_WINDOW_ROLLING_LOANS=1`
instead reserves a spare for each Programme input before the decision.
This policy takes no account of which originals will later be held.
When the same camera next feeds Programme, it returns unused spares
whose workers and revisions have released the original, even if the
original is now protected. Capture can use the spare on overwrite.
An inactive camera can still tie up spares until it wraps or feeds
Programme again. Inspect `grade.refused` for input pool exhaustion.

`replay-window-13` records the delay, capture ordinal and eight
completion offsets in `retrospective_mark`. The optional `rolling_loans`
flag defaults to false in earlier reports. The offsets are measured
from the scheduled capture boundary and include the check for an
incomplete angle. The held mask says which checks succeeded. Use
**H** on a replay picture to see when its original was protected.

**Retain camera previews retrospectively.** `REPLAY_WINDOW_ROLLING_PROXIES=1`
keeps a rotating JPEG history for every angle in the rehearsal. Use
`--desk-us`, `--mark-after`, MXL lag 1–3 and a `--proof` centre with
both neighbours inside the replay. Each sampler swaps its encoded
JPEG into the next cell without looking at the future edit. When the
scheduled mark turn arrives, it sets aside the matching JPEG buffers
and continues rotating through the remaining cells. A missing sample leaves
a gap even if an earlier JPEG still occupies the cell. Local comparison
stills come from these retained pictures.

The proxy clock leads capture by the MXL lag. For a mark at capture
163 with lag two, the samplers select at source turn 165, each with
66 rolling cells when HQ has 64. Protecting 25 originals leaves
41 rolling cells per camera. At drain, each sampler checks that
the final rolling interval matches its source indices and gaps.
Selection runs inside the sampler's 20 ms deadline. By default,
the turn is scheduled in advance.
Press **P** to see the camera counts in `grade.programme.proof.proxy_mark`.
The desk checks them against the proxy gaps for the original interval.
HQ eligibility still comes from the recorder.

**Trigger the hold from the local desk.** Set `REPLAY_WINDOW_MARK_SOCKET`
to the same absolute path as `REPLAY_WINDOW_DECISION_SOCKET` with
`--decide-local`. Use rolling loans, rolling proxies and a `--mark-after`
allowance of at least three ticks. The original interval and replay
remain preselected. The operator can bring the hold forward once.
Press **M** or click **Mark now**. A scheduled hold still needs the
individual camera checks. The later Take/Keep choice is independent.

One turn after the scheduled capture of the last original, a separate
worker sends a local datagram with `last_grain`, `length`, `lag`,
`fallback_after`, `deadline_grain` and a conservative `deadline_mono_us`.
Reply `mark LAST_GRAIN` without a newline. The worker schedules the
next release only if no HQ or proxy owner has reached it. The reply
`scheduled LAST_GRAIN AFTER` gives the hold age in ticks. With a
39-tick fallback there are 740 ms to request ages 2–38. The worker
uses TAI for the decision. It never waits on a capture thread.

Bind the desk before starting the rehearsal. A missing endpoint
at setup prevents startup. Once running, invalid, missing, late
or unavailable replies leave the automatic
hold in place and fail the combined check. The report records the
outcome in `retrospective_mark.command`. Its `request_us` and
`finish_us` are measured from the request turn, including the
operator wait. `retrospective_mark.finish_us` measures each camera
from the selected capture turn. Loan reservations remain conservative
through the original fallback boundary. This is a local rehearsal
protocol for one prepared interval, with no remote authentication.

If the request includes `hold_receipt:true`, the worker also checks
the capture owners at the next 20 ms boundary after the hold.
Only when all eight owners have answered does it send
`held LAST_GRAIN AFTER MASK`, with decimal bit 0 for A through bit 7
for H. This is the actual initial HQ hold, separate from the later
replay audit. The desk names any incomplete angles. It keeps the
hold unconfirmed if this second message is absent. The worker
records `[elapsed_us, mask]` in `command.observed_hold`, measured
from the selected capture boundary. A null means the observation
was unavailable. Delivery to the desk is best effort.

With `REPLAY_WINDOW_DECISION_PROXIES=1`, the mark offer also shows
the first and last pictures of the original edit. The camera labels
follow the edits at the first and last presentation, including a cut
between repeats. These are sampled camera proxies. They show the
action being requested before HQ eligibility is known. The later
Take/Keep comparison still follows the first changed presentation.
The optional `endpoints` object carries two zero-based `cameras` and
two `jpeg_base64` entries, each null if unavailable. Each sampler
copies at most one JPEG per endpoint into a reserved 44 KiB buffer.
The command worker sends the available pair once within the 128 KiB
datagram limit. It does not delay the offer to wait for a picture.

After playout, the rehearsal also regenerates every sampled
marked JPEG whose camera has a complete HQ hold. The input is the
actual retained slot, including for angles that never went to
Programme. The sampler and checker use the same conversion and
encoder. A byte mismatch stops verification. `proxy_mark.hq_matches`
counts matches by angle. A rejected HQ mark contributes zero,
even if the camera has all its previews. These checks establish
consistency between retained media and sampled proxies; they do
not validate the encoder independently.

`proxy_mark.tail_matches` covers the final rolling interval separately.
For example, 64 HQ slots and 25 protected originals leave 39 rolling
positions per angle. **P** shows how many of the 312 possible pairs
matched. A missing HQ picture or JPEG removes that pair once, even
if both are missing. A camera rejected for an earlier HQ gap still
contributes its rolling pictures. Extra pictures that survive in
vacant slots fall outside this common interval. The checker uses
the remaining JPEG buffers after playout; it adds no camera reads
to the live schedule.

When a recut accompanies this mode, open **Space** and press **D**
to step through differences. At a changed output, the middle picture
shows the same original time from the other edit. The selected
camera stays on the left and the independent Programme return on
the right. During a scan both moving pictures keep their size.
Pause with **L** to see the alternative. A preview can exist for a
camera with a rejected HQ mark. Check the mark warning before
judging availability.

**Compare all eight angles.** In **P**, press **A** or choose
**Compare all angles** to keep the selected camera on the left and
inspect another on the right. The right side opens on the other edit
if the two differ. Otherwise it prefers another held angle with a
picture. Use **1–8**, the arrows or a thumbnail to change the right
side. **Esc** returns to readback; **P** returns to timing. These
are camera proxies before grading, bound to the centre picture's
original Grain. Selecting one here does not change the edit.
The heading gives elapsed replay time, original picture and repeat,
and position within the insert. The footer identifies the original
Grain and absolute output tick in this rehearsal. When an audit is
available each side shows its own HQ recheck turn and duration.

`proof.angles` contains eight `[camera, original_grain, jpeg_base64]`
rows in A–H order. A missing proxy leaves a null. The HQ status
applies to the whole mark, so an available proxy can sit beside
an HQ rejection from a different original.

`proof.other_edit` holds one `[camera, original_grain, jpeg_base64]`
row per distinct alternative, sorted by original Grain then camera.
Null means the sampler missed that camera. Repeated presentations
share the same picture. If the 4 MiB limit would be exceeded after
compacting pictures and timing rows, the report drops the eight-angle comparison
first, then the alternative edit, before dropping selected camera
or independent return pictures.

**Recheck every held angle.** Set `REPLAY_WINDOW_AUDIT_MARK=1` with
`--replay-at` to compare every protected original against its source
fixture after another full ring of captures. This includes shots that
never reach Programme. A recut can use an angle only once its entire
mark passes. An incomplete angle stays excluded. A missing protected
slot or a byte mismatch fails the rehearsal.

The `mark_audit` object records the first capture turn, stride, total
verified bytes and `[turn, camera, begin_us, finish_us]` per picture.
Offsets start at the scheduled capture boundary. These synchronous
checks count against the same 20 ms capture deadline. Their bytes are
separate from `verified_read_bytes`. For originals 100–124 in 64 slots,
checks start on turn 189. With stride eight, turn 189 checks A100,
190 checks B100 and 388 checks H124. A shorter interval before the
decision or dispatch can require multiple checks per turn.
Press **H** to see the recheck turn and duration for the selected
original. The evidence covers the rehearsal's retained bytes and stamps;
it cannot authenticate the original scene.

**Longer inspections.** The eight-camera RAM rehearsal accepts
up to 30,000 turns (ten minutes at 50 Hz). The ring capacity stays
fixed. After five minutes each overview segment covers six seconds
so individual faults remain visible. Clicking a segment goes to the
first fault or the picture with the least time to spare. The detail
view and Page Up / Page Down still cover three seconds. The desk's
4 MiB report limit applies regardless of duration.

**Inspect the final RAM contents.** On the source clock, select HQ
capture and press **End**. Reports with `verified_resident_slots`
show the total pictures checked after drain against physical capacity.
The eight counts in the report include both protected and rolling
pictures. The recorder checks every surviving original through its
slot index before releasing the holds. `verified_tail_slots` counts
only the common rolling interval, so adding the two fields would
double count pictures. These final checks run outside the live clock.

For an edited replay, `--omit-hq H:end-1` withholds the last camera
H input Grain while still offering its proxy. `end-2` selects the
penultimate input. The distance must be within the common rolling
interval. With a full indexed ring, a failed final write leaves a
vacancy; another successful capture can reuse the vacancy. Even a
full final ring can therefore have missing input pictures. Inspect
the capture verdict separately.

When a camera proxy is missing, the comparison shows how many
original samples are missing and how many outputs they affect on
that angle. Press **C** or click the link in the empty picture to
inspect the first camera sample after the gap. The search stops at
the cut or replay end. A healthy Programme return can still appear
beside a missing camera sample.

For black, skipped or late Programme output, the comparison shows
the duration of the continuous fault within the replay. Press **R**
or click the next on-time Programme link to inspect that output,
including across a cut. The search stops at replay end. A missing
confidence JPEG does not extend a Programme fault.

When the three-picture proof overlaps the longer comparison, the
desk checks the decoded pictures against one another. A missing
independent return stays missing even if the immediate readback
shows the correct picture. These checks catch conflicting evidence
within the report. They cannot authenticate its origin.

If a report would exceed 4 MiB, the rehearsal first writes the
three camera and three readback JPEGs as Base64 strings in the
existing `jpeg` arrays. The desk accepts either byte arrays or
strings, preserving nulls for missing pictures.

If still oversized, a complete timing array can become a `le16:`
string followed by standard padded Base64. Decode as consecutive
little-endian unsigned 16-bit integers in row order, preserving the
original units. The following fields support this representation:

| Field | Integers per row |
| --- | ---: |
| `publisher_finish_us.samples`, `capture_finish_us.samples`, `proxy_finish_us.samples`, `desk.finish_us.samples`, `ingest_finish_us` | 1 |
| `grade.programme.early_copy_us` | 2 |
| `grade.programme.turn_us` | 3 |
| `grade.programme.monitor.turn_us` | 4 |

The encoder runs after drain. It leaves an entire field in JSON if
any value is missing or exceeds 65,535, or if packing would not save
space. The desk bounds each decoded series at 30,000 rows and applies
the same timing checks to both representations. Reports that already
fit keep their original timing arrays. If the selected and return
sequences still exceed the budget after optional comparisons are
removed, the selected camera sequence yields first.

**Scan the comparison.** In the Space viewer, L starts or pauses a
slow scan. It advances one output at a time, up to 10 per second,
and stops at the next new issue or the last picture. Press L there
to scan from the beginning. Selecting a picture or inspecting its
timing cancels the scan. The scan uses the saved JPEGs. It does not
measure or control live playback.

**Inspect the full replay return.** With `--replay-at`, `--return-us`
and `--proof`, press **I** to select the insert, then **Space** to
inspect each JPEG sampled by the independent Programme monitor.
Use **← / →**, **Home / End**, **J** for the angle change, or click
the strip. With a recut receipt, **D** cycles through the differences
between the original and proposed edits. It includes a cut removed
by the recut, even when the selected camera continues through it.
If the other camera lacked a confirmed hold at decision time, the
row identifies its first missing HQ picture anywhere in the mark.
Without a recorded gap it says the hold was unconfirmed. The pictures
show only the selected camera proxy and actual Programme return when available.
**Esc** or **Space** returns to timing on the same lane
at the selected picture. In this view the three strip bands show
camera proxy, Programme and return from top to bottom. **N** jumps
to the next fault in any of those bands within the insert.
A received black JPEG remains visible;
an absent return has an empty position even if **P** shows a good
readback. With `--desk-us`, the left picture shows the original
camera proxy for the effective edit. The right picture is the
independent Programme return. **HQ gap** identifies the first
missing picture that ruled out the complete angle. A proxy can
still be visible there. Click either picture to inspect its timing.
**H** in this comparison goes to the original HQ capture or the
first gap in the planned camera's mark. **H** again returns to
the replay position in the timing view.

If the sequences would exceed the 4 MiB
report limit, the camera sequence is omitted first, then the
return sequence if necessary. Timing evidence stays in the report.

**Check monitor latency separately.** Start with `--return-us 2000:12000`
before `--proof`. An independent reader starts at +2 ms and can wait
for the exact Programme Grain until +12 ms. The completed JPEG still
has a +20 ms deadline. Use `--return-us 8000` for a single immediate
check at +8 ms without waiting.
In the **Return JPEG** lane use **N** for the next problem, **W** for
the slowest available image and **O** for publication of that picture.
An early check can miss a good output; a late JPEG can also miss the
20 ms target. Neither changes the number of cuts actually delivered.
The monitor clock stops at local JPEG creation, before transmission.
On the 32 slowest received images the desk shows
encode CPU and, if measured, runnable delays for the read and encode.
These are portions of elapsed time, not extra stages.

If every camera and return JPEG is available, **B** on either JPEG lane
models sending them together. It uses actual image sizes and ready times
on a shared FIFO. **Y** adds the modelled 24 Mbit/s outgoing traffic,
**L** changes the link rate and **K** inspects the final batch at the
worst turn. With the shared model enabled the peak can be on either
lane. The link row shows the source and ready time of the other JPEG
delivery on the same turn. **Tab** or a click follows it; during the
lead-in or tail only one delivery is scheduled. Coincident local faults
take priority over link navigation. **T** lines up all lanes by release.
When the model misses 20 ms, the amber summary shows how many turns
missed and the minimum whole Mbit/s that passed this trace. “JPEG already
late” means the local encoder path exhausted the deadline before the
link could send the final bytes. A faster link alone cannot fix that.
The model does not change the local verdict. To test a separate line
for Programme, [size the return alone](../research/proxy-rate.md#what-would-a-dedicated-programme-confidence-path-need).

**F** jumps between the first and last release turns with all lanes
running. The all-lanes label counts affected turns once, even when
several lanes fail. On a clear interval it shows the smallest margin
to any local deadline. Hover to see the closest clear turn and how
many clear turns had less than 5 ms spare. This is a diagnostic, not
a new deadline. The full verdict also checks the lead-in and tail.

**Retained pictures.** In a [retained RAM run](../research/eight-camera.md#reading-retained-camera-pictures-after-capture)
the RAM line shows the time from capture to selection. The two
readers keep selecting pictures after the last camera input. Those
final dispatch times appear next to their private grades. A dispatch
at or beyond 20 ms counts as a fault even when the grade met its own
deadline and Programme stayed intact. **M** visits that source and
**O** follows it to output. The final dispatch peak is for the whole
read pair, measured from the scheduled tick. No extra HQ publication
delay is used in this mode.

With **Full read checks**, the rehearsal compares both delivered
angles byte for byte against the stamped fixture. With **Stamp
checks**, it verifies the camera and tick at each end. Both modes
also verify the surviving history after the run. Missing pictures
still count against the verdict.

Hover over the **Synthetic** line for setup duration when available.
The rehearsal allocates HQ histories before choosing its first tick.
Timing faults from that tick onwards count even during the lead-in.

The RAM line distinguishes **Rotating** reads from a fixed pair.
For example, **Fixed GH** means both G and H are read throughout and
Programme cuts between them. All eight camera inputs still count
towards the local verdict.
The **R** cut lab preserves the recorded camera order and actual
Programme delay when importing either type of run. Its independent
simulation still uses the 10–30 second range.

**Held 0–1: 8/8** means all eight cameras retained their first two
HQ pictures through the end of the rehearsal. The recorder's
residency rules protect those slots and the rehearsal verifies the
bytes again after wraparound. A smaller count means one or both
initial pictures were missing on some cameras. This test uses RAM;
it does not establish recovery after a restart.

**I** in a held replay report jumps to the first replay picture on
Programme. Press it again inside the replay to inspect the return
to the running feed. The replay row counts timely graded outputs
over the full mark. Check the Return JPEG lane separately for monitor misses.
**P** opens the receiver pictures if the report includes them.
During replay, grade, Programme and return labels show the original
picture number. For example, a mark from 127 through 151 starts
at **Replay 127**. Input lanes continue on the recording clock.
On a replay picture, the strip shows the clip's age and the first
and last camera. Each position represents one picture (2–50 per
clip, 25 by default). A white divider marks the cut.
The upper band tracks Programme, the lower band the independent
JPEG return. Amber in just the upper band can mean received black;
amber in just the lower band means the return was missing or late.
Hover for the actual checks. Click to inspect another picture on
the same lane. **I** still jumps to the first picture after replay.

If the rehearsal specifies a cut, the summary gives the incoming
camera and original source index. **B → F at 134** means B ends at
133 and F starts at 134. Press **I** then **J** to inspect the first
F picture, and **H** to check that camera's original capture.
J follows the actual angle changes, including entry and return when
they switch cameras.

**P** opens the three verified Programme pictures. When the report
includes an independent return, each picture also shows its JPEG
finish time or **Return missing**. **Black returned** means a black
substitution made it to the monitor. On a rejected replay angle,
click **HQ gap** to inspect its first missing capture; **H** returns
to the chosen Programme picture. The gap can lie outside the part
of the mark used by that angle. A sampled proxy at that position
does not qualify the HQ mark.

For timed recuts, the heading names the angles that actually
played or the original plan that was kept. Hover to compare the
requested and original change positions and see the decision time
relative to scheduled replay entry. A positive time means the
entry tick had already passed. If the opening camera stays the
same, the ending can still change until the first affected picture
is dispatched. The earlier of the two cuts sets that limit.
Click the heading to inspect the effective cut. **I**, then **J** reaches
the same picture from outside replay. A deliberately late edit
can be refused with uninterrupted Programme and all media checks
passing. A missing camera still fails capture even if the new cut
avoids that camera.
The lab cannot model a jump in camera time, so **R** is unavailable
for any 200-picture window that crosses the replay.

**H** traces a replay picture from Grade, Programme or Return to
the selected camera's original HQ capture. If the camera lacked
a complete mark, H shows its first missing capture instead. Press
H there to return to the same replay picture and lane. You can
switch clocks with **T** during this inspection.

In the rehearsal setup line, **Shared** means the HQ and camera proxy
workers borrow the same stamped input. **Paired** uses independent
copies of the fixture. Both modes keep the HQ and proxy Flows separate.
The ordinary delay in that line applies outside the replay. The replay
row shows the presentation time since the first input and the held
source range. A replay at 12.54 s starting with source 127 (2.54 s)
is ten seconds old.

If a proxy worker stalls, the Proxy MXL lane identifies pictures
skipped before publication. Inspect a gap to see whether the worker
was still holding input, its queue was full, or the picture expired
before rendering. The JPEG lane separately records what the sampler
received. A pending read alone cannot establish that the producer
skipped publication. Select the skipped proxy to find the next
received JPEG for that camera, or confirm that the recording ended
without another sample.

On HQ capture, **Last capture check** shows when all eight attempts
finished. **Turn end** includes the remaining read and handoff work.
A late turn still fails even when all eight pictures arrived on time.

When a selected fault coincides with another fault, press **Tab** or
choose the highlighted turn to visit the next one on that same clock
tick. On the source axis this can jump to a different picture. Use
**O** instead to follow a single picture through processing and output.

#### Inspect a cut with local pictures

Use the eight original rehearsal loops (`A.v210` through `H.v210`,
eight tightly packed 1080p pictures each) and the rehearsal's CLF:

```sh
replay-desk --pipeline --window trial.json --bank loops look.clf
replay-desk --pipeline --window trial.json --rehearse 88 --bank loops look.clf --test-json > test.json
replay-desk --pipeline --test test.json --bank loops look.clf --hq 88 > candidate.v210
```

Choose a cut with **J** or **C**, then **R**. The upper line keeps
the measured verdict. Below it the lab shows local pictures with a
simulated handoff. Lab A is outgoing, B incoming. Step with comma and
period. The starting edit grades B with the run's ProcessList; before
the edit and after a return, A is ungraded. If HQ missed the simulated
handoff, both the result monitor and `--hq` withhold that frame even
when the two input thumbnails are visible.

The example cut at source 88 maps to lab frame 88. For later cuts,
`--hq` takes a **lab frame**; omit it to export the inspected frame.
Loop position follows the original source index modulo eight, including
windows clamped near the end. The bank is unstamped local media, not
recovered programme. The CLF ID and file sizes are checked, but media
contents cannot be authenticated from a timing report. **Copy test**
saves the camera letters, source offset and ProcessList ID without
embedding paths or media. Load it with the same bank and CLF.

For a timed look change supply `--bank loops base.clf --look other.clf`.
**V** selects the start or return. If the camera stayed the same,
**R** grades that camera as lab A; B is its partner in the rotating
read pair. The lab holds A and compares the selected grade to ungraded
A, not a render of both original CLFs. At the start, the lab ends
the grade at the recorded return or the window edge, whichever comes
first. Selecting the return itself tries the base grade from there on.
If the angle also changed, the normal A → B cut test takes precedence.
Reopen copied tests with just `--bank loops selected.clf`.

For a clocked revision, check the violet look legend. If the first
picture made Programme on time, it reports the time left after the
final grade finished. A skipped, black or late first picture takes
priority over that margin. Hover over the legend for the time that
was available **at the decision** and the number of reused HQ inputs.
An edit can have ample time left and still lack the incoming camera.

At a clocked revision the opening scenario uses only the full 20 ms
ticks remaining from the measured decision to presentation. For
example, 39.94 ms is **one** full tick. That can be too short for
the lab's read, render and handoff budget. **Enter** tries its minimum;
the measured outcome above stays fixed. The lab models a new edit, not
the original concurrent worker queue or partially rendered drafts.

To compete with eight proxy inputs on the same CPU, build the example
with the bridge encoder. `--proxy-lanes` accepts 2, 4 or 8 independent
workers; the number of inputs stays at eight.

```sh
cargo build --offline --locked --release -p replay-app --example paced --features bridge
target/release/examples/paced look.clf A.v210 B.v210 6 20 12 --proxy-lanes 4
```

By default the proxy workers use eight separate buffers filled
alternately from A and B. For eight camera files supply the other six
as `C.v210` through `H.v210` under `--iso-dir` after `--proxy-lanes`.
All inputs must be time-aligned and have the same loop length.
Only A and B participate in the HQ edit.

```sh
target/release/examples/paced cast.clf A.v210 B.v210 6 20 12 \
  --loop 8 --refill --proxy-lanes 8 --iso-dir cameras --mxl-loopback
```

Use `--features native-jpeg` instead of `--features bridge` to test the
[system JPEG encoder](remote-desk.md#start-here). `proxies.encoder`
identifies the implementation (`image` or `libjpeg`).

`proxies.per_camera` gives each camera's JPEG byte count, release-to-encode
p95 and maximum microseconds, skips and completions over 20 ms. Each
lane processes a contiguous group in letter order. A later camera's
time includes earlier work on that lane. The desk reports the highest
camera p95 and aggregate encoded payload over all scheduled periods.
Skipped images contribute no bytes. This is not measured network traffic.

For each release, `proxies.late_skipped_masks` contains a pair of
eight-bit masks `[late, skipped]` (bit zero is A, bit seven H). The
inspector names the affected cameras, including late images from other
lanes when a set is incomplete. Older reports lack that attribution.

The workers start on the same monotonic clock as the HQ preroll,
and continue every 20 ms even during the two HQ dispatch interruptions.
They skip unstarted batches a period behind. `proxies.last_proxy_us`
is indexed from preroll; subtract `proxies.preroll` from the array index
to align it with the HQ handoff number. A null means an incomplete set.
`skipped_pictures` counts individual images. Percentiles and `over_period`
cover complete sets only. This measures conversion and JPEG encoding,
excluding transport and display. No timing dependency on the HQ worker
pool is imposed beyond competition for the host.

Append `--require-clean` to make the command fail after printing its
JSON if any path missed its budget. `hq_clean` requires every picture
verified before presentation. If proxy lanes are enabled, `proxies.clean`
requires all eight images for every release within 20 ms, including
preroll. `clean` combines the enabled checks. The default command still
allows deliberate overload experiments to complete successfully.

`finish_margin_us[i]` records the final decision's remaining time at
worker completion, relative to its **handoff**, in microseconds. A
negative number means late, zero means less than a microsecond of
margin, and null means the job never started. The pre-edit result
cannot contribute a margin to a replacement. `misses_by_stage` splits
missed indices between `not_started`, `late` and `unavailable` (worker
finished on time but the result wasn't ready at the coordinator).
Inspect actual margins around the insert and return, for example:

```sh
jq '{clean, misses_by_stage, insert_and_return: .finish_margin_us[100:104]}' trial.json
```

### Inspect measured handoffs and proxies together

```sh
target/release/examples/paced look.clf A.v210 B.v210 6 12 12 --proxy-lanes 4 > trial.json
replay-desk --pipeline --paced trial.json
```

This read-only view opens one `replay-paced-1` JSON report (256 KiB
maximum). It begins at the first budget failure or, for a clean run,
the insert. All charts use the same wall-clock offsets, including
proxy preroll before the first HQ handoff. Long trials show four seconds
per page. **Page Up / Down** step through pages, **Home / End** go to
the first and last release. The strip under the charts shows every
page; click an amber segment to jump to that page's first failure.
Counts cover the entire trial.
**Click** any chart or
use **← →** to inspect a release. **M** jumps to the start of the next
incident, including a new HQ miss or another camera falling behind
during a proxy slowdown. **E**, **I**
and **O** jump to edit receipt, the B insert and the
return to A. An empty HQ lane during preroll is expected. A missing
proxy section means the run did not measure proxy work.

## Exercise one real picture

The [recut example](../app/examples/recut.rs) runs the reference CLF
processor on a single packed 1920×1080 v210 picture. Use a fresh output
directory, `input.v210` and a [supported CLF](processing.md) named `look.clf`:

```sh
cargo build --offline --locked --release -p replay-app --example recut
cargo build --offline --locked --release -p replay-processing --bin replay-lut
target/release/replay-lut look.clf < input.v210 > direct.v210
target/release/examples/recut look.clf 3 < input.v210 > revised.v210
cmp direct.v210 revised.v210
```

The fixture makes a 320×180 BGRA proxy and uses its source tick 100
to plan output at 600. It steps the real residency state machine with
in-memory bytes and synthetic write/read completions. A first private
pass-through result is ready before the edit. The processor takes its own
copy of the input, drops the read demand immediately and checks that only
the disk recording remains. A separate hold protects the disk picture.
The last argument sets notice
in frames, from 0 to 20. At 3, the revision arrives at tick 597; the
processor finds the exact HQ Grain in its one-slot history without a
second storage read. It discards the previous result and reuses the
private result buffer for the grade. The output is borrowed at 599.
Only the revised HQ bytes go to stdout;
stderr reports the fixture identities, ProcessList and tick mapping.

At 2 frames the conservative cold-read budget refuses the change, even
though the processor retains this particular input. The example verifies
the original handoff byte for byte, exits unsuccessfully and emits **no**
revised picture. A future warm-input admission policy would have to pin
that exact input and reserve downstream capacity atomically. The example
models time; it neither publishes MXL nor measures whether the transform
can finish in one real tick.
