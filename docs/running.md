# Scheduled playout on Linux

For a two-host setup, start with [rehearsal and recovery](rehearsal.md).

## Requirements

- A recent stable Rust toolchain (tested with Rust 1.98), CMake 3.24+, Ninja,
  pkg-config and C/C++20 build tools with libstdc++. Build with network access:
  [CMake](../mxl/native/CMakeLists.txt) fetches a pinned MXL SDK and dependencies
  with archive hashes. The binary links the SDK statically.
- Linux with `io_uring` fixed-buffer registration permitted. Allow at least
  64 MiB of locked memory for 12 media buffers or 128 MiB for 24 in dual
  mode (`ulimit -l` reports KiB).
  Leave at least 512 MiB free in `/dev/shm` for the live test.
- A local recording filesystem with `O_TMPFILE`, `fallocate` and `O_DIRECT`
  support. Use a dedicated root on NVMe. The acceptance test uses the filesystem
  containing the checkout. On Btrfs, Replay sets NOCOW before allocating
  extents and refuses startup if the inode lacks that flag afterward.
  There is no buffered-I/O fallback. Before registering buffers, Replay
  checks the recording inode's `STATX_DIOALIGN` requirements against the
  4096-byte aligned pool and frame size. If the filesystem omits these
  fields, Replay requires 4096-byte alignment. A short transfer that leaves
  a misaligned buffer or offset fails instead of submitting an invalid retry.

## Manual run

MXL readers check the Flow ID, video/v210 media type, progressive 1920×1080
BT.709 format and 10-bit 4:2:2 components at startup. The Flow definition
must specify a 50 Hz `grain_rate` (omitted denominator defaults to 1).
Omitted `transfer_characteristic` and `component_range` default to `SDR`
and `NARROW`; other values are rejected. The definition must fit in
16 KiB including its terminating NUL. The native adapter checks
the 50 Hz rate, host memory and row layout, then validates the exact Grain
index and completeness both before and after copying.

From the repository root:

```sh
cargo build --release --locked
target/release/replay run /dev/shm/dmf-test recordings
```

Choose an unused session name directly under `/dev/shm`. The engine owns the
session directory. Reusing its name after exit replaces that session's logs
and reclaims its MXL domain after a crash. An unrelated directory is refused.
Replay locks the session and validates existing control and log paths
before allocating recording storage. A busy session therefore consumes no
new recording space. If storage setup fails, a previous domain and its logs
remain intact; a new session retains only its marker for a retry.
Replay checks the 512 MiB shared-memory minimum after reclaiming the old
domain under the session lock. If space is still short, it keeps the old
logs and session marker so you can retry after freeing space.
Previous telemetry also survives a failed input or output open, a rejected
capture lag or a failed control socket bind. On restart Replay opens both
new segments in the fresh domain and starts the logger before replacing
the previous files. An open or worker startup failure preserves both old
segments. If installing the second segment fails, Replay rolls back the
first rename, including when there was no previous file. A process crash
between the two renames can still interrupt replacement. An unexpected
symlink or directory at either segment path stops startup before replacement.
Use the literal `/dev/shm/NAME` path without a trailing slash or symlink.
`NAME` must fit in 90 bytes so clients can address the full Linux socket
path. Replay checks this before opening inputs or allocating storage.
Restart accepts a stale `control` socket but rejects a regular file or
symlink at that path before reclaiming the old domain.
Startup and cleanup use the locked directory descriptor. The engine opens
telemetry segments relative to that descriptor and uses `/proc/self/fd` for
the socket and MXL domain. Replacing the public session name after locking
does not redirect these writes or cleanup to the replacement directory.
The camera, recording scheduler and playout function share one media thread;
the CLI uses a private Unix datagram socket. A separate thread drains telemetry.

After a few seconds, run this in another terminal. The CLI uses **50 Hz ticks
relative to the session epoch** printed at startup. The epoch is an absolute
MXL grain index. `next` is the next tick due on the programme output.
Bookings and scheduled cuts must fit the absolute MXL nanosecond clock.
The last presented Grain index (`epoch + tick`) must be at most
922,337,203,685, so multiplying by 20,000,000 ns remains representable.
The exclusive end may be one tick later.

For scripts that reuse a session path, pin the expected epoch once before
issuing edits. For example, using `jq`:

```sh
bin=target/release/replay
session=/dev/shm/dmf-test
epoch=$("$bin" status "$session" | jq -er .epoch)
REPLAY_EXPECT_EPOCH="$epoch" "$bin" inspect "$session"
```

With `REPLAY_EXPECT_EPOCH` set, the CLI prefixes each control datagram with
`@EPOCH ` within the 512-byte limit. The engine checks this in the same
turn as the command, including `clear` and `stop`. A mismatched epoch
rejects the request and the CLI exits unsuccessfully. Unset the variable
to discover a new session. This checks session time, not intervening edits
within the same session.

For scripts, check the CLI exit status before consuming stdout. JSON control
commands reject error text, malformed JSON and the wrong top-level shape.
`stop` requires the exact `stopping` acknowledgement. A failed reply does
not establish whether an edit ran; inspect the session before retrying.

`stopping` acknowledges the request. Check the recorder's exit status for
the result. On orderly stop the recorder freezes the media clock and
services outstanding transfers for up to one second before closing the
event log. Unfinished transfers after that budget or a write error fail
the run. Kernel buffer teardown can take longer. Completion does not
imply durable storage after power loss.

To inspect actual recorded coverage, use `replay available SESSION SOURCE_UUID [FROM]`:

```sh
target/release/replay available /dev/shm/dmf-test ed180445-195c-4205-a442-f69c93ab277e
```

The JSON snapshot includes `source`, `flow`, `epoch`, `next` and sorted
`ranges`. For example, `[[10,15],[40,90]]` means ticks 10–14 and 40–89 are
recorded. Pending writes and failed captures are excluded. `FROM` is an
inclusive lower bound. If `resume` is non-null, use it as `FROM` for the next
page (up to 128 ranges per reply). Each page reflects its own instant.
Inspecting coverage does not pin footage; the engine rechecks at booking.

In dual mode, use `replay common SESSION [FROM]` to find intervals recorded
on **both** angles in a single control turn. The response gives `epoch`,
`next`, input `flows` in A/B order, `ranges` and `resume` with the same
pagination rules. A gap on either camera splits the shared interval.
For example, A covering `[10,20)` and B covering `[12,15)` and `[16,24)`
returns `[[12,15],[16,20]]`. Pending reads remain recorded, but pending
writes do not count until completion.

Both `common` and `available` summarize the entire snapshot from `FROM`
onward, even when `ranges` spans multiple pages. `recorded_frames` and
`range_count` count all matching pictures and intervals. `latest_range`
is the newest contiguous interval and `longest_range` is the longest,
preferring the newest on ties. Both are `[start,end)` pairs or null if
empty. A later page recomputes these fields from its own `FROM`; do not
add page totals. Use `mark-range` to recheck and protect a chosen interval.

In delayed mode `feed_range` is the contiguous recorded interval ending
at `next - delay`, clipped to `FROM`. Use `common` for both angles or
`available` for one. For example, `[80,100)` means the last 20 elapsed
feed pictures are recorded even if newer footage is already on disk.
The field is null outside delayed mode or when the last elapsed picture
is absent from the query. It never skips a gap. `mark-feed` and
`instant-feed` recheck coverage at command time and enforce capacity limits.

Each page also reports pressure across the entire camera partition:
`empty`, `writing`, `evictable` and `protected` sum to the disk slot count.
`free_write_buffers` counts available capture buffers. An ordinary full
ring can keep recording by reusing `oldest_evictable` (a source tick).
The engine uses an empty slot first. If neither exists or there is no
free write buffer, the desk highlights the current bottleneck. Completions,
edits and expiry can change it before the next capture. `evicted` counts
displaced recordings for that camera since startup.

`replay monitor SESSION` samples the next-tick `inspection`, session totals
and `inputs` (Source, Flow, `capture` and storage `pressure` per camera) together in
one read-only control request. The second input is null in single mode.
`inspection` describes scheduled pictures. `programme_output` and
`preview_output` report what the local MXL writers actually published.
The latter is null in single mode. Each `latest` is null before the first
publication, then reports tick `inspection.tick - 1`, `late` and a `kind`:

- `present`: `camera` (0 = A, 1 = B) and `source` (session tick).
- `black`: deliberate black, including the delay filling at startup.
- `miss`: black substituted for missing media. `last_miss` holds the
  intended camera, source tick, reason and any known capture gap.

`consecutive_misses` resets on a frame or deliberate black. `last_miss`
persists so a brief fault can still be diagnosed between desk updates.
Each bus counts `miss_runs` and retains `last_miss_range` and
`longest_miss_range` as half-open output tick intervals `[start, end)`.
Both are null before the first miss. A change of camera or cause does
not split a continuous run of substituted black. Equal longest runs keep
the first interval. Multiply the interval length by 20 ms at 50 Hz.
Successful local publication does not confirm downstream reception.

Each bus's `reasons` counts substitutions by delivery state at publication.
The desk lists nonzero totals in descending order, including
`read_pool_full` for an eligible recorded Grain waiting on read-buffer
capacity. A different read can be first in the queue. This evidence
survives a later completion or a subsequent miss with another cause.
Older reports without `reasons` still show the last miss.

For a laptop controlling a separate headless Linux host, see
[Remote desk over SSH](remote-desk.md). It carries programme and preview
proxies and supports guarded preview edits without a display on the server.

On a Linux desktop with GPUI's native dependencies (including the
libxkbcommon-x11 development linker library), run the optional GPUI
client from the repository root:

```sh
cargo run --offline --locked --manifest-path desk/Cargo.toml --target-dir target -- /dev/shm/replay-drill
```

