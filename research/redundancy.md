# Hitless replay: protect the picture, not the process

Design proposal · 22 December 2026 · no redundancy is implemented by this note.

**Recommendation:** run two complete, independent production paths continuously.
Choose the correct result at each receiving edge, before its fixed deadline.
Do not put failure detection, leader election, a restart, or a remote operator
on the critical path to the next picture.

## What the facility promises

Start with video. At 50 Hz, for every protected output tick, the receiver must
emit **exactly one** picture with the same active 10-bit samples, presentation
time and editorial decision as the fault-free production. There must be no
phase jump, extra delay, unexpected black, repeat, torn frame or wrong angle.
An intentional freeze or scheduled black is correct. A black replacement for
a miss is a failure of this contract, even if every output tick was populated.

Prove this for one **fail-silent or late** component at a time: a cable, NIC,
switch, disk, media process, whole server, or one power feed. A single failure
can remove an entire side, including its controller and storage. Assume the
surviving side was ready, remains within its timing budget and has independent
power, networking and timing. The system must say when these conditions are
not met. Two differing but apparently valid pictures cannot establish truth
by majority. Silent corruption, systematic software errors, site loss and a
second failure during repair require separate protection claims.

### Draw the boundary before buying redundancy

```text
 Remote camera + contribution upload                 outside by default
                  │
       redundant delivery / repair by deadline
          ┌───────┴─────────┐
          ▼                 ▼                        protected facility
  A ingress → NVMe A    B ingress → NVMe B          independent history
      ↓ local MXL           ↓ local MXL
  A replay + grade      B replay + grade             same committed plan
      ↓                     ↓
  A sender / fabric     B sender / fabric            both always on
      └──────────┬──────────┘
                 ▼
      dual-input receiver at each destination        protection ends here
                 ↓
        single consumer / distribution              separate agreement
```

- **Remote camera:** protect from the point at which both ingress paths can
  independently obtain the same timed essence. A single uploader may be an
  explicit upstream risk. If upload terminates on one server that forks the
  feeds, that server is *outside* protection. To include it, duplicate before
  termination or use two independently reachable receivers with bounded
  repair. A late upload is still useful for later replay, not for a passed tick.
- **Local camera:** a dual-output source on independent paths can move the
  boundary back to the camera outputs. Two cables into the same switch do not
  protect against a switch failure. Group common power, racks, fibre routes,
  hypervisors, NICs, clocks and dependencies by what a single fault removes.
- **Exit:** merge at every protected consumer. One central selector, encoder
  or final cable is a new single point of failure. To protect the selector,
  provide two independent receivers and carry both results to a downstream
  dual-input sink. Name the last unprotected handoff explicitly. A third-party
  platform with one publishing endpoint cannot inherit this guarantee.
- **Preview, proxies, desk and telemetry:** default to reconnectable services.
  A preview outage is visible to the operator; it must not stall programme.
  Protect preview separately if it is a contractual output.

Do not exclude faults retrospectively. Record every source gap, time outside
protection and programme defect across the whole show, with cause attribution.
Only declare a source protected when its history and live paths are qualified.

## Two different kinds of reconstruction

