# Two deadlines, one edit

The production objective is to let a team respond to the action immediately
while giving the final picture 10–30 seconds. The proxy must not wait for HQ,
and an HQ miss must never silently promote a proxy. The current desk's sampled
returns monitor replay buses; **they are not a low-latency contribution path**.
The [planner](../pipeline/src/lib.rs) is offline, separate from the running
two-camera scheduler.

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

Use long disk retention but short storage windows. The eight read buffers
per Flow cannot hold a 500-picture delay. Keep speculative **results** in a
separate bounded pool. For 20 ticks ahead, budget 110.592 MB of completed
v210 pictures per output plus in-flight work and handoff. Prefer reusable
source-local stages before a cut; defer expensive angle-dependent composites
until likely to survive. Deadline work precedes speculation. Stop speculative
dispatch when a required read, proxy or output would lose its reservation.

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

1. Start at **Render ahead**. Press **↓ ←** to remove spare capacity.
   Note the first missed frame and compare the two capacity rows.
2. Press **↑** and reduce lead to zero. Compare the amber spans against
   the just-in-time row. A short bar means little time in reserve; amber
   means no completed render at handoff.
3. Reset. Switch **Edit** to Grade. Notice that the input stays on A but
   some renders are still discarded. Reduce **Edit notice** to two frames:
   the model refuses the edit and removes the previous result.
4. Reset and set **HQ arrival** equal to **Output delay**. Even two lanes
   cannot make the deadlines. Increase the delay to recover.

The chart runs from frame 0 to 199. Height shows how many ticks early each
result finished, blue before the edit and green after. Peak ready counts
completed results held ahead of handoff, excluding the one due now. Memory
is a payload estimate, not a measurement. The comparison rows keep all
other settings fixed.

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

These are deterministic model outcomes, not machine speeds. The model
assumes sufficient read bandwidth with just-in-time prefetch for each start,
no extra contention, and no temporal dependencies between pictures. One
handoff test exercises real residency logic with synthetic completions.
Before live use, account for outstanding cancelled reads, downstream queue
limits, temporal effects and clock uncertainty; verify actual publication
independently of command acceptance.