The session desk supports [Replay, Director and Engineering](remote-desk.md#switching-roles)
views. Press **1**, **2**, **3** or click a role in the header. Press
**Tab** to return to the previous view. Local socket monitoring carries
metadata; use the remote bridge for pictures or open a saved `.rpl`.

Use an existing session from the current build. The local monitor requests
samples at least 250 ms apart on a background worker. It reconnects by
session path and displays the current epoch. On failure, the desk labels
the last received pictures, hides countdowns and disables editing. Select
Engineering for the failure reason. Closing
the window leaves the recorder running. For frame-by-frame evidence use
`events` instead. The desktop crate has its own lockfile so headless builds
do not depend on GPUI.

To inspect the interface without running media, open the bundled monitor
response from the scheduling tests:

```sh
target/debug/replay-desk --snapshot desk/monitor-example.json
```

The example shows tick 9 published successfully on programme but
substituted with black on preview because a read was pending. Tick 10
has a disk gap on programme and an input gap beneath the preview freeze.
Both return candidates are still awaiting capture, not
confirmed lost. The latest gap range is half-open; a zero consecutive count
after a gap means capture resumed. Save your own with
`replay monitor SESSION > snapshot.json`. Saved snapshots are labelled
offline and never contact a control socket.

To keep the **published pictures** with that report, take a one-shot
snapshot while Replay is running:

```sh
replay snapshot "$session" > /tmp/opencode/last.rpl
target/debug/replay-desk --snapshot /tmp/opencode/last.rpl
target/debug/replay-desk --snapshot /tmp/opencode/last.rpl --png > /tmp/opencode/last.png
target/debug/replay-desk --snapshot /tmp/opencode/last.rpl --waveform > /tmp/opencode/last-scope.png
target/debug/replay-desk --snapshot /tmp/opencode/last.rpl --vectorscope > /tmp/opencode/last-chroma.png
```

The CLI reads the last published programme and, in dual mode, preview
from the session's MXL domain at the exact same absolute Grain index
(`inspection.epoch + inspection.tick - 1`). It checks the epoch again
before writing. If the session changes, no picture has been published
yet or either Grain has rotated out of history, the command fails
without emitting a partial pair. `REPLAY_EXPECT_EPOCH` applies to both
control requests. No disk recording is opened or pinned.

The binary file is `REPLAY-V210-1` plus newline, a compact monitor JSON
line, then one 5,529,600-byte v210 frame per bus in programme/preview
order. The desk shows thumbnails and full-frame component extrema beside
the publication reports. `--png` exports just the thumbnails, programme
on the left. To avoid saving full frames, pipe `replay snapshot "$session"`
into `target/debug/replay-desk --snapshot - --png > /tmp/opencode/last.png`.
Plain JSON snapshots remain readable but have no pictures to export.
`--waveform` exports the [full-frame luma scopes](processing.md#compare-a-picture-on-the-desk)
instead of thumbnails. Both planned black and black substitution produce
a flat trace at code 64; use the publication report to tell them apart.

For a full-resolution LUT check, extract a saved picture without the
desk or a running session:

```sh
replay picture /tmp/opencode/last.rpl programme > /tmp/opencode/programme.v210
target/debug/replay-desk --compare /tmp/opencode/mono.clf /tmp/opencode/programme.v210
```

`picture` accepts `programme` or `preview`. It checks the entire payload
length and `REPLAY_EXPECT_EPOCH` if set before emitting any v210 bytes.
The JSON receipt on stderr includes the output Flow, absolute Grain index
and publication record. `requested_input` links the original Source, Flow,
absolute input Grain and any declared grade. A missed picture extracts as
the black that was published; `miss` identifies the cause and the requested
input is the intended picture, not the substitute. Scheduled black has
no requested input. See [colour processing](processing.md) for the example LUT.

For optional **preview-only editing**, start `target/debug/replay-desk
--preview SESSION` against a delayed dual session. Without the flag the
desk remains read-only. The preview strip shows one mode at a time:
**Replay**, **Two angles**, **Freeze**, **Cue mark** or **Latest mark**. Select a
field to replace the strip with just its choices. Select **Back** to
cancel. Changing settings alone sends no command. For a parked start,
use [Mark, cue and roll](remote-desk.md#mark-cue-and-roll): **M**, then
**A** or **B**, then **Space** on call. While parked, **S** changes this
desk's proposed speed and running time without moving the cue or extending
its expiry. Only Roll books the playback speed. For immediate playback in **Replay**,
choose the elapsed feed duration (0.2, 0.5, 1 or
2 seconds, corresponding to 10, 25, 50 or 100 frames at 50 Hz), then
set half or quarter speed and select **Roll A** or **Roll B** to send `instant-feed`.
The strip shows the running time on preview, including repeats and slow motion.
Roll schedules playback after the server lead; it does not park a clip or
switch the broadcast to air. See [replay operations](../research/replay-operations.md).
Changing the length alone sends no edit. The selection resets to 0.2 s
when the session epoch changes. A two-second cue at quarter speed plays
for eight seconds. The desk only offers an angle with enough consecutive recorded pictures ending
at the elapsed feed edge. `monitor.inputs[].feed_range` gives that full
half-open run, or null if the last elapsed picture is missing or there
is no elapsed delayed feed. A gap resets the count for that angle alone.
`feed_break` describes the tick just before this run, or the last
elapsed tick when the run is empty. It is absent when history reaches
the start of the session. The desk shows a pending write, known capture
gap or the source tick of the replacement write (`evicted_by`) when
known. Each camera retains the most recent 64 eviction pairs; older
missing pictures may have no identified cause. A failed replacement
does not restore the previous picture.
`protectable_feed_frames` is the longest suffix of that run that fits
the camera's disk budget. A hold or insert already covering part of the
suffix can make it larger than `additional_frames`. For example, with
two free reservations and the last three pictures already protected,
five pictures fit. The desk distinguishes insufficient history from a
disk budget limit and checks both again on click.
When a camera has no free hold slot, `holds_full_until` gives its
earliest scheduled hold expiry, including camera-specific holds that
do not appear in `shared_marks`. A new shared mark needs a free slot
on both cameras. Expiry is a forecast; renewals or releases can change it.
This sampled history does not reserve media or guarantee admission. The
engine resolves the range at command acceptance and books it three ticks
ahead. During a replay, **End** requests `clear-current`
with the return tick and Preview revision seen on screen. The desk's
request expires by the first pending feed cut. Later separate bookings survive.
**Return to A** or **Return to B** appears when the alternate angle has
a recorded return picture and the engine admits a `return-cut`. This
changes the delayed feed at the scheduled return tick. Ending a replay
early does **not** move or cancel that cut. `programme_cut` and `preview_cut`
show the first pending feed selection on each bus, even under an insert.
All desk edits target preview. Counters and the monitor describe sampled
state; a booking receipt is not proof of successful playout.

**Freeze A** and **Freeze B** use the duration selector as time on
preview. A two-second freeze protects just one recorded Grain for 100
output ticks. The server selects the last elapsed delayed-feed picture
at acceptance (`next - delay - 1`), not the newest capture. It rejects
a missing picture rather than searching back across a gap. The whole
freeze must fit before the next insert, with the same three-tick lead.
The CLI equivalent is `replay freeze-feed SESSION preview SOURCE_UUID 100`.
It accepts either bus and a duration of 1–65,535 ticks. The JSON receipt
includes `speed: "freeze"`, `duration`, the single-Grain source interval
and the booked output interval `[at, finish)`.

**Two angles** plays the selected feed interval in full from
each angle. Choose A → B or B → A, at half or quarter speed. For example,
`replay double-feed "$session" preview "$b" "$a" 50 --half` plays the
last elapsed second from B for two seconds, then repeats it from A for
two seconds. Both shots share a source interval resolved at acceptance.
They form a single uninterrupted replay with one return to feed. The
desk checks recording coverage and protection budget on both cameras
and leaves room for both shots before the next booking. The recorder
commits both or neither. The JSON reply is an array of two bookings in
playout order. CLI callers can also use normal speed by omitting the flag.

`monitor.latest_mark` shows `[start, end, until]` for the hold shared by
all cameras with the latest source end. Ties prefer the later start and
then the later expiry. For example, `replay mark-feed SESSION 50 1500`
protects one second of elapsed feed for 30 seconds. With preview idle,
**Latest mark** offers **Roll A** and **Roll B** at half and quarter speed.
These recall the exact displayed interval regardless of the current feed
duration selector. The request expires no later than `until`; the server
rechecks the hold on every camera. Recall leaves the mark in place, and
the accepted preview booking protects its own media even after expiry.

**Cue mark** parks one camera on Preview and waits for a separate Roll.
The operator's own accepted selection stays pinned even when another
desk creates a later mark. The monitor includes `shared_marks` when the
complete list fits its 8192-byte response. Otherwise only `latest_mark`
can be confirmed, and the desk blocks cueing a different pinned selection.
The recorder checks that the exact parent mark exists on both cameras.
An optional selection within it changes neither camera's hold. After a
successful trimmed cue the same desk can cue the reverse angle with the
same In and Out. On the returns view **R** restores the full pinned mark.

For CLI control, use the session epoch printed by `monitor` and an
exclusive `BEFORE` computed from a fresh report for **each** operation:
`inspection.tick + 25` at most. The three command forms are:

```text
REPLAY_EXPECT_EPOCH=EPOCH replay cue-preview SESSION before BEFORE SOURCE_UUID START END UNTIL TICKS [IN EXCLUSIVE_OUT]
REPLAY_EXPECT_EPOCH=EPOCH replay play-cue SESSION before BEFORE ID --half
REPLAY_EXPECT_EPOCH=EPOCH replay cancel-cue SESSION before BEFORE ID
```

`START END UNTIL` identifies the shared hold. `TICKS` requests 5–1500
ticks of still after the lead, shortened to the remaining hold lifetime.
The effective duration must still be at least five ticks. The optional
`IN EXCLUSIVE_OUT` uses source ticks. For example, a desk In of 12 and
last picture of 17 becomes `12 18`. The receipt and `monitor.preview_cue`
identify the selected range and the server-issued `id`. `ready` means
the first Grain is buffered. Confirm `preview_output.latest` shows the
expected camera and first source tick at or after `at` before calling Roll.
Linux also checks the most recent Preview publication on admission.
A buffered picture that has not yet been published, a different camera
or source tick, and a black substitution all leave the cue parked.
Play accepts `--half` or `--quarter`, begins at the first selected frame
and must start before `finish`. Cancellation and expiry never trigger Roll.
If the parent mark changes, the parked insert becomes an ordinary freeze
and the old cue ID cannot roll it.

`next_programme` and `next_preview` in `monitor` show the earliest
future insert on each bus across both cameras. A shot starting now is
in `inspection` instead. `first_delivery` is the current storage state of
the Grain at `start` on that shot's camera. The desk shows the source
interval and highlights an unready first Grain in amber one tick before
the shot. `ready_grains` counts the consecutive read buffers ready from
`start`, stopping at the first hole even if later reads have completed.
The desk converts that count to output ticks: two ready Grains cover
eight ticks at quarter speed, and one covers an entire freeze. This is
current buffer coverage, not a prediction of later reads or publication.
The desk marks a speed busy if the selected length
would overlap the next preview shot after the advertised `instant_lead`.
For instance, with ten frames at tick 10, a three-tick lead and a booking at 33,
half speed fits exactly `[13,33)` while quarter speed does not.

The wire prefix `@EPOCH before TICK` adds an exclusive session-tick
deadline to the existing epoch guard. The desk allows at most 25 ticks
after the displayed snapshot, shortening that window to fit before the
next booking or current replay return. The engine rejects late commands before any edit.
This is a tick guard, not a wall-clock timeout. The desk allows one edit
at a time, queries a fresh snapshot afterwards, and never retries an edit.
If the outcome is unknown, check `replay timeline SESSION preview` or
the retained events before trying again.

`available` and each `monitor` pressure snapshot show `first_unready`:
the earliest hard deadline among open residency windows whose Grain is
not ready. It reports source tick, deadline, exclusive expiry and delivery
state. A missing Grain carries the same `capture_pending` and known
`capture_gap` information as the bus inspection. `backlog` counts all
unready Grains in open hard-deadline windows, split by deadline:
`overdue`, `due` this tick and `upcoming`. Merged subscriptions count once
even if programme and preview need the same picture. A ready picture
leaves these counts immediately. Future windows and best-effort requests
do not compete here. A
deadline can be in the past while the Grain is still useful. A demand
can also be for an underlying feed hidden by an insert; compare with the
actual bus before treating it as an on-air fault.

`next_prefetch` shows which recorded Grain the scheduler could read next
with the buffers currently free. This is a prediction, not an I/O submission.
It can differ from `first_unready`: in the sample snapshot B has a gap at
tick 4 but can still read tick 5 for deadline 11. A null `next_prefetch`
means no read can be dispatched now, including when all read buffers are
occupied. A null deadline on an eligible read means best effort.

`read_queue.hard` and `read_queue.best_effort` count recorded Grains
eligible for dispatch apart from read-buffer availability. Overlapping
windows count once. Unlike `backlog`, the queue excludes missing, writing,
in-flight and failed pictures and includes best-effort work. The desk
highlights `read_queue.due_or_overdue`, the subset of hard reads that
have reached their deadline without being dispatched, even when a buffer
is free. It also highlights a hard queue larger than the free pool. This indicates
that some reads have to wait, not that they will miss their deadlines.

`free_read_buffers` excludes reads still owned by the kernel, including
cancelled reads, and ready or failed deliveries retained until expiry.
When that count reaches zero, `blocked_read` appears only if a recorded
Grain would otherwise be dispatchable. The desk highlights that Grain in
amber. A fully occupied pool with no waiting read is normal.

`next_read_release`, when present, gives `[expiry_tick, buffer_count]`
for the earliest scheduled release of ready or failed read buffers.
The desk compares that tick with the blocked read's deadline. Release
at the deadline leaves no lead time for the read. This is a snapshot of
current subscriptions, not a delivery prediction: revisions can move
expiry, and outstanding or cancelled I/O retains its buffer until the
kernel returns it. Such buffers are excluded from the scheduled count.

`protected` is the sum of `held_only`, `demanded_only`, `held_and_demanded`
and `io_only`. These count recorded disk slots once each. Demand includes
future residency windows. An `io_only` slot has neither a hold nor demand:
it awaits a read completion even after cancellation. Releasing a hold
does not free a slot that still has demand or pending I/O. The read
pool reports `reading`, `ready`, `retired` and `failed` buffer counts.
`additional_frames` is the number of distinct extra source frames that
could be protected after reserving write slots, delay, holds, inserts and
disk slots pinned by outstanding reads. Cancelling an insert cannot free a
pending read's slot before terminal completion. Reusing that same source
tick counts it only once. A late read can outlive the rolling delay window:
the clock continues, but the reported headroom can reach zero and capture
can report `disk_gap` if all eligible disk slots remain occupied.
It measures disk budget only, not timeline space or delivery readiness.

### Instant replay

`replay instant SESSION programme|preview SOURCE_UUID FRAMES [--half|--quarter]`
books the most recent complete pictures from one camera in a single
command. To show the last half-second at quarter speed over two seconds:

```sh
target/release/replay instant /dev/shm/dmf-test programme ed180445-195c-4205-a442-f69c93ab277e 25 --quarter
```

The reply gives `source`, `start`, `end`, `at` and `speed`. The first
presentation is scheduled at `next + 3` to allow time for reads. The
source range ends at the camera's latest committed picture, even when the
output is following a delayed feed. Missing history, a capture edge more
than four ticks behind, a conflicting shot or insufficient capacity rejects
the command. It never falls back to an older highlight.

Use `replay instant-feed SESSION BUS SOURCE_UUID FRAMES [--half|--quarter]`
to replay what just happened on the delayed feed from a chosen angle.
At `next=150` with delay 25, `instant-feed SESSION preview "$b" 10 --half`
books camera B's `[115,125)` for preview ticks `[153,173)`. The source
window follows the underlying feed even during an insert. Only the requested
angle needs complete coverage. No mark is created; use `mark-feed` instead
to keep both angles available for later edits.

### Protecting a highlight before booking

For a live event, `replay mark SESSION FRAMES TTL` protects the same recent
interval on **every camera** in one operation. For example, `replay mark
/dev/shm/dmf-test 10 3000` saves ten frames for 60 seconds (3,000 ticks).
The JSON reply gives `cameras`, `start`, `end` and `until`. Use the returned
range with `play` or `preview` on any angle. The interval ends just after
the earlier of the cameras' newest committed frames. A gap in that range,
an edge more than four ticks behind capture, or insufficient space on either
camera rejects the whole mark. The TTL starts at the next unpublished tick.

When watching the delayed feed, `replay mark-feed SESSION FRAMES TTL`
protects the last `FRAMES` elapsed feed ticks on both angles. With `next`
at 150 and delay 25, `mark-feed SESSION 10 3000` protects `[115,125)`
until tick 3150. The anchor is `next - delay`, even during a replay insert;
capture lag is not subtracted again. This marks the underlying footage,
including pictures that may have missed their output deadline. A gap on
either camera or insufficient recorded history rejects the request rather
than shifting the window. Use the returned triple with `recall` as usual.

For an older interval found with `common`, use
`replay mark-range SESSION START END UNTIL`. For example, `mark-range
/dev/shm/dmf-test 100 110 3100` protects `[100,110)` on every camera
until **absolute** session tick 3100. It returns the same JSON as `mark`.
If either angle has lost any of those pictures since the query, the entire
request fails. Repeating an identical live triple is safe.

Use `replay marks SESSION` to recover the current list after reconnecting
or missing a reply. One snapshot returns `epoch`, `next`, `cameras` and
`marks` as `[start,end,until]` rows, soonest expiry first. Only exact
triples present on every camera appear. In single-camera mode this includes
every hold. Subtract `next` from `until` for the remaining ticks at the
snapshot. Pin `REPLAY_EXPECT_EPOCH` to the returned epoch when editing.

Each `budgets` entry identifies a camera by `source` and shows its
`free_holds` and `additional_frames`. Its `release_gain` array follows
the same order as `marks`: `[0,12]` means releasing the first mark would
free a hold slot but no extra frame capacity, while releasing the second
would recover 12 frames on that camera. Other holds, bookings and pending
reads can keep footage protected. Each estimate assumes only that mark
is released; refresh the snapshot after an edit rather than adding gains.

`replay trim-mark SESSION START END UNTIL NEW_START NEW_END` narrows a
mark on every angle in one operation. For example, `trim-mark SESSION
100 110 3100 102 109` keeps `[102,109)` until 3100 and returns the new
mark. Existing bookings keep their own protection. The trim works with
full hold tables and rejects a stale triple, an empty or non-shrinking
range, or a collision with another exact hold on either angle.

To play a mark immediately on a chosen angle, use `replay recall SESSION
programme|preview SOURCE_UUID START END UNTIL [--half|--quarter]`. For example:

```sh
"$bin" recall "$session" preview "$source" 100 110 3100 --half
```

Replay checks the exact triple on every camera and books the chosen angle
at `next + 3` in one control turn. The reply includes `at` and exclusive
`finish`. A stale mark or occupied output rejects the command. Recall
leaves the mark available for another angle. The booked shot stays protected
even if the mark expires or is released before the first picture airs.

Use the exact `start`, `end` and `until` from the mark to extend or
release the highlight on **all** cameras together:

```sh
"$bin" renew "$session" 100 110 3100 6100
"$bin" unmark "$session" 100 110 6100
```

`renew` takes a later **absolute** expiry tick, not a TTL. It works even
with full hold tables. A missing or stale triple on any camera, or an
existing hold with the proposed triple, rejects the entire edit. Matching
per-camera holds count as a mark; there is no separate mark ID. `unmark`
removes only the matching protection. Booked inserts and other overlapping
holds continue to protect the pictures they require.

`replay hold SESSION SOURCE_UUID START END UNTIL` protects the recorded
range `[START, END)` from eviction until session tick `UNTIL` (exclusive).
It does not read pictures or reserve an output. For example, to save 10
frames starting 20 ticks behind the current output for another minute:

```sh
bin=target/release/replay
session=/dev/shm/dmf-test
source=ed180445-195c-4205-a442-f69c93ab277e
n=$("$bin" status "$session" | python3 -c 'import json,sys; print(json.load(sys.stdin)["next"])')
"$bin" hold "$session" "$source" "$((n-20))" "$((n-10))" "$((n+3000))"
"$bin" holds "$session" "$source"
```

`holds` lists `[START, END, UNTIL]` triples. To release one early, repeat
the exact `hold` arguments with `release`. Each camera allows 16 holds.
Duplicates are idempotent. Overlapping holds expire independently; the
same Grain uses just one disk slot across holds and scheduled inserts.
Holds must leave the configured write slots and room for the full continuous feed reservation.
They expire with the session even if their expiry tick has not arrived.

### Scheduling a clip

To schedule and verify a clip:

```sh
bin=target/release/replay
session=/dev/shm/dmf-test
source=ed180445-195c-4205-a442-f69c93ab277e
n=$("$bin" status "$session" | python3 -c 'import sys,json; print(json.load(sys.stdin)["next"])')
"$bin" play "$session" "$source" "$((n-60))" "$((n-10))" "$((n+100))"
"$bin" verify "$session" "$((n+80))" "$((n+170))" "$((n-60))" "$((n-10))" "$((n+100))"
```

Run the three commands starting at `n=` together. They schedule one second of
recorded content two seconds ahead, then check 20 black frames, 50 picture
frames and 20 more black frames. The verifier reads the actual programme
Flow and decodes a 64-bit index embedded in the picture. It does not consult
the engine for expected frame identities.

For a half-speed replay, add `--half` to both commands. The same 50 source
frames now occupy 100 programme ticks, so extend the verification interval:

```sh
n=$("$bin" status "$session" | python3 -c 'import sys,json; print(json.load(sys.stdin)["next"])')
"$bin" play "$session" "$source" "$((n-60))" "$((n-10))" "$((n+100))" --half
"$bin" verify "$session" "$((n+80))" "$((n+220))" "$((n-60))" "$((n-10))" "$((n+100))" --half
```

```sh
target/release/replay status /dev/shm/dmf-test
target/release/replay stop /dev/shm/dmf-test
```

Ctrl+C and SIGTERM also stop the engine. The anonymous recording file is
released when the last handle closes, including after SIGKILL. On graceful
exit the MXL domain and socket are removed. The session marker and the last
two JSONL segments remain for inspection.

## External MXL inputs

For a local two-angle source, see the
[basketball practice producer](../tools/virtual-basketball-camera-generator/).

Append `--input DOMAIN FLOW_A [FLOW_B]` to `run` to attach to existing
producer-owned 1080p50 v210 Flows instead of creating virtual cameras.
Start the producer first. For example, with the producer's actual lowercase
Flow UUIDs in `flow_a` and `flow_b`:

```sh
target/release/replay run /dev/shm/dmf-receiver recordings --dual --delay 12 \
  --input /dev/shm/camera-domain "$flow_a" "$flow_b"
```

For a single input omit `--dual --delay 12` and the second UUID. The
input domain must be a separate directory under `/dev/shm`. Programme
and preview are published in the replay session's own `domain`. Stopping
replay leaves the producer's domain intact. The printed Source UUIDs
are local editorial aliases for inputs A and B, in argument order.
`status.input_flows` and `available.flow` identify the actual input Flows.
`status.input_sources` lists their upstream Source UUIDs in the same
order, with null for an absent declaration. `replay inputs` includes
`input_sources` when any producer declares one. These identify the
content for proxy pairing; use the local aliases for Replay commands.
`status.input_history` shows each reader's startup history in Grains, in
the same order as `input_flows` (null for an unused slot). For external
inputs, `status.maximum_lag` is the largest `--lag` you can use on restart
with those histories and the current delay. For example, histories of 10
and 6 permit four ticks of lag, but a five-tick delay limits lag to three.
Internal cameras report null for `maximum_lag`.

Before starting a recording, run `replay inputs DOMAIN FLOW_A [FLOW_B]
[--offset TICKS] [--lag TICKS]` against the producer. It opens each reader with the same
format and history checks as `run`, without waiting for a picture or
allocating a recording. The JSON `history` array follows `input_flows`
in argument order. `maximum_lag` is the publication offset (normally
zero) plus the shortest history minus two,
capped at Replay's 1,800-tick limit;
`minimum_delay` is the timing minimum for the requested lag on two inputs
(null for one). Check storage capacity separately with `plan`. An idle
producer can pass this check; use `status.input_health` during capture.

For a live check, let the producer warm up through its offset, then append
`--sample 1..1500`. For example, to check two seconds of production at
four ticks of sampling slack:

```sh
replay inputs "$domain" "$A" "$B" --offset 50 --lag 54 --sample 100
```

This copies each requested HQ Grain at the configured lag into one reusable
buffer, without opening a session or writing media. `sample.angles` follows
argument order. Add a zero-based `unavailable` entry to `first_grain` to
identify the exact requested Grain. `seen_one_tick_later` lists the subset
that copied successfully on a diagnostic second look, after both new
samples. A second failure does not establish permanent loss. If many
pictures appear late, try another tick of lag within `maximum_lag` and
recheck the remaining output budget with `plan`.

When both camera proxies share the production domain, check all four
Flows before starting a recording:

```sh
replay inputs "$domain" "$A" "$B" --offset 50 --lag 54 --proxies "$PA" "$PB" --sample 100
```

Without `--sample` this validates the proxy format, upstream Source,
sole production parent and zero offset. With it, `sample.proxies` checks
the **same source indices** as `sample.angles`, one tick after source time
instead of at capture lag. Allow an extra `lag - 1` periods for HQ.
Each list uses the same `first_grain` origin. This checks availability,
not pixel correspondence or delivery to the desk.

To decide whether to try `--current-wait` instead of one-tick lookback
on the camera desk, compare both against the same pictures:

```sh
replay inputs "$domain" "$A" "$B" --offset 50 --lag 54 \
  --proxies "$PA" "$PB" --current-wait --sample 100 > inputs.json
```

An independent reader starts at each source boundary. As in the camera
bridge, both exact proxy reads share one wait cutoff at source +12 ms.
A caller reaching that cutoff still checks once without waiting; copying
and scheduling can take the finish beyond 12 ms. `sample.current` gives
unavailable indices in A/B order, peak wake and finish times, and any
20 ms overruns indexed from `first_grain`. A miss or overrun fails the
combined check. The baseline still samples the same proxies at +20 ms
and production pictures at the selected lag. If only the current window
fails, keep the default lookback. Test actual JPEG and transport timing
with `--check-cameras` separately.

Redirect the paired check's stdout to `inputs.json` and open it on the
desk with `replay-desk --pipeline --inputs inputs.json`. A failed check
still produces an inspectable report if all four Flows attached. The four
strips align by source picture, not wall time. Click or step with ←/→,
press **M** for the next incomplete set, and use Page Up/Down to move
200 frames. Blue means unavailable at the requested time but seen on
a later check. A probe overrun is reported separately: one late pass
can affect different proxy and HQ source indices.

For the baseline reader, `sample.slowest_checks` keeps up to eight
turns by descending finish time, oldest first on ties. Each row uses
the same scheduled tick `first_probe_tick + turn`. All times are
microseconds from that boundary, in order: `wake_us`, `after_proxy_us`,
`after_first_hq_us` (null when no HQ was scheduled), `after_hq_us` and
`finish_us`. Subtract adjacent values **in the same row** to locate a
long interval. `followups` counts diagnostic reads after initial checks.
In a paired probe the baseline proxy Grain is tick − 1 and the HQ
Grain is tick − capture lag when those checks are scheduled. A long
interval can include descheduling as well as MXL access and copying;
it does not establish that a producer was late. `sample.current` runs
independently and does not contribute to this list.

For an overrun, the desk names the slowest turn and its longest
interval when these timings are present. `HQ 1` and `HQ 2` follow
the command's input order (relay and grade for a processor probe).
A paired-input or receiver overrun still blocks the lag comparison.

With at least 200 pictures and no clock overruns, select a picture and
press **R** to open an offline A → B cut there. The original report stays
open. The lab takes 200 pictures centred on the selection where possible,
clamping at either end. Frame numbers in the lab are relative to this
window; the Grain number identifies the original picture. To repeat a cut
at zero-based sample 120:

```sh
replay-desk --pipeline --inputs inputs.json --rehearse 120 --json
replay-desk --pipeline --inputs inputs.json --rehearse 120 --test-json > cut.json
replay-desk --pipeline --test cut.json
```

The simulation assumes one 20 ms write after a successful HQ sample.
**Extra HQ wait** adds to that time. The initial output delay allows
25 ticks beyond sampling, rounded up to whole seconds and clamped to
10–30 s. A failed first HQ check skips that picture in the model even
if seen later. It does not establish permanent loss. Proxy misses remain
separate; an on-time HQ simulation can still have an unusable proxy path.
Use **Copy test** to preserve the probe window and trace. **Copy recipe**
only shares the timing and edit settings.

The command prints JSON and fails on any unavailable first sample or
20 ms overrun, including diagnostic passes. Add `overruns` entries to
`first_probe_tick` to locate the affected clock ticks. Check
`peak_wake_us` and `peak_finish_us` for probe delays.
This tests current input availability, not disk throughput, output
continuity or the exact time of arrival.

`run` opens and validates all external readers before creating the recording
directory, allocating storage or reclaiming the old Replay domain. It keeps
those same readers for capture. A missing second Flow therefore leaves the
previous session intact.

The producer and replay engine must share the MXL TAI clock. Replay samples
the preceding tick without waiting by default (`capture_lag: 1`). Append
`--lag N` after the UUIDs for producers that take longer to finish a Grain.
For normal producers use a positive number of 20 ms ticks smaller than
each producer's MXL ring depth. `mark` and `instant` measure freshness
from this capture edge.
For session tick `t`
the stored picture is still the producer's absolute Grain `epoch + t`.
An absent, incomplete or overwritten picture increments `capture_gaps`
and logs `input_gap`. No disk slot is evicted for that missing picture.
If needed on a delayed output it presents as black at its original time.
External delayed switching requires at least `lag + 2` ticks of total delay.

For deliberately delayed HQ publication use `--offset D --lag N` on
`inputs`, `plan`, `doctor` and `run`. `N` is the **total** time from
source to recorder sample, not additional time after publication.
Both production Flows must declare the same fixed offset `D` in
`tags["replay:publication-offset-ticks"]` as one canonical decimal
string, e.g. `["450"]`. This is a Replay convention, not an MXL
standard. Untagged Flows have zero offset. `inputs` and `run` reject
missing or mismatched declarations. `plan` and `doctor` do not read
the producer's definition.

For example, with `--offset 450 --lag 453 --delay 500` (place
`--delay 500` before `--input`), HQ is published nine seconds after
source time, sampled 60 ms later, and presented 940 ms after sampling.
Only `sampling_slack = N - D` consumes MXL history. It must be positive
and leave two slots in the shortest history. Ten slots allow N from
451 to 458. The pinned MXL reader reserves the oldest physical slot
for the next writer; the current head also occupies one slot. For
example, with four slots and head 103, indices 101–103 are readable.
Index 100 is already hidden even before 104 is written. A read must
also finish before a later head moves its index out of range.
The offset changes the disk reservation, never the recorded source
tick. Early bursts can overwrite a slot and late
Grains can miss the sample. Use a paced writer, not this declaration
alone, to absorb variable transport delay.

`status.input_health` gives separate A and B counters. `attempted` counts
source ticks sampled, `queued` counts accepted writes, and `recorded`
counts successful completions, including footage since evicted.
`newest_recorded` is the highest completed source tick even when writes
finish out of order. `input_gaps`, `write_buffer_gaps` and `disk_gaps`
separate unavailable pictures from write pool and disk pressure. `last_gap`
is a source tick; `consecutive_gaps` resets at the next accepted write and
`longest_gap` reports the largest run across all causes.

`gap_runs` counts continuous capture interruptions. `last_gap_range`
and `longest_gap_range` are half-open source tick intervals, null before
the first gap. Equal longest runs keep the first. These fields also
appear in `monitor.inputs[].capture` and retained `events --summary`
input reports. For example, an input gap at 22 followed by a disk gap
at 23 gives one interruption `[22,24)` but the desk's `last_run` only
describes the disk gap `[23,24)`. An unreported source tick breaks a
retained run. An out-of-order write completion never extends or ends one.

`recent_gaps` lists up to eight missing source intervals per camera,
newest first. Each row gives `start`, exclusive `end` and `cause`
(`input`, `write_buffer` or `disk`). A change of cause or an accepted
write starts a separate run. `omitted_gap_runs` counts older runs displaced
from the list. These intervals describe capture failures, not later eviction;
use `available` or `common` to check what remains recorded.

For delayed feed inspection and output misses, Replay also keeps the
cause of each of the last 1,800 capture attempts per camera (450 bytes).
This covers the maximum feed delay even when causes alternate every
tick. Older gaps are identifiable only while their run remains in
`recent_gaps`. The per-tick history stays local to the recorder.

The `verify` command checks fixture-specific picture markers and is not
a validator for arbitrary camera content.

## Two-camera playout

The dual hardware test reads both MXL outputs independently and checks all
240 pictures. It promotes an A → B preview sequence, cancels the preview
originals and checks the resulting A → B → A programme timeline. Preview
plays an instant quarter-speed B replay, then a scheduled half-speed A replay.
While A is on air the test rolls the first programme cut from tick 92 to
95. The return to A stays at tick 104. The test also checks a rejected
overlap, read counts and retention of a held range across eviction.

```sh
cargo test --release --locked -p replay-app --test playout -- --ignored --exact dual --nocapture
```

Dual mode uses four MXL Flows, by default 24 registered buffers (allow at least 128 MiB
locked memory), and one recording file. `REPLAY_FRAMES` is the **total**,
split equally between cameras. Each half evicts independently. The test uses
96 slots (531 MB); the manual example uses 160 (885 MB). Combined recording
traffic is about 553 MB/s. Run the tests sequentially.

```sh
REPLAY_FRAMES=160 target/release/replay run /dev/shm/dmf-dual recordings --dual
```

After two seconds, run this block in another terminal:

```sh
bin=target/release/replay
session=/dev/shm/dmf-dual
a=ed180445-195c-4205-a442-f69c93ab277e
b=508e5b21-824c-4eda-9601-84be40958302
n=$("$bin" status "$session" | python3 -c 'import sys,json; print(json.load(sys.stdin)["next"])')
"$bin" play "$session" "$a" "$((n-60))" "$((n-35))" "$((n+100))"
"$bin" play "$session" "$b" "$((n-35))" "$((n-20))" "$((n+125))"
"$bin" play "$session" "$a" "$((n-20))" "$((n-10))" "$((n+140))"
"$bin" preview "$session" "$a" "$((n-60))" "$((n-35))" "$((n+100))" --half
"$bin" roll "$session" programme "$((n+125))" "$((n+130))"
"$bin" timeline "$session" programme
"$bin" verify "$session" "$((n+90))" "$((n+160))" "$((n-60))" "$((n-35))" "$((n+100))" --half --preview
"$bin" stop "$session"
```

`play` schedules programme; `preview` schedules preview. Each camera can have
16 active or upcoming clips per output. They can be booked out of order.
Clips on the same output must not overlap. Each command
is admitted separately. Both outputs publish every 20 ms, with black outside
their clips. Dual mode uses a four-tick lookahead per output. Camera B toggles
the high bit of the fixture identity, leaving its MXL timestamp unchanged.
For a single B clip, append `--camera-b` to `verify` before any `--preview`.
Both flags require dual mode. `verify` limits each run to 24 hours of ticks
and rejects an end point more than 24 hours ahead of the session clock.
Status counters aggregate both cameras and outputs. Telemetry uses `camera`
0 or 1 and `bus` `programme` or `preview` where applicable.

### Inspecting and cancelling clips

Use `replay inspect SESSION [AT]` for a snapshot of both planned outputs
at an unpublished tick (default: `next`). The result includes the session
`epoch` and absolute MXL `output_grain`. Each bus reports its editorial `source`, input `flow`,
relative `source_tick`, absolute `grain` and current `delivery` state.
`insert` gives the overriding clip or is null for delayed feed. A null bus
means intentional black; single-camera sessions omit preview. A future
picture may still be `missing` because it has yet to be captured. This is
a snapshot, not a delivery guarantee. Inspection does not consume cuts,
protect footage or trigger reads.

For `delivery: "missing"`, `capture_pending` distinguishes an upcoming
capture attempt (`true`) from a tick whose capture opportunity has passed
(`false`). This accounts for external input lag. A known gap also includes
`capture_gap` with the camera's recorded cause. A missing picture with
no pending capture and no known cause may have been evicted or its gap
history may have expired. These fields also apply to the underlying feed.

During an insert, `underlying` shows what clearing the bus would reveal
at the inspected tick. It gives the same Source, Flow, timing and delivery
fields, including any queued camera changes hidden by the insert. It is
null for underlying black and omitted when no insert is active.

During an insert, `next_split` gives the first interior cut tick at or
after the inspected tick. It is null if no cut remains in that shot.
For example, a quarter-speed shot starting at 101 can split at 105, 109,
and so on, but never at its start or exclusive finish. A freeze can split
at any interior tick for an angle change. Inspect a future tick to allow
time to send an edit. The command still checks footage, capacity and
whether the requested tick has already aired.

For `angle`, `speed` and `pause`, pass the literal `next` instead of a
numeric `CUT` to resolve that boundary when the command arrives. For
example, `replay speed SESSION programme "$a" 101 next half` received
at tick 106 of a quarter-speed shot starting at 101 changes speed at 109.
The named shot must be current and have an interior split left. Replay
does not jump to a later booking. Use a numeric cut to plan ahead and
allow extra read time when switching cameras.

`return_point` looks past all adjacent inserts on that bus. It reports
the first uncovered tick `at`, `remaining_ticks` from the inspected tick,
the absolute `output_grain` and the delayed `source` selected at return
(null for black). This includes cuts queued exactly at the return tick.
`return_point.feed` shows the first delayed picture after the block, with
its Flow, source tick, absolute Grain and current delivery state. Check
`capture_pending` and `capture_gap` there to distinguish a future capture
from a known hole before returning to the feed. This snapshot does not
request a read. The field is absent for black or beyond the clock limit.
`return_point.alternate` shows the other camera at that same source tick,
even if both buses are routed to the same Source. If `feed` has a known
gap, compare `alternate.delivery` before scheduling a cut at `at`. A
`recorded` picture still needs a read; only `ready` is in memory for
delivery. Inspection never switches cameras automatically.

When `alternate` is present, `return_point.cut_blocked_by` is null if
`return-cut` would succeed now. Otherwise it gives the rejection reason,
including an occupied tick or full cut queue. Even when inspecting a future
tick this checks the **current** replay block. The check reserves no slot;
the command checks again when it arrives.

To switch at the current replay's return, use `replay return-cut SESSION
BUS ALTERNATE_SOURCE_UUID EXPECTED_RETURN` with `return_point.alternate.source`
and `return_point.at`. For example, `replay return-cut SESSION preview "$a" 140`
queues A only if the current preview block still ends at 140, B is selected
for the return and no cut already occupies 140. The alternate Grain must
be `recorded`, `reading` or `ready`. This checks availability at command
time, not eventual read success. The resulting cut is fixed at that tick;
use `move-cut` or `uncut` if you subsequently change the replay duration.
For example, shots `[100,120)` and `[120,140)` inspected at 115 have
25 ticks remaining even though the current shot ends in five. A gap ends
the block. If the final insert reaches the clock limit, the exclusive
return tick has no representable `output_grain` and that field is null.

`replay timeline SESSION programme|preview` prints a JSON array ordered by
presentation time. Each entry gives the Source UUID, source `start` and `end`,
output `at` and `finish`, and `speed`. Source and output intervals are
half-open: `finish` is the first output tick after the shot. `inspect`
inserts and the `speed` and `instant` replies use the same fields.
Completed clips leave the timeline
automatically. The list is a snapshot; the clock keeps running.

`replay cancel SESSION programme|preview SOURCE_UUID AT` removes a clip
that has not started. Use the UUID and `at` from the current timeline.
Later clips keep their positions. The gap shows the underlying delayed
feed in delayed mode and black otherwise. Cancellation and rebooking are
separate commands.
Shared footage remains protected for the other clips that still need it.
Programme timeline operations also work in single-camera mode.

`replay clear SESSION programme|preview` interrupts the current insert and
removes every queued insert on that bus across both cameras in one edit.
It takes effect on the next unpublished tick, even partway through a repeated
picture. The response gives that tick as `at` and the number of shots
`removed` (zero on an empty timeline). In delayed mode the underlying
camera selection resumes immediately; otherwise the bus goes to black.
The other bus, pending camera cuts and explicit holds stay in place.
Each removed booking produces a `cleared` event with its original start
tick in `due` and the interruption tick in `tick`.

Use `replay clear-current SESSION BUS EXPECTED_RETURN` to interrupt only
the current contiguous block and keep bookings after the first gap. Supply
the `return_point.at` from `inspect` for that bus. For example:

```sh
view=$("$bin" inspect "$session") &&
  end=$(jq -er .programme.return_point.at <<<"$view") &&
  REPLAY_EXPECT_EPOCH=$(jq -er .epoch <<<"$view") "$bin" clear-current "$session" programme "$end"
```

If there is no insert at the next unpublished tick or the block now ends
at a different tick, the command rejects without removing any shots.
The guard checks the return time, so edits within that block that preserve
its end do not prevent interruption.

### Booking a sequence

`replay sequence SESSION BUS AT SOURCE_UUID START END SPEED [...]` books
one to four contiguous shots. Repeat the final four arguments for each
angle. Specify `normal`, `half`, `quarter` or `freeze:TICKS` for each shot.
For example:

```sh
"$bin" sequence "$session" programme 300 "$a" 100 110 normal "$b" 110 120 half
```

A occupies ticks 300–309, B occupies 310–329. If any range is missing,
overlaps an existing booking, or exceeds either camera's capacity, the
whole sequence is rejected. Accepted shots are individually editable.

A `freeze:TICKS` shot takes exactly one source Grain (`END = START + 1`)
and holds it for 1–65,535 output ticks. This preview plays ten pictures,
holds picture 110 for one second, then resumes on B at source tick 111
and output tick 360:

```sh
"$bin" sequence "$session" preview 300 "$a" 100 110 normal "$a" 110 111 freeze:50 "$b" 111 121 half
```

### Copying preview to programme

`replay promote SESSION PREVIEW_START PREVIEW_END PROGRAMME_AT` copies
up to 16 whole, adjacent future preview shots to programme. For example:

```sh
"$bin" sequence "$session" preview 300 "$a" 100 110 normal "$b" 110 120 half
"$bin" promote "$session" 300 330 400
```

The new shots begin at 400 and 410 and finish at 430. This is a snapshot:
editing or cancelling preview afterwards has no effect on programme.
A gap, partial shot, already started preview, occupied programme interval or
capacity failure rejects the entire copy. `promote` copies replay inserts;
`take` exchanges the underlying delayed camera selections.

Use `promote-range` with the same arguments to copy just the unpublished
part you want, even if the first preview shot is already running. For the
sequence above, `promote-range SESSION 305 320 400` copies five normal
frames from A and five half-speed frames from B, finishing at tick 415.
The range must be continuous and start at or after `next`. Both edges
must respect whole source frames at half or quarter speed. A freeze can
be cropped at any tick. The copy is atomic and independent of preview.

### Ending a replay early

`replay trim SESSION BUS SOURCE_UUID AT UNTIL` shortens an upcoming or
on-air clip. Identify the shot by its original output start `AT`. The
exclusive output tick `UNTIL` must be inside the shot, no earlier than
`next`, and on a whole source-frame boundary. For example, to finish a
half-speed shot starting at 300 after 20 source frames:

```sh
"$bin" trim "$session" programme "$a" 300 340
```

From tick 340 the underlying delayed feed resumes, or black in ordinary
mode. Later shots retain their original positions. A `trimmed` event
records the shortened source range. Use `cancel` to remove an entire
upcoming shot or `roll` to move a shared boundary.

### Replacing a clip in place

`replay replace SESSION programme|preview OLD_SOURCE NEW_SOURCE START END AT [--half|--quarter]`
substitutes a clip without releasing the original booking first. `AT` and
`OLD_SOURCE` identify the existing shot. `START` and `END` are the new
source range. Both cameras may be the same. The new clip must occupy
exactly the old output interval, so subsequent edits stay in sync.

For example, to replace a 50-tick shot on A at tick 300 with 25 frames
from B repeated twice, assuming those frames are recorded:

```sh
"$bin" replace "$session" programme "$a" "$b" 100 125 300 --half
```

Both storage plans must pass admission before the edit takes effect. A
rejection (including an already started shot or insufficient capacity)
preserves the original shot. Successful replacements log `replaced` or
`replaced_half` or `replaced_quarter`. Use `timeline` to check the result.

### Freezing one picture

`replay freeze SESSION BUS SOURCE_UUID SOURCE_TICK AT DURATION` displays
a single recorded picture for 1–65,535 output ticks. For example:

```sh
"$bin" freeze "$session" preview "$a" 120 300 100
```

With built-in cameras and no delay or other inserts, independently check
the still and ten black ticks on either side using
`replay verify SESSION 290 410 120 121 300 --freeze 100 --preview`.
Start the reader before tick 290. The verifier requires a one-Grain source
range and checks the last output boundary against the MXL clock.

Preview shows source tick 120 for two seconds starting at tick 300 and
returns to the underlying feed or black at 400. This is a booking: the
output interval must be free. `timeline` and `inspect` show `speed` as
`freeze` and `duration` in ticks. A freeze uses one protected Grain and
one delivery window. A late read can still serve the remaining ticks.
Promote the whole freeze, use `trim` at any interior tick to end it early,
or `clear` the bus. To show the same frozen moment from both angles:

```sh
"$bin" angle "$session" preview "$a" 300 350
"$bin" roll "$session" preview 350 360
```

The freeze above now shows A for 60 ticks and B for 40, both at source
tick 120. The return stays at 400. The other camera must still have the
picture. A cut between two freezes can roll by individual ticks while
each duration remains in 1–65,535. A freeze cannot roll against a moving
shot or accept a `speed` edit.

### Pausing a moving shot and resuming automatically

`replay pause SESSION BUS SOURCE_UUID AT CUT DURATION` holds the picture
due at `CUT` for **DURATION total ticks**, then resumes on the next source
picture at the original speed. For example:

```sh
"$bin" play "$session" "$a" 100 120 300 --half
"$bin" pause "$session" programme "$a" 300 310 50
```

Source 105 stays on air from 310 through 359. Source 106 resumes at 360,
and the replay ends at 388 instead of 340. The reply describes the still;
its `finish` is the resume tick unless the paused picture was the last
one. Use `timeline` to see the resulting separate shots.

Choose a whole-Grain boundary strictly inside the original shot, at or
after `next`. Duration must exceed the picture's normal repeat count and
cannot exceed 65,535. The edit needs up to two extra timeline slots. A
conflict on either camera rejects the whole edit; later bookings never move.

To resume early, use `replay resume SESSION BUS SOURCE_UUID FREEZE_AT
OLD_RESUME NEW_RESUME`. In the example above:

```sh
"$bin" resume "$session" programme "$a" 310 360 340
```

Source 106 now resumes at 340 and finishes its half-speed shot at 368.
The reply describes the moved shot. The new tick must be unpublished and
strictly inside the freeze. The original resume tick must still join the
freeze to a moving shot beginning on the next source frame on that camera.
The edit shortens the freeze and moves only that shot, leaving later bookings
fixed. To end a freeze without moving a following shot, use `trim`.

During a freeze, `inspect` includes `continuation` only if a moving shot
on the same camera immediately follows on the next source Grain. Use its
`at` as `OLD_RESUME`. For example, `resume SESSION programme "$a" 310 360 next`
resumes at the first unpublished tick inside the current freeze, keeping
at least one still picture. A future or expired freeze, a stale resume
point or a missing continuation rejects the command.

To hold the picture longer, use `extend-pause SESSION BUS SOURCE_UUID
FREEZE_AT OLD_RESUME NEW_RESUME`. For example, `extend-pause SESSION
programme "$a" 310 360 385` adds 25 ticks to the still and moves its
continuation to 385 at the original speed. The reply describes the moved
shot. Later bookings stay fixed. A conflict on either camera, an expired
freeze, an incorrect old resume point or a total still duration above
65,535 ticks rejects the edit.

### Changing speed inside a replay

`replay speed SESSION BUS SOURCE_UUID AT CUT normal|half|quarter` changes
speed at output tick `CUT` within a running or upcoming shot. For example:

```sh
"$bin" play "$session" "$a" 100 120 300
"$bin" speed "$session" programme "$a" 300 310 quarter
"$bin" speed "$session" programme "$a" 310 330 normal
```

Source ticks 100–109 play normally, 110–114 play four times each, and
115–119 play normally. Programme returns to the underlying feed or black at
335. Each edit returns the new suffix as JSON; use its `at` for the next
edit. A cut must be inside the named shot, at or after `next`, and between
whole Grains. A faster ending leaves any gap open. Later bookings never
move: a slower ending that overlaps one on either camera rejects the edit.
Splitting ahead of `next` requires a free timeline slot.

### Changing angle inside a replay

`replay angle SESSION BUS SOURCE_UUID AT CUT` splits an existing shot at
output tick `CUT` and switches its remaining pictures to the other camera.
Identify the outgoing shot by its Source UUID and original output start `AT`.
For example:

```sh
"$bin" play "$session" "$a" 100 120 300 --half
"$bin" angle "$session" programme "$a" 300 316
```

A plays source ticks 100–107, then B plays 108–119 at the same half speed.
The replay still ends at 340. The cut must be inside the shot, at or after
`next`, and between whole Grains. Only B's suffix must still be recorded.
Use `mark` before booking to protect both angles. A missing picture or
capacity rejection leaves the original shot in place. A successful edit
logs the shortened shot and the new booking, which can be rolled together.
This edits the insert; `cut` changes the underlying delayed feed.

### Rolling an upcoming cut

`replay roll SESSION programme|preview OLD_CUT NEW_CUT` moves the boundary
between two adjacent camera clips. Both values are session ticks. The new
tick is the **first frame of the incoming camera**. Moving the cut five
ticks later keeps the outgoing camera on air for five more ticks and skips
the first five ticks of the incoming clip. The start and finish of the
sequence and each camera's source-time mapping stay fixed.

The named cut must still exist. You can delay a cut up to and including
its first unpublished tick. At that boundary Replay retains the outgoing
mapping without pinning aired pictures; extending it needs a free clip
slot. This also applies when `angle`, `speed` or `trim` creates the
boundary at `next` and an incoming shot starts there. The correction
must arrive before publication; after that the cut has aired.
Neither tick can have aired, both clips
must remain nonempty, and the extension must still be recorded. At half
speed, move the cut by whole pairs of ticks. If either shot is at quarter
speed, move it by a multiple of four ticks. Both storage plans are checked
before either is committed. A rejection leaves the original cut and its
buffer reservations intact. A successful `roll` event records `bus`,
`previous_due` and `due` in the session log.

An accepted edit still uses exact presentation times. Allow time for reads:
a missing picture at the new cut produces black and a miss. See the
[future suggested-cut policy](first-milestone.md#future-option-suggested-cuts).

## Continuous delayed switching

Start two cameras with a 25-tick (500 ms) delay:

```sh
target/release/replay run /dev/shm/dmf-delay recordings --dual --delay 25
```

After the initial 25 black frames, programme follows A and preview follows
B. At output tick `t` both angles show source tick `t - 25`. Switching
changes the angle while preserving this time mapping. In a second terminal:

```sh
bin=target/release/replay
session=/dev/shm/dmf-delay
b=508e5b21-824c-4eda-9601-84be40958302
n=$("$bin" status "$session" | python3 -c 'import sys,json; print(json.load(sys.stdin)["next"])')
"$bin" cut "$session" programme "$b" "$((n+50))"
"$bin" routes "$session" programme
"$bin" stop "$session"
```

`cut SESSION programme|preview SOURCE_UUID AT` queues a selection. Each
bus can hold 16 upcoming cuts; sending the same tick replaces the selection.
`routes SESSION` returns both `programme` and `preview` in one control
turn with a shared `epoch`, `delay` and `next`. Each bus gives its current
underlying `selected` Source and `pending` cuts. `routes SESSION BUS`
returns `selected` and `pending` at the top level for just that bus.
An inserted replay takes priority for its whole duration, including
misses. The underlying selection continues to follow cuts during the replay,
so the output returns to the current delayed picture when the replay ends.
`timeline` shows the inserted clips; `routes` shows the underlying feed.

| Command | Delayed camera selection |
|---|---|
| `take SESSION [AT]` | Exchange underlying selections at `AT` or the next unpublished tick. |
| `move-take SESSION PROGRAMME_SOURCE PREVIEW_SOURCE OLD_AT NEW_AT` | Move both queued selections together. |
| `untake SESSION PROGRAMME_SOURCE PREVIEW_SOURCE AT` | Cancel both matching pending selections. |
| `move-cut SESSION BUS SOURCE_UUID OLD_AT NEW_AT` | Retime a pending cut to a free tick. |
| `uncut SESSION BUS SOURCE_UUID AT` | Remove a matching pending cut. |

`BUS` is `programme` or `preview`. A take updates both queues together.
If either queue is full or already has a cut on that tick, the take fails
without changing either selection. Takes exchange camera selections only;
scheduled replay clips stay on their original buses.

`take SESSION 250` uses the routes planned for tick 250, including earlier
pending cuts. It queues two explicit selections. Changing an earlier cut
afterwards does not recompute them. Use `routes` to inspect each queue;
later cuts still run at their original ticks.

Use the **pending** programme and preview Source UUIDs at the take tick,
in that order. For example, if `routes` shows programme B and preview A
queued for 250, `move-take SESSION "$b" "$a" 250 275` keeps that B/A
selection at 275. It does not recalculate a swap. `untake SESSION "$b"
"$a" 275` removes the pair. Both commands match explicit cuts, including
independently queued pairs. A stale selection, aired tick or conflicting
destination leaves both queues unchanged.

Both angles are continuously retrieved, even while off air. Budget roughly
553 MB/s each for reads and writes, plus replay reads. Delay must be at
least two ticks. Each camera reserves the delay minus any explicitly
declared production publication offset, plus its write
slots; remaining slots bound the total outstanding replay requirements on
that camera, even if some currently overlap. No additional disk is allocated.
With a fixed offset, `timing.feed_reservation_per_camera` includes all
sampling slack. `--lag` alone never reduces this reservation.

For example, when production arrives 29 seconds late and the output is
due at 30 seconds, only the last second of feed needs disk protection:

```sh
REPLAY_FRAMES=160 REPLAY_WRITE_BUFFERS=12 REPLAY_FEED_TICKS=6 \
  target/release/replay plan recordings --dual --delay 1500 --offset 1450 --lag 1451
```

Each 80-slot partition reserves 50 feed pictures and 12 writes, leaving
18 extra pictures (0.36 seconds) for holds and edits. This small ring
demonstrates scheduling; size real partitions for the longest planned
replays and simultaneous holds. A 10-second hold alone requires another
500 slots per angle beyond the feed and write reservations. The upstream
production path still has to supply the original media on time.

In delayed mode the default eight read buffers per camera cover two ticks of the
continuous feed and three ticks per replay bus, including the current tick.
This leaves room for a preview insert even if programme and the delayed
feed have already prefetched all their eligible pictures. Cancelled reads
still own their slots until completion.
`REPLAY_FEED_TICKS` extends only the continuous feed. Each extra tick
adds one fixed read buffer per camera, keeping three ticks available
per insert bus. The count includes the due tick; actual read time is
shorter because capture, publication and dispatch take part of a period.
An external camera that hasn't arrived yet cannot benefit from early reads.
Run the local, 354 MB delayed-mode acceptance test with:

```sh
cargo test --release --locked -p replay-app --test playout -- --ignored --exact delayed --nocapture
```

## Limits and semantics

The storage adapter checks the preallocated length at startup and rejects
writes crossing that boundary before queueing. It rejects append descriptors
and limits the registered buffer pool to 256 MiB, including alignment padding.

| Environment variable | Default | Meaning |
|---|---:|---|
| `REPLAY_FRAMES` | 100 | Total slots, up to 1800 per camera, even in dual mode; each 5,529,600 bytes |
| `REPLAY_WRITE_BUFFERS` | 4 | Fixed capture buffers per camera, 4–12, independent of read capacity |
| `REPLAY_FEED_TICKS` | 2 | Delayed feed read window, 2–6; above 2 requires `--dual --delay` at least that large |
| `REPLAY_CAP_BYTES` | 1000000000 | Reject a ring larger than this before allocating it |
| `REPLAY_RESERVE_BYTES` | 20000000000 | Required space beyond the ring; rechecked during recording |
| `REPLAY_WITHHOLD` | unset | Test fault: suppress retrieval of this one source tick |

Each camera needs at least `REPLAY_WRITE_BUFFERS + max(delay, 1)` disk slots.
Choose the write budget before starting. Each extra slot costs 5,529,600
bytes of registered memory per camera and reduces independent protection
by one frame at a fixed ring size. It absorbs longer write stalls, not
sustained overload. Instant replay still refuses footage more than four
ticks behind expected capture.

The default ring is 552,960,000 bytes. Its time coverage varies as protected
frames displace newer recordings. The budget applies to one engine's recording
file; the filesystem reserve is a check, not a quota. The engine holds an
exclusive lock on its recording directory.

`replay status SESSION` reports `recording_space` from the last successful
reserve check. `available_bytes` already accounts for the preallocated
`recording_bytes`. `headroom_bytes` is the remaining space above
`reserve_bytes`; `minimum_headroom_bytes` is the lowest sampled margin
since preallocation. `btrfs_nocow` is true for a verified Btrfs recording
inode and false on other filesystems. Reading status adds no filesystem query. These byte
counts describe the filesystem, while `available` reports how many more
frames can be protected inside the fixed ring.

`status.direct_io` reports the active ring's `memory_alignment_bytes`
and `offset_alignment_bytes`. A `source` of `statx` means the inode
reported its requirements; `fallback` means Replay enforces 4096 bytes
for both. Both modes require `O_DIRECT`. These values come from startup,
without a filesystem query on each control request.

Use `plan` on an **existing** directory to check space before recording:

```sh
REPLAY_FRAMES=160 target/release/replay plan recordings --dual --delay 25
```

This reads filesystem capacity without creating files, locking the directory
or starting media. It uses the same frame, cap, delay and reserve checks as
`run`. In this example `layout.recording_bytes` is 884,736,000 and
`layout.protection_per_camera` is 51 frames (80 slots minus 25 delay and
four writes). A space shortage returns JSON with `shortfall_bytes` and a
nonzero exit status. Invalid settings fail before checking free space.
`frame_range` gives the inclusive range of total `REPLAY_FRAMES` values
that fit the current delay, camera count, byte cap, process file size limit, filesystem reserve
and 1,800-slot **per-camera** limit. Use even totals in dual mode. For example, with
`--dual --delay 25`, the minimum is 58 slots (25 delayed pictures and
four writes per camera). If the requested ring is too large for the
available space, the range still shows whether a smaller ring could fit.
Null means even the minimum would breach the budget.

For a 30-second dual delay at 50 Hz, check the full ring without allocating it:

```sh
REPLAY_FRAMES=3600 REPLAY_CAP_BYTES=20000000000 target/release/replay plan recordings --dual --delay 1500
```

This needs 19,906,560,000 bytes plus the default 20 GB reserve. Each camera
gets 1,800 slots: 1,500 for delay, four for writes and 296 for additional
protection. The minimum 3,008 total leaves no additional protection. The
default 1 GB cap requires an explicit override for either configuration.
Admission checks capacity only; it does not measure sustained I/O or include
an eager processing stage.

For the [write-stall trial](../research/eight-camera.md#thirty-second-delay-trial)
use the same settings with `REPLAY_WRITE_BUFFERS=12` on **each** of
`plan`, `doctor` and `run`. The 30-second dual plan then needs 40 registered
buffers (221,184,000 bytes), at least 3,024 disk slots and leaves 288 frames
per camera for additional protection at 3,600 slots. Check available
locked memory before choosing this size.
Adding `REPLAY_FEED_TICKS=6` brings the dual total to 48 registered
buffers (265,420,800 bytes), still under the 256 MiB limit. The ring
size and protection budget do not change with the read window.

`layout.file_size_soft_bytes` is the process's `RLIMIT_FSIZE` (null for
unlimited). `file_size_shortfall_bytes` reports any deficit separately from
free space. Both cameras share one recording file. If the file would exceed
the limit, `plan` exits nonzero after printing JSON and `run` refuses before
creating the session, avoiding a possible `SIGXFSZ` during preallocation.
Planning and recording use the same count of blocks available to ordinary
users. Both reject read-only mounts, impossible block counts and byte-count
overflow. Recording repeats this check after allocation and during capture.
The check is a snapshot: `run` still verifies preallocation, filesystem
support, actual remaining reserve and input configuration separately.

For an external producer, append `--lag TICKS` to `plan` without opening
an MXL domain. Use `--lag 1` to model the default external lag. Omitting
it models the internal cameras. With 160 slots, `--dual --delay 25 --lag 3`
reports `timing.minimum_history` of five Grains per input and an inclusive
`timing.delay_range` of `[5,76]` ticks. This range reserves four write
slots per camera; the maximum leaves no separate protection budget.
It is null for one camera or when no delay fits. A requested delay outside
the range fails. `run` checks each actual producer's history at startup.

`plan` also reports `fixed_buffers.slots`, the aligned `pool_bytes` and
the process's `memlock_soft_bytes` (null for unlimited). A positive
`memlock_shortfall_bytes` means the pool alone exceeds the soft limit.
This is advisory and does not affect the disk-space exit status. Privileges
and existing locked pages can affect registration. The check uses the same
pool layout as `run` without allocating or registering any buffers.

`shared_memory` reports available, required and shortfall bytes for a new
Replay session in `/dev/shm`. The 512 MiB threshold is advisory in `plan`:
restarting a session can reclaim its old domain before `run` enforces the
minimum. The separate practice producer checks for 768 MiB before opening
its two writers, allowing 256 MiB for the producer plus the receiver budget.

`play SESSION SOURCE START END AT [--half|--quarter]` books a fully recorded range `[START, END)`.
It reserves selected frames against eviction and leaves the configured write slots per camera
for ongoing capture. The engine
reads up to eight programme frames ahead into registered buffers; playout uses
the ready buffer directly for publication to MXL. Half speed shows each frame
twice and quarter speed four times, without interpolation. `preview` and
`verify` accept the same speed flags. The read buffer expires after the
**last** use: if a read completes between ticks, only the missed ticks are black.
In-flight storage stays protected until the actual I/O
completion.

## Local subscription boundary

Each camera Flow has one `Residency` instance shared by its local outputs.
The playout scheduler owns the programme clock and
converts a clip into a bounded list of requirements. For example, at half
speed in single-camera mode, a Grain first shown at tick 110 has:

- earliest acceptable delivery **103**, the start of the eight-tick lookahead;
- delivery deadline **110**, since the v210 picture needs no decoding;
- exclusive expiry **112**, after the second use.

Storage protects the recording as soon as the request is accepted. It issues
reads only inside the window, prioritising the earliest deadline among eligible
Grains. Requests without deadlines follow those with deadlines. A late read
can still deliver until expiry. Playout chooses the picture or black for each
tick, then advances storage time after publication.

`Residency::replace` validates a complete local snapshot before changing live
state. It accepts up to 1,800 entries, reserving four disk slots for capture.
Overlapping or touching windows for a Grain share one delivery with the earliest
specified deadline. Disjoint windows release the read buffer between uses
while protecting the disk recording. Missing Grains become eligible as writes complete, even
out of order; the CLI separately requires fully recorded clips.

An empty snapshot cancels demand. Cancelled or expired reads keep their disk
and buffer reservations until completion, then discard the result. The local
snapshot is an implementation of the [subscription model](../CONTEXT.md);
the network protocol remains open.

## Observing a run

Between frames the driver waits on the `io_uring` descriptor and the control
socket with a timeout derived from the next MXL TAI boundary. It submits
pending work before waiting and rechecks the clock on every wake. A wait
is capped at 20 ms, including during the startup countdown.

`replay metrics SESSION` returns cumulative timing distributions for the
current session. `reads` and `writes` measure elapsed time from queueing a
logical transfer to observing its terminal completion, including submission,
short-transfer continuations and polling delays. These are application-visible
latencies, not isolated device service times. Completed operations include
errors and discarded reads; simulated withheld reads never enter the ring.
`capture` and `publish` each measure the complete stage across all cameras
or outputs, once per tick.

`programme_offset` and `preview_offset` measure the time from the intended
MXL frame boundary to the return from that output's publish call. They use
the MXL TAI clock, rounded down to microseconds. Each `present`, `black`
and `miss` event includes this value as `offset_us`. At 50 Hz an offset
of 20,000 µs or more counts as late.

`metrics.programme` and `metrics.preview` count what went to each bus.
`pictures` gives successful presentations from A and B, including repeats
and inserts. `black` counts intentional black only. `misses` counts black
substitutions, broken down by `reasons` below. `late` counts late commits
independently of content. `last_miss` reports the output tick, camera
(0 for A, 1 for B), source tick and reason. `consecutive_misses` and
`longest_miss` are measured in output ticks. These counters survive event
log rotation. An unused preview has zero counts.

`metrics.programme.cameras` and `metrics.preview.cameras` give session
totals for each camera in A, B order. They use the same `present`, `miss`
and capture-cause counters as `events --summary` below. Unlike the retained
event counts, live totals include presentations whose log rows were dropped
or rotated out.

When a `not_recorded` miss matches an exact source tick in that camera's
recent gap history, `last_miss` and the `miss` event include `capture_gap`
(`input`, `write_buffer` or `disk`). The cause is saved at presentation.
An absent field means no matching capture failure was known; older gaps
may have fallen out of history.

`miss` events also record the observed storage state in `reason`:

| Reason | At the presentation tick |
|---|---|
| `not_recorded` | No recorded Grain or pending write |
| `write_pending` | Capture has not completed |
| `read_pool_full` | Recorded and eligible at publication, but every read buffer was occupied |
| `not_dispatched` | Recorded but no read issued, without evidence of read-buffer blockage |
| `read_pending` | Read issued, no terminal completion observed |
| `retiring` | A cancelled read still owns the slot |
| `read_failed` | Read completed with an error |
| `withheld` | Fault injection suppressed the read |

Each distribution gives `samples`, `p50_le_us`, `p99_le_us` and `max_us`.
Percentiles are upper bounds from fixed buckets, capped at the observed
maximum. Timings are in microseconds; a null latency means no samples.
`oldest_inflight_us` reports the age of the oldest outstanding transfer.
`peak_inflight`, `inflight`, `errors` and `discarded` span all partitions.
`control` reports datagrams `received` (including the metrics query),
`rejected` commands, `ignored` senders without a supported reply address,
and `unanswered` requests whose reply failed. A failed reply does not undo
an accepted edit. `full_turns` counts turns consuming all four datagram
slots. `max_turn_us` measures the longest nonempty control batch completed
before the query. Commands are limited to 512 bytes; replies to 8 KiB.
Individual terminal I/O events also carry `io_us` in the JSONL log.
For transfers lasting at least 20 ms, `prior_poll_us` is the transfer's
age at the **start of the preceding successful completion poll**, rounded
down. Zero means no earlier poll within ownership or less than 1 µs.
For example, 205,000 µs total with 201,000 µs at the prior poll shows
the driver was still checking completions near the end. A value near
zero warrants investigating the service loop too. Neither value isolates
device latency: submission, retries, scheduling and polling all contribute.
`events` includes this evidence on `slowest` when present; older rows
and shorter transfers report null there.

`monitor` can also carry `io_timing.reads` and `io_timing.writes`
across both cameras. Each has `pending`, `oldest_us` (null when idle)
and optionally `slow` with a count of terminal transfers reaching
20,000 µs, the session `peak_us` and `prior_poll_us` **for that peak**.
This includes failed transfers and discarded reads. The recorder omits
`io_timing` when idle without slow history, and drops it ahead of shared
marks if necessary to fit the bounded reply. Missing timing is not
evidence that the ring is idle. The application collects this from its
existing slot timers; the storage engine has no new reporting duties.

The telemetry worker serializes into a fixed 768-byte buffer including the
newline. Oversized rows count as dropped and never enter either segment.

`status` reports occupancy, eviction count, missed frames, late MXL commits,
capture gaps and telemetry drops. A late commit means publication finished
after its 20 ms slot. A miss means the expected picture wasn't ready, even if
its black replacement went out on time.

After stopping Replay, `replay events SESSION` emits both retained JSONL
segments in sequence order. For example:

```sh
target/release/replay events /dev/shm/dmf-test | jq -c 'select(.kind == "miss")'
```

The command validates both segments before printing, honours
`REPLAY_EXPECT_EPOCH` and refuses an active session or mixed epochs.
With the guard set, both export and summary require at least one complete
row to verify the epoch. Without it, an empty snapshot is valid.
It warns on stderr and skips an unterminated final row after a crash.
Logs from before per-row epoch tagging must be read directly.

`replay events SESSION --arrivals FIRST` exports 200 consecutive A/B pairs
starting at the specified source tick for [pipeline rehearsal](delayed-production.md#rehearse-uneven-hq-delivery).
Each number is the next recorder tick at write completion minus the
source tick. Only explicit capture gaps become `null`. Missing attempts,
missing completions, write errors or contradictory records in the window
fail the export before any data is printed. Choose a window inside both
cameras' retained history, before writes completed during shutdown.
These `drained_write` events count toward `inputs[i].recorded` and
`inputs[i].drained_writes` in the summary. The arrival export rejects
them because the frozen tick cannot date their availability.

`replay events SESSION --summary` counts retained `present`, intentional
`black` and `miss` rows separately for programme and preview. Each bus
reports the first and last retained output ticks, `first_miss` and
`unreported_ticks` between those endpoints. `reasons` uses the same miss
categories as live metrics. `longest_miss` counts consecutive missed output
ticks, including repeats of a single Grain. Runs can cross segment boundaries
but stop at an unreported tick. The same `miss_runs`, `last_miss_range`
and `longest_miss_range` fields as the desk cover only retained evidence;
`consecutive_misses` ends at the last retained output row. A missing report does not
establish a missed picture. `sequence_gaps` counts absent sequence numbers
inside the retained span, `partial_tails` counts skipped fragments, and
`last_reported_drops` is the cumulative counter in the last complete row.
`first_reported_drops` gives the baseline at the start of the retained
rows. `reported_drop_increase` is the difference between those samples,
not a count of missing pictures. All three are null without complete rows.
The summary rejects a decreasing counter, including across segment rotation.
Queue drops can occur before sequence assignment, so these counts are
not additive. A rotated log covers only the retained portion of a session.

Each output row records `origin`: `insert` (including parked stills),
`return` (the first output after a contiguous insert block), or `base`
(ordinary feed or scheduled black). The `boundaries` summary per bus
counts insert ticks, returns, late returns (offset ≥ 20,000 µs), scheduled
black returns and missed returns. Late can overlap either black or miss.
`last_return` and `first_problem` (first late or missed return) include
the exact tick, camera and source tick where applicable, offset and any
miss cause. Older logs contribute `unclassified_ticks`; no boundary is
inferred from a camera change or missing telemetry.

Each bus's `cameras` array splits `present` and `miss` counts by camera A
and B. Intentional black belongs to neither camera. For `not_recorded`
misses, `input_gap`, `write_buffer_gap` and `disk_gap` count output ticks
with a known capture cause. `unknown_gap` means the miss row carried no
cause. A single missing Grain repeated at half speed counts twice here,
even if its original capture attempt has rotated out of the log.

`inputs[0]` and `inputs[1]` summarize cameras A and B. `first_source`
and `last_source` are inclusive capture-attempt ticks. `input_gaps`,
`write_buffer_gaps` and `disk_gaps` count known failures. `longest_gap`
counts consecutive failures even when the cause changes, but breaks at
an unreported attempt (`unreported_sources`). `queued` counts submitted
writes; `recorded` and `write_errors` count completions independently.
When a slot is reused, `write.evicted_source` identifies the previous
source tick on that camera. The retained summary counts these events as
`evictions` and reports `last_evicted_source`. The most recent eviction
can be an older tick than its predecessor when a hold expires. A failed
replacement does not restore the previous picture. Older logs without
the field provide no eviction evidence.
`first_write_error` gives the first retained failed completion's sequence
number, source tick and OS error code (`seq`, `source`, `code`), or null.
The first completion need not have the earliest source tick.
Completions can arrive out of order or after their submissions rotate
out, so subtracting these totals does not give the outstanding write count.

`reads[0]` and `reads[1]` count retained storage read submissions (`queued`)
and completions (`ready`, `discarded`, `errors`) independently for A and B.
`withheld` counts injected `REPLAY_WITHHOLD` faults separately: these
requests never reached the disk and do not count as submissions or errors.
Repeated fetches of one Grain count separately. `discarded` means a successful
read was no longer needed when it completed, for example after a replay edit.
`first_error` identifies the first retained read failure by `seq`, source tick
and OS error `code` (−1 if unavailable), or is null. Check each bus's `miss`
count separately to see whether pictures were missed.

Use `inputs[i].write_latency` and `reads[i].latency` to investigate a
stall on camera `i`. These use the live metrics histogram bounds, but
only for retained completions with `io_us`, including errors and discarded
reads. `slowest` identifies the first maximum by sequence, source and
completion kind. Missing timings contribute no samples. `at_least_20ms`
counts transfers lasting at least one picture period, **not** missed
deadlines: read lead and write capacity determine how much delay fits.

Read `events.jsonl` and `events.jsonl.1` in the session directory, ordered
by `seq` within each session. Every row includes the session `epoch`, even
after the `start` event rotates out. For a `present` or `miss` event,
`epoch + due` identifies the absolute output Grain and `epoch + source`
identifies the requested input Grain. Each segment is limited to 4 MiB.
`elapsed_us` is measured on the producer's
monotonic clock. `accepted`, `accepted_half` and `accepted_quarter` mark playback rates.
`accepted_freeze` records a still. Clip edits include `finish`, the exclusive
output end, so a freeze's duration is `finish - due` even after a trim.
For the dedicated Preview transport, `cue.id` identifies the cue within
the session epoch and `[source, cue.end)` is the selected input range,
even on a still whose clip covers only one source frame. `accepted_freeze`
with `cue` records Park. Cancel records `cancelled`; Roll records `trimmed`
for the shortened still and `accepted_half` or `accepted_quarter` for the
moving clip. These are committed schedule edits, not proof of publication
or of which desk initiated them. Ordinary freeze commands and older logs
omit `cue`. See the [rehearsal trace](rehearsal.md#trace-a-parked-cue).
For `read` and `ready`, `due` is the first planned use of that source frame.
For `present` and `miss`, it is the individual output tick. `tick` is the
next programme tick at event time. `discarded` records successful reads whose
results were no longer wanted when the completion arrived.
`detail` contains the epoch on `start`, exclusive end on `accepted`, disk slot
on `write`, errno on I/O errors and lateness in ticks on output events.
Check `dropped` before interpreting an absent event.
On orderly shutdown the `stopped:` summary includes drops detected while
draining the telemetry queue, even if no later row could report them.
Each camera line reports recorded/attempted pictures, queued writes with
no successful completion (`unconfirmed`), and gaps by cause. A failed
shutdown can leave unconfirmed writes even with zero capture gaps.
After a write error the worker tries to truncate a partial row back to
the last complete newline and counts subsequent events as dropped.

### Preview cue evidence

After shutdown, `replay events SESSION --cue ID` checks both retained
segments. Pin `REPLAY_EXPECT_EPOCH` because cue IDs restart each session.
The JSON report includes the retained Preview transport edits in sequence
order, the selected camera and source range `[start,end)`, and the log's
drop, gap and partial-tail evidence. If no matching edit remains, the
command exits nonzero. A retained park without a Roll row gives `roll:
null`; that alone cannot distinguish expiry from a missing edit record.

`park` compares the selected first picture with the Preview insert ticks
from `accepted_freeze`. Its `finish` reflects a retained trim, moving
start or Cancel. `repeats` is the resulting still length in ticks.
Cancelling before the first scheduled tick gives an empty interval,
not a missing picture. Without the original freeze edit `park` is null,
even if a later cancellation or Roll survives. With missing edit rows
the comparison can extend beyond the actual still; check the log gaps.

Given a retained Roll, the check compares the **original booking** with
each Preview publication in `[at,finish)`. Each source frame should appear
twice at half speed or four times at quarter speed. For both `park` and
`roll`, counts partition the corresponding interval:

- `matched`: published insert on the expected camera and source tick.
- `different`: another picture, including feed after early End. Even a
  matching camera and source must have explicit insert origin.
- `miss` and `black`: substituted and scheduled black respectively.
- `unreported`: no retained publication for that tick, including a
  recording stopped before the booking finished.

`late` counts reported ticks independently. `first_difference` excludes
missing rows; check `first_unreported` separately. `first_return` is the
first explicit return observed from `at` **through** `finish`, including
the tick just outside the booked run. A null return can mean an adjacent
insert or missing evidence. An intentional later edit can change what
plays. Matching pictures prove neither command authorship nor external
switcher tally.

Use these three publication records to interpret the counts:

- `difference_publication` describes the first reported mismatch inside
  the booking, including a substitution or early return.
- `return_publication` describes the first explicit return. Check `kind`
  even when `first_return == finish`: a return can publish black.
- `finish_publication` describes the tick **at** the exclusive end, even
  if another insert follows immediately or the feed returned earlier.

Each record is null if that evidence is absent. For `present`, `camera`
and `source` identify the picture published. For `miss`, they identify
the requested picture replaced by black; inspect `reason` and `capture_gap`.
`offset_us >= 20000` means late. The finish tick is outside the run's
counts, including `late` and `miss`.

## Short local regression run

From the checkout, with the native build and Cargo dependencies cached:

```sh
cargo fmt --all --check
cargo clippy --offline --locked --workspace --all-targets -- -D warnings
cargo test --offline --locked --release --workspace
cargo test --offline --locked --release -p replay-app --test simulation -- --ignored --exact million_tick_programmes
cargo test --offline --locked --release -p replay-app --test playout -- --ignored --skip endurance --test-threads=1 --nocapture
```

The default `input_startup` tests use idle producers. They verify that a
missing second Flow or a lag reaching the writer-reserved slot leaves producer
files, the old session domain and logs intact without creating a recording.

The final command runs the four media tests sequentially. The largest
recording file is 96 frames (530,841,600 bytes). Total bytes written exceed
the file size because the tests exercise repeated eviction and reuse.

| Test | Output pictures checked | Expected misses |
|---|---:|---:|
| `playout` | 680 | 3 deliberately withheld presentations |
| `dual` | 240 | 0 |
| `delayed` | 200 | 0 |
| `external` | 160 | 3 deliberately absent camera B pictures |

The external case runs two producers in another local MXL domain, checks
recovery following a gap, attributes the final preview miss at tick 24 to
missing input B at source tick 16 and checks common coverage. Programme
switches a running insert from B to A, pauses on source tick 8 for eight
ticks, then resumes at half speed. Preview holds source tick 7 for ten
ticks, switching angles halfway through after a one-tick roll. Both shots
outlive the original mark. The producer's last Grain must remain readable
after Replay exits.

The delayed test covers a take, queued angle changes and an early trim.
It recovers a highlight through `marks`, recalls A at half speed over the
delayed B preview and checks all twelve pictures followed by the return
to B. It then reuses the mark after disk wrap, slowing programme from half
to quarter speed while clearing the independent preview insert. These
short runs check correctness, not sustained throughput.

## Endurance experiment

The reader checks every frame while the CLI books another clip each second.
The test samples engine RSS and status, checks rolling eviction and fails on
misses, late output, telemetry drops or capture gaps. Duration is explicit.

```sh
REPLAY_SOAK_SECONDS=10 cargo test --locked --release -p replay-app --test playout -- --ignored --exact endurance --nocapture
```

Set `REPLAY_SOAK_SECONDS=3600` for one hour. The recording footprint stays
at 354 MB, but the uncompressed input **writes about 995 GB per hour**.
Record the hardware and filesystem with results; this is an optional
hardware experiment, not a routine build gate.