**Transport.** [ST 2022-7, §§6–7](https://smpte.io/doc/st2022-7/) reconstructs
RTP datagrams. Copies must have identical RTP headers and payloads; the IP
headers may differ. A receiver can fill different packet holes from each leg,
even when neither leg has a complete frame. Match stream identity, extended
sequence, timestamp and packet layout, including sequence wrap and restarts.
Size the receiver for measured worst-case skew including jitter. Table 1
specifies 10 ms for Class A and 50 ms for Class B; neither is a guarantee
about a particular network or an allowance for compute. See also
[RFC 7104](https://www.rfc-editor.org/rfc/rfc7104) on SDP duplication groups
and [RFC 7198](https://www.rfc-editor.org/rfc/rfc7198) on RTP duplication.

**Processing.** Two arbitrary servers producing the same-looking video are
not a 2022-7 pair. Prefer complete, independently validated pictures for the
first replay design. Select one whole candidate per tick; never splice halves
of different renders. This survives a server disappearing mid-picture when
the other path is intact. It does **not** fix complementary packet holes.
If packet-level merging is required too, protect the transports separately
or prove deterministic packetisation on both senders (SSRC, sequence base,
timestamp, headers, payload, slicing and pacing). Independent compressed
encoders can also have incompatible prediction state. Merge uncompressed
before encoding, or explicitly qualify the encoder and decoder handoff.

MXL is the **local** interface on each machine. No shared directory or
cross-host pointer is assumed. Use separate domains, with one writer per
physical Flow. Identify copies by logical Flow UUID and absolute Grain index
plus leg provenance. Use distinct candidate Flow IDs until equivalence is
established. The receiver publishes the logical programme once; never put
different bytes at the same immutable Flow/time address.

## Why a server can disappear without a cut

1. Both stores continuously ingest the same source time, independently of
   operator connections. Each maintains local coverage, holds and read
   ownership. Replicate *intent*, not disk slots, buffer numbers or completion
   order. A control quorum containing a witness is not a second copy of media.
2. Both processing paths resolve the same committed mapping from output tick
   to Source, input Flow, source tick, transform revision and output format.
   Resolve relative commands such as `next`, `mark-feed` and `recall` once
   into absolute intervals. Replicate the exact speed phase, freeze duration,
   promotion snapshot, underlying cut and return, not the button press.
3. Render ahead of presentation. Include all history-dependent state: decoder
   references, temporal filters, graphics state and seeds. For LUTs pin the
   actual CLF bytes and implementation, not merely the ProcessList ID. Qualify
   rounding, chroma filtering, clipping and CPU/GPU equivalence on test vectors.
4. A candidate carries show epoch, bus, output tick, committed plan revision,
   source provenance, transform revision and validity. Check completeness,
   timing and integrity. A fallback black generated for a miss is **invalid**;
   scheduled black is valid. An MXL video payload alone cannot tell these apart.
   Bind validity to the same Grain and make it available before selection;
   asynchronous diagnostic logs are insufficient.
5. At the fixed release deadline use an eligible result, regardless of host
   health alarms. If both arrive compare them; if only one arrives, use it
   and report lost protection. A late duplicate cannot replace an aired frame.
   On disagreement exclude known stale or invalid candidates. If both claim
   validity but differ, retain the designated preferred leg, flag divergence
   and suspend the equivalence claim. If neither qualifies, use the existing
   exact-tick black policy and count a programme miss.

**Current gap:** local Replay publishes on the live tick. Adding a selector
after it with no extra time cannot meet the above deadline. Introduce an
explicit render-ahead contract or add fixed downstream latency, aligned
across the production. Do not retime a late candidate as the next picture.

### A timing budget to challenge

Illustrative local design, **not measured**. For a source Grain at `S` and
presentation at `T = S + 500 ms` (25 ticks), allocate on *each* leg:

| Stage | Latest finish | Increment |
| --- | ---: | ---: |
| Contribution, repair, exact capture | S + 100 ms | 100 ms |
| Local write and eligibility | S + 160 ms | 60 ms |
| Wait for editorial decision / available slack | T − 120 ms | 220 ms |
| Read, decode, process, build candidate | T − 60 ms | 60 ms |
| Deliver complete candidate to receiver | T − 20 ms | 40 ms |
| Validate, select, pace output including clock margin | T | 20 ms |

The slower surviving path must independently satisfy every deadline. Relative
path skew fitting in a buffer does not prove absolute punctuality. A hero
edit that currently starts at `next + 3` has only 60 ms; under this proposal
it needs at least six ticks **after** the decision is installed, or a later
offered start. Never silently slide an accepted edit. The existing default
ten-Grain MXL history is 200 ms, not the 500 ms delay store.

For one 1080p50 v210 bus, four whole candidate slots per side take
`2 × 4 × 5,529,600 = 44,236,800` bytes before metadata. This is an example,
not an RTP receiver sizing rule. Two eight-camera stores each write
2.21184 GB/s; combined writes are 4.42368 GB/s. A two-minute raw window
requires 265.4208 GB **per side** before holds and headroom. The surviving
leg must already be doing the full job; do not assume it can absorb a burst
of rebuild traffic.

Both sides require a common presentation epoch, independent timing paths,
bounded holdover and monitoring of phase error. Test grandmaster changeover,
loss of sync, clock steps and re-lock against the output tolerance. Quarantine
an out-of-tolerance candidate rather than jumping the programme clock. See
[ST 2059-2](https://smpte.io/doc/st2059-2/) and
[ST 2110-10](https://smpte.io/doc/st2110-10/). Two PTP clients on one timing
tree still have a shared failure mode.

## Control and disconnection

**The desk requests edits; it does not sustain playout.** An accepted replay,
including its return, must finish without the desk. During loss of contact
follow the committed timeline, then the agreed underlying delayed feed.
Do not silently turn an indefinite operator gesture into an indefinite
on-air freeze: continuous controls require bounded, pre-agreed expiry and a
safe continuation. Losing the preview link alone must be distinguishable
from losing command acknowledgements or the programme itself.

| Failure | What the operator should see and do |
| --- | --- |
| Internet drops mid-replay | Last snapshot marked stale, age and last confirmed tick; edits disabled. Alternate desk can acquire authority. |
| Cut sent, reply lost | Outcome **unknown**, not failed. Query the original request ID on reconnect; never issue a second relative cut. |
| Old desk reconnects after takeover | Read-only resync; stale authority token rejected even if show epoch is unchanged. No queued jogs, cuts or key repeats. |
| Only telemetry disappears | Mark indicators unknown; do not infer black or trigger automatic programme failover. |
| Controller loses quorum | Existing plan and underlying feeds continue. No conflicting new edits. Report control degraded separately from media health. |

Suggested control model:

- One show epoch survives host replacement. Distinguish it from host boot ID,
  controller term, per-role authority generation and ordered edit revision.
  Current `REPLAY_EXPECT_EPOCH` protects against a restarted session only.
- Use a replicated, ordered control journal with three independent voters,
  e.g. A, B and a third control node retaining the log. Require a majority
  for authority changes and new decisions; fence stale writers at every edit
  entry point. Use stable request IDs, expected revision and an expiry tick.
  Persist the outcome with the decision. A retry returns the original result;
  reject reuse with a different payload. See [Raft, §§5 and 8](https://raft.github.io/raft.pdf).
- Before admitting a protected edit, reserve the **intersection** of media
  coverage and capacity on both sides, including holds through the return.
  Check the processing assets and deadlines too. A hold protects the disk;
  a subscription only promises an attempt at delivery. Neither proves a
  result will be ready. Prepared but abandoned reservations must expire.
- Commit the absolute plan early enough for both renderers and receiving
  edges to learn it over independent paths. A journal entry alone is not
  proof of installation. Only acknowledge *protected* once the required
  parties have installed it. A committed but unconfirmed edit is pending
  reconciliation, not safe to retry as new. Receivers must match the
  authoritative plan for that tick, never simply the largest revision seen.
  Partition during activation is a critical proof obligation: define bounded
  dissemination and a common commit cutoff, or refuse the protection claim.
  Consensus cannot guarantee bounded delivery under arbitrary partitions.
- A disconnected operator may miss the moment for a **new** cut. No system
  can infer an instruction that never arrived. For uninterrupted creative
  control provide an independent uplink and a staffed backup desk with its
  own monitoring path. On reconnect read an authoritative snapshot, reconcile
  outstanding IDs, restore proxy subscriptions, then reacquire control.

## Degradation and return to service

Report protection per bus and per required time interval, not a single
green host heartbeat. A healthy server can still lack the marked shot.

| State | Rules |
| --- | --- |
| Protected | Two qualified legs. Admit protected edits against both. |
| Single leg | Continue committed output immediately. Reject new protected edits; permit explicit, visibly degraded operation by policy. |
| Rebuilding | Returning leg is shadow-only. Restore plan, re-establish subscriptions and backfill required media at bounded priority. Live I/O wins. |
| Divergent | Quarantine known bad generation or alarm on ambiguity. No automatic oscillation between disagreeing outputs. |
| Unavailable | Neither valid by deadline. Count actual on-air damage separately from path loss. |

Rejoin only after checking timing, current epoch, committed revision, assets,
active holds, upcoming return feeds, history coverage and consecutive matching
shadow pictures. Never switch back just because the old host answers a ping.
A replacement may protect live video before it protects older replay ranges.
If retained footage exists on only one disk, show that explicitly until
backfill or expiry. Today's anonymous recording files and session-scoped
subscriptions cannot serve as restart recovery.

## Evidence required before promising zero lost pixels

Start with deterministic simulation, then independent receiver captures under
controlled faults. Keep a fault-free run with the same source timeline and
committed decisions as the oracle. Compare every active sample, output tick,
identity, programme cadence and packet continuity at the declared boundary.
Never use the sender's own success counter as the oracle.

1. Remove one path at every phase of a frame, including during an active
   slow-motion angle change and the first tick back from replay. Repeat with
   a server power loss, stalled disk, missed completion and broken clock.
2. Introduce complementary packet holes, skew at and beyond the configured
   limit, sequence wrap and stale duplicates. Separate what a packet merger
   can repair from what a whole-picture selector can repair.
3. Drop a desk before send, after commit but before reply, and during takeover.
   Partition the controller during prepare, commit and activation. Assert one
   decision per ID, no stale edits and identical receiver plans.
4. Restart a side with empty history, wrong LUT, stale term or clock drift.
   Verify quarantine, rate-limited catch-up and no forced failback. Inject a
   second fault while degraded to check truthful reporting beyond the promise.
5. Record per-leg candidate state and deadline slack, selected leg, recovery
   reason, mismatch count, coverage holes, control revision, clock quality,
   time unprotected, and receiver-observed damage. Use bounded diagnostics;
   missing evidence means unknown, never a pass.

**First design gate:** agree the ingress and exit handoffs, admissible delay,
maximum command lead time, tolerated clock error and whether new single-leg
edits are allowed. Then prove a two-leg, one-bus model with a timed return
before extending it to every function. No cloud deployment is needed to
answer these questions.
