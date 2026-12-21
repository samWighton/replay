# Finding stability failures early

Research notes and proposed rules for the single-threaded Rust storage and
delivery engine. For each failure, ask: can the type system exclude it? Can
we check it at build time? If it depends on history, what sequence of events
would expose it? What must a release binary do if it happens anyway?

## Local regression checks

Before draining completions and at clean shutdown the release driver
checks every registered slot (12 or 24). A queued or retired request must
agree with the ring's original byte offset and direction, and have a live
timing record. A short transfer keeps its original offset for this check.
Each input's queued count must equal successful completions plus outstanding
writes, and queued writes plus gaps must account for every elapsed source
tick after capture lag. These checks do not scan recording history.

### Mark recall, 22 December 2026

The delayed acceptance run against `11a072b` recovered the mark through
the control socket and recalled camera A on preview with an epoch guard.
The independent readers verified 200 pictures, including the twelve
half-speed recall ticks and the return to delayed B. Both cameras recorded
100 pictures. All 20 control requests succeeded, with no capture gaps,
misses, late outputs, telemetry drops or driver errors.

### Local acceptance sample, 21 December 2026

At `88f2c01` the four sequential media cases checked 1,280 output pictures:
200 delayed, 240 dual, 160 external and 680 single-camera. Three missing
external B Grains and three withheld presentations accounted for all six
misses. No unexpected misses, late outputs or telemetry drops were reported.
Coverage included clearing preview, changing angle mid-shot and rejecting
stale epoch-guarded commands after restart. A separate delayed run for
`8e21580` checked all 200 pictures with a live half-to-quarter speed change
at tick 86 and no misses or late outputs.
The subsequent external freeze case checked 160 pictures, including ten
preview ticks held on A and a return to B. Only the three injected B gaps
caused misses. Neither targeted run reported drops.

