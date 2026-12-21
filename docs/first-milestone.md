# First milestone: scheduled playout during capture

This is the acceptance plan for the new implementation. The earlier experiments
are preserved on `discovery/original-main` and `feature/live-replay`.

## End-to-end test

1. Start the release binaries on one Linux host using local NVMe and MXL
   shared memory. An independent reader observes the programme from startup.
2. Publish a live MXL Flow of uncompressed 1080p50 v210 frames. Encode a
   unique source-frame identity in the picture so a reader can detect a
   repeated or misplaced frame even if its output timestamp looks correct.
3. Keep recording. Via the CLI, select one recorded Source, a half-open
   source time range and a future presentation time. Play once at normal speed.
4. For each output Grain, compare the observed frame identity and presentation
   time with the schedule. Check black before and after the clip. In a separate
   fault case, withhold one frame and verify black, a reported miss and the
   correct next frame at its original presentation time.
5. Verify rolling eviction and protection of subscribed footage. Stop the
   system and check temporary footage is gone. Repeat with forced termination
   and verify cleanup at the next startup.

## Boundaries

- The storage engine owns local recording, retrieval and eviction. Configure
  a capacity limit and free-space reserve per filesystem. Reclaim oldest
  eligible footage first. Refuse writes if safe eviction cannot satisfy both
  limits. Only reclaim temporary media owned by the test.
- Storage and processing exchange media locally through shared memory.
  The internal layout and whether to use a dedicated MXL staging Flow
  remain open. The first milestone needs no TCP-to-MXL bridge. TCP is the
  planned path for other clients.
- A consumer's deadline is for delivery into its buffer. The consumer budgets
  for subsequent processing. Missing a deadline does not cancel an unexpired
  requirement. See [subscription semantics](../CONTEXT.md#relationships).
- Decide timestamp encoding, media object layout and the subscription wire
  format through implementation and tests. Keep timestamps unambiguous across
  long recordings. Support gaps and out-of-order availability.

## Stability checks

- Bound each turn of the `io_uring` event loop. Exercise exhaustion of
  preallocated connection, subscription, operation and buffer pools.
- Run production scheduling logic under deterministic time and simulated I/O.
  Generate sequences of changes and completions, comparing coverage and buffer
  ownership with an independent reference model. Retain failing traces.
- Fuzz external inputs. Handle operating errors explicitly. Keep internal
  contract assertions enabled in release builds.
- Write structured JSONL events through a bounded, nonblocking telemetry
  path. Count drops and limit log retention. Correlate deadlines, availability,
  scheduling, delivery and actual presentation to explain a missed frame.
- Run a repeatable one-hour endurance experiment with concurrent capture and
  playout, rolling eviction, bounded RAM and disk usage, and no unexpected
  misses. Record hardware and workload. This is separate from routine local
  acceptance. As support grows, vary the number of active cameras during a run.

## Future option: suggested cuts

Consider letting selected processing functions treat a near-deadline edit
as a **suggestion**. If the incoming picture isn't ready at the requested
cut, continue the outgoing camera and switch on the first tick for which
the incoming picture is ready, avoiding a cut to black. Keep the outgoing
footage protected until the switch. Record the requested and actual cut
times separately.

Decide how long a suggestion remains valid, whether to preserve source-time
alignment or play the original in-point late, and what happens if a newer
edit supersedes it or the outgoing footage runs out. This is a future
playout policy; scheduled cuts currently remain exact.