The [short local regression run](../docs/running.md#short-local-regression-run)
at `706215b` used Rust 1.98.1, Linux 7.1.10-200.fc44.x86_64 and Btrfs on
local NVMe. All three release media cases passed sequentially (26.28 s).
The independent readers checked 1,120 output pictures, including three
deliberately withheld presentations. There were no unexpected misses, late
commits, capture gaps or telemetry drops. The forced-restart check passed.

In the 100-tick delayed case, the largest observed publication offsets
were 3,771 µs on programme and 7,103 µs on preview. The driver observed
194 logical reads and 200 writes. Maximum queue-to-completion times were
9,682 µs and 20,180 µs respectively. A write can span a tick while other
buffers continue capturing. This short sample does not establish tail
latency under sustained load. The one-hour endurance run remains outstanding.

### CPU-only and adapter checks

The [bounded scheduling cost experiment](scheduling-cost.md) measures
dual-camera turns and edit bursts with simulated completions. It excludes
the MXL adapter, actual NVMe service and the control socket.

`cargo test --offline --release --locked -p replay-app --test allocations`
instruments Rust heap calls on the test thread. The test first verifies that
the meter sees an allocation. After initialisation it drives two real
schedulers for 10,240 simulated ticks, with rolling capture, programme cuts,
shared preview, continuous delay, holds, cancellation and rejected edits.
At `7701594` the release check also passed with 160 live preview retimes,
exact range marks and timed freezes, checking source identity through each
transition. The 22 December extension passed with zero heap activity,
adding 159 pauses and early resumes, 159 rejected stale interruptions
and 159 guarded clears spanning both cameras. Each cycle checks that the
later, separate freeze still plays. Any allocation or free in
that interval fails the test. This covers the scheduling and residency code
on these paths, not the kernel, the driver, logging or native MXL allocations.

For a longer CPU-only run, use:

```sh
cargo test --offline --release --locked -p replay-app --test simulation -- --include-ignored
```

The extended case drives 64 reproducible sequences of 16,384 live ticks each,
varying ring size, queued clips, completion order, delays and errors. The
reference model expands clips into individual output ticks. It remembers
the first deadline across overlapping uses, even when a delayed read cannot
start until after its first use. Seed `0x2700004245` exposed that distinction
in the checker; the reduced scenario runs in the default test suite.

`delayed_edits_against_expanded_picture_identities` runs 49,152 additional
dual-camera ticks at (delay, capture lag) pairs (2, 0), (7, 0), (16, 0),
(3, 1), (7, 5) and (16, 9). It checks planned and delivered pictures on
both buses against independent lists. Each camera has a simulated disk:
reads copy the identity last written to the requested physical slot into
the registered buffer, rather than trusting the read request's source ID.
Each round marks footage, books two preview angles at independently chosen
rates, promotes either the whole sequence or an excerpt cropped by one
or two source frames at each end, rejects an overlap and sometimes cancels
the second preview angle. Every 16 ticks the test queues two future takes,
moves a preceding cut between them and attempts a conflicting take. One
tick before the first take, a stale preview selection, occupied destination
and aired destination must each leave both queues identical. Across 3,072
blocks the model alternates between keeping the take, moving it to the next
unpublished tick, moving it past the single cut and cancelling it (768
blocks each). An independent table checks both underlying selections even during
inserts. Random immediate cuts and takes fill the second half of each block.
Zero-lag runs derive a pause point from the expanded pictures in the
second programme shot and hold its second Grain for one extra tick.
Each of 381 pauses then extends by three ticks, rejecting a clock
limit one tick too short and a stale retry. The simulator issues reads
before these edits, verifies physical slot and buffer ownership through
the revision and checks that retired completions really occur at every
tested zero-lag delay. In alternating rounds they resume two
ticks early. Every delivered picture is checked through the return to
the delayed feed, including when the original mark has expired.
Lagged runs also omit different pictures on A and B, change the preview
angle during a shot and interrupt programme in alternating rounds. A
guarded interruption first rejects a stale return time and then removes
the current sequence, preserving a separate three-tick freeze after a gap.
On both buses the model counts consecutive inserted pictures to check the
return tick independently of the scheduler's clip boundaries. A miss
is required precisely when the selected picture was omitted. Each batch
of reads completes in reverse order within one tick. At delay 16, the
mark fills the remaining protection budget.

`elapsed_feed_replays_survive_mark_expiry_and_recording_wrap` checks
7,215 dual-camera ticks against a rolling history of eight elapsed feed
ticks. Each camera has exactly eight slots beyond the delay and write
reserve. Every 37 ticks the test attempts a two-tick mark, then books
quarter-speed programme and half-speed preview from the elapsed feed.
The mark expires before either insert airs. A gap rejects the joint mark
but still permits instant replay from a complete angle. The booking
interval visits all 64 phases of the gap pattern: 54 programme and 52
preview bookings succeed in each lagged run, versus 64 each without gaps.
On the last picture of each of those 340 inserts the model rejects a
stale return tick, then requests the opposite camera at the actual return.
The independent gap pattern predicts whether the switch should succeed.
Each lagged bus exercises both refusal of a missing alternate and switching
away from a missing original. The gap runs never overlap, so the first
return picture must always be present. The checker verifies every delivered
picture against simulated disk contents, including when both buses select
the same camera.

The full hold-table test uses the smallest legal recording partition.
Sixteen overlapping holds protect one Grain. Duplicate requests still
succeed at capacity, the first expiry frees one hold slot, and the last
expiry makes that Grain eligible for the next eviction.

The in-flight trim regression starts four reads and shortens programme
while preview still needs one of the removed pictures. It returns the
completions in reverse order, auditing ownership after each. Only the
unshared tail is discarded.

`Residency::assert_consistent` audits both sides of disk and buffer ownership
at each simulated presentation and at clean driver shutdown. It independently
counts pending transfers and recorded Grains, checks source uniqueness,
checks that every hold remains recorded, and verifies that all retained
delivery buffers match the active merged windows. The audit uses fixed
scratch arrays. It is kept off the live per-frame path.

The control test `bad_or_abandoned_clients_spend_budget_without_blocking_the_next_turn`
queues five local datagrams. A departed client, two invalid packets and an
unnamed sender exhaust one turn. Only the next turn processes the valid
stop command. The test checks the actual replies and control counters.
The parser mutation test substitutes all 256 byte values at each position
of a valid example of every verb and checks rejection of appended commands,
embedded NULs and malformed UTF-8.

The Linux adapter encodes a 16-bit slot and a 48-bit generation in SQE
`user_data`. Each accepted SQE, including a short-transfer continuation,
advances the slot's generation. A CQE must match the current tag before
the adapter releases the transfer. Exhaustion is fatal rather than wrapping.
One logical transfer permits at most 16 submissions; zero progress or a
negative CQE terminates it immediately. This bounds attempts, not kernel
latency. `engine/src/ring.rs` tests stale completion handling, the retry
limit, short reads and fixed-buffer reuse.

## From JPL to TigerBeetle

Gerard Holzmann's [Power of Ten](https://spinroot.com/gerard/pdf/P10.pdf)
targets C. [TigerStyle](https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/TIGER_STYLE.md)
adapts it to Zig. Here's how I'd apply the ten rules to our engine:

| JPL rule (abridged) | Rust application |
|---|---|
| 1. Simple control flow, no recursion | Explicit state transitions. No callback chains that re-enter the scheduler. |
| 2. Statically bounded loops | One long-lived driver loop. Bound each turn, including work induced by a completion. |
| 3. No dynamic allocation after initialisation | Preallocate engine pools, queues and scratch space. Exercise exhaustion paths and instrument allocations in steady-state tests. |
| 4. One page per function (about 60 lines) | TigerStyle uses 70 lines. Keep each transition and its checks readable together. |
| 5. Average at least two side-effect-free assertions per function | Check meaningful contracts on both sides of ownership transfers. Move constant relationships to compile time. |
| 6. Narrowest scope | One owner for each resource table. Keep raw addresses inside the I/O adapter. |
| 7. Check arguments and results | Validate at entry. Account for every operation result, including short success, cancellation and errors during cleanup. |
| 8. Restrict the preprocessor | Avoid build flags or macros that change scheduling semantics between production and simulation. |
| 9. Restrict pointers and indirection | Forbid unsafe code in the core. Audit the adapter's buffer lifetime, aliasing and FFI contracts separately. |
| 10. Zero warnings and frequent static analysis | Pin the toolchain, deny warnings in CI, review lint exceptions, and check release builds. |

JPL explicitly exempts deliberately nonterminating schedulers from ordinary
loop bounds. For us, shutdown and fatal errors should be explicit exits.
TigerBeetle also bounds queues, pairs assertions, and distinguishes operating
errors from programmer errors. JPL calls for a recovery action on assertion
failure; TigerBeetle favours stopping before corrupting state. It keeps
[production assertions and additional expensive simulation checks](https://tigerbeetle.com/newsletters/2025-11-07-october-in-tigerland).

## Contracts worth enforcing

**A bounded queue does not bound a turn.** The discovery switcher
(`feature/live-replay:live/src/bin/switcher.rs`) has a `sync_channel(64)` but passes `edits.try_iter()`
to `Timeline::advance`. A producer can refill it while it drains. Give each
turn explicit budgets for edits, completions, timers, evictions and submissions.
Preserve a cursor for unfinished work. Test that a busy source cannot starve
playout. Bounded iterations alone do not bound elapsed time.

**Make invalid states hard to construct.** Separate source and reference times,
validate half-open ranges and arithmetic before admission, and use generation-
tagged operation IDs when slots are reused. Bound the work implied by a request,
not just its byte length. A small message can request years of footage.
The discovery prototype's `const _: () = assert!(KEEP * CHUNK > DELAY)` in
`live/src/storage.rs` is a good compile-time example.

For the engine core, start with `#![forbid(unsafe_code)]`, `#![deny(unused_must_use)]`
and `cargo clippy --all-targets -- -D warnings`. Review explicit discards
(`let _ = ...` bypasses `unused_must_use`). Consider targeted Clippy lints
for lossy casts and unexamined `unwrap` calls. Neither Clippy nor Rust proves
that a whole turn is bounded. Require an explicit bound in review and count
work in simulation, including nested loops and callbacks.

**Keep `assert!` in release.** Check preconditions, postconditions and invariants
before irreversible actions. Never put required side effects in a check. Use
checked arithmetic for fallible inputs and enable release overflow checks as a
backstop. An invariant failure must stop the affected engine before it can
publish incorrect data. A Rust panic in a worker may only kill that thread;
test the actual process exit and recovery policy. Don't rely on `Drop` after abort.

**A failed operation is not a failed assertion.** Decide the scope of failure
before writing the handler. Suggested starting policy:

| Condition | Response to test |
|---|---|
| Invalid, oversized or truncated request | Reject or disconnect that client without partial admission or unbounded allocation. |
| Required port unavailable at startup | Report address and OS error, exit nonzero before advertising readiness. |
| Pool exhausted or peer stops reading | Backpressure or refuse new work; protect capacity for programme output. |
| Short I/O or transient error | Account for actual progress. Bound retries by time and attempts; never spin on zero progress. |
| `ENOSPC` after a successful capacity check | Stop admitting writes, keep incomplete groups unpublished, preserve retained media and serve viable reads. Fail recording explicitly if no safe recovery exists. |
| Corrupt or missing stored media | Mark unavailable, signal the affected consumer and invoke the agreed fallback. Never present another chunk as the requested one. |
| Impossible internal state, e.g. returning a still-owned buffer to the pool | Fail fast before reuse. Preserve diagnostics and test restart from partial state. |

## Test the same contract several ways

| Technique | Example |
|---|---|
| Generated values and shrinking ([QuickCheck](https://github.com/BurntSushi/quickcheck), [proptest](https://github.com/proptest-rs/proptest)) | Generate boundary timestamps, rates, capacities and ranges. Shrink a failure to the smallest counterexample. |
| Stateful, model-based properties ([proptest-state-machine](https://docs.rs/proptest-state-machine/)) | Generate add, change, remove, time advance and completion sequences. Compare desired coverage after each step with a simple independent set of chunk IDs. |
| Metamorphic testing | Split one subscription into adjacent ranges with identical residency rules. Their union must demand the same chunks, regardless of dispatch order. |
| Differential testing | Compare optimised eviction with a slow scan of the retention rules. Check eligibility rather than exact order where several victims are valid. |
| Coverage-guided fuzzing ([cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz)) | Fuzz network framing and on-disk records as bytes. Separately mutate valid message sequences to reach scheduling logic. No panic, hang or state change on rejection. |
| Bounded verification ([Kani](https://github.com/model-checking/kani)) | Check range arithmetic and small buffer state machines over all inputs within explicit bounds. Record assumptions and unwinding limits. |
| Dynamic checks ([Miri](https://github.com/rust-lang/miri)) | Exercise Rust buffer handling with simulated completions. Check real kernel and native library interactions separately. |
| Mutation testing ([cargo-mutants](https://github.com/sourcefrog/cargo-mutants)) | Would the suite notice if the last-owner check vanished or eviction changed from `<` to `<=`? |

## Deterministic simulation

[FoundationDB](https://github.com/apple/foundationdb/blob/main/documentation/sphinx/source/testing.rst)
and [TigerBeetle's VOPR](https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/internals/vopr.md)
run production logic against simulated surroundings. Give the same bounded
engine turn a clock value and a batch of events; observe its requests.
Production submits them to the kernel. A seeded simulator schedules completions
and injects failures. The independent checker must not share the scheduler's
range or lifetime calculations.

1. **Safety:** after every transition, check that no slot is simultaneously free
   and owned, no protected footage is evicted, no incomplete group is visible,
   and all reservations fit their budgets.
2. **Liveness:** [restore only the dependencies needed for progress](https://tigerbeetle.com/blog/2023-07-06-simulation-testing-for-liveness).
   Leave one client permanently stalled. With sufficient capacity and bounded
   I/O delays, the healthy client must keep receiving data. After terminal
   completions, abandoned reservations must drain within a stated turn budget.
3. **Timing:** under feasible loads, check readiness against deadlines. Under
   overload, check explicit rejection/degradation and recovery. Calibrate the
   simulator with hardware measurements; virtual time cannot establish line rate.

**First experiment:** one buffer, one disk write and two zero-copy sends.
Disconnect one client, cancel work and vary the legal completion order. Have
the simulator track kernel ownership independently. If a send result has
`F_MORE`, the buffer stays borrowed until its `F_NOTIF`; the cancel CQE isn't
the target's release. Check for both early reuse and leaks. See liburing's
[send_zc](https://github.com/axboe/liburing/blob/master/man/io_uring_prep_send_zc.3)
and [cancel](https://github.com/axboe/liburing/blob/master/man/io_uring_prep_cancel.3) contracts.

Run small exhaustive cases, regression traces and fixed seeds on each change.
Explore fresh seeds and fault distributions overnight. Record the seed,
revision and configuration before execution; minimise failing traces and keep
them as regression cases. Include crashes between individual file operations,
especially a full disk halfway through a four-track commit.

Finally, exercise the **release binary** against real `io_uring`, sockets and
a disposable size-limited filesystem. Check port conflicts, slow readers,
forced termination and restart. [TigerBeetle's Vörtex](https://tigerbeetle.com/blog/2025-02-13-a-descent-into-the-vortex/)
tests from outside the process precisely because simulation replaces these interfaces.
