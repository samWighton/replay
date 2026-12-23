# DMF Replay

DMF Replay is a project for broadcasters who want to bring previously captured
media into a live [Dynamic Media Facility (DMF)](https://tech.ebu.ch/docs/white_papers/EBU_White_Paper_The_Dynamic_Media_Facility_Reference_Architecture.pdf).
The footage might be a camera angle recorded five seconds ago or an archive
clip recorded years ago.

**Status: working Linux implementation.** Record one or two
[external MXL camera Flows](docs/running.md#external-mxl-inputs) or virtual cameras
to a bounded local store while playing previously captured frames at normal,
half or quarter speed. Trigger an [instant replay](docs/running.md#instant-replay)
or [mark a highlight](docs/running.md#protecting-a-highlight-before-booking)
across all angles. [Dual mode](docs/running.md#two-camera-playout) supports
multi-cut timelines, [continuous delayed switching](docs/running.md#continuous-delayed-switching),
[live roll edits](docs/running.md#rolling-an-upcoming-cut)
and an independent preview output. The [native GPUI desk](docs/remote-desk.md)
controls Preview and supports [synchronised archive review](docs/review.md).

The [two-camera operator walkthrough](docs/operator-walkthrough.md) covers
marking a highlight, cueing preview, promoting to programme, switching
angles during slow motion and returning to the delayed feed.

Use the [basketball practice producer](tools/virtual-basketball-camera-generator/)
to feed Replay two synchronised angles from the standalone virtual cameras.

## Run the acceptance test

On a Linux NVMe host with `io_uring` enabled, a recent Rust toolchain, CMake
3.24+, Ninja and a C++20 toolchain:

```sh
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --release --locked --workspace
cargo test --release --locked -p replay-app --test playout -- --ignored --exact playout --nocapture
```

The last command runs a virtual camera, recorder, playout and reader. It
reserves 354 MB on the checkout filesystem, requires 20 GB of free space
beyond that, and uses a private MXL domain under `/dev/shm`. It opens no
network ports. See [requirements, manual operation and endurance testing](docs/running.md).

## What we're building towards

- **Archive playout:** cue footage from a cloud archive for a scheduled point
  in a live programme.
- **Delayed switching:** let a director review synchronised camera angles and
  revise cuts in the interval between capture and transmission.
- **Slow-motion replay:** select a moment from a recording still in progress
  and play it back at a different rate.

All three require the same operation: select media by identity and **source
time**, then present it at a specified time on the **live production clock**.
For example, a replay can show two seconds of action over four seconds while
the studio output continues at 50 frames per second.

## First milestone: play back while recording

On one Linux host, a virtual camera publishes uniquely identifiable
1080p50 frames. While recording continues, an operator uses a command-line
client to schedule a previously recorded range. At half speed the engine
reads each source frame once and presents it on two successive 50 Hz ticks.

```text
Virtual camera ── MXL ──► Storage engine ◄──► Local NVMe
                               │
                        Requested frames
                               ▼
Scheduling CLI ─────────► Playout function ── MXL ──► Independent reader
```

The reader checks **which frame appeared and when**. By default the programme
stays black outside the scheduled range. With `--dual --delay TICKS`, it
returns to the selected delayed camera instead. If a frame is unavailable, playout reports
the miss, outputs black for that frame and keeps the next frame on schedule.

The initial format is uncompressed 1920 × 1080, 50 fps, 10-bit 4:2:2 v210.
See the [milestone and test plan](docs/first-milestone.md).

## Design

The **storage engine** records to local NVMe and supplies media by time range.
A subscription describes when a consumer can accept each frame, when it needs
it and how long it will retain it. A scrubbing view can omit deadlines. A
scheduled clip can give the engine advance notice before the client is ready
to receive it.

The **processing layer** owns the presentation schedule. It can prepare media
ahead of time and publishes a continuous [MXL](https://github.com/dmf-mxl/mxl)
Flow on the production clock.

In this implementation, [the playout scheduler](app/src/schedule.rs) converts
a clip into per-Grain requirements. [The residency state machine](engine/residency/src/lib.rs)
accepts those requirements independently of playback speed or output decisions.
See [the local subscription boundary](docs/running.md#local-subscription-boundary).
The [delayed-production experiment](docs/delayed-production.md) models
processing lead, recuts and recovery from worker stalls.
Use the [pipeline checks](docs/delayed-production.md#choose-a-pipeline-check)
to distinguish an unavailable input, a late grade and an output substitution.

The **GPUI controller** works with proxies while
playout uses production-quality media. An **optional cloud archive** would
extend the available footage, including recordings uploaded directly by
remote cameras. Local operation requires no cloud services.
See [eight-camera infrastructure and costs](research/eight-camera.md)
for proposed scaling options and their limits. The
[seven-lane rehearsal](research/eight-camera.md#five-minutes-with-a-bounded-programme-return)
checks eight synthetic inputs, a timed look change, Programme and the
independent monitoring return. It regenerates delayed HQ media in RAM.
The [mixed NVMe screen](research/eight-camera.md#local-eight-input-storage-screen)
tests recording separately.

We use the [AMWA NMOS identity and timing model](https://specs.amwa.tv/ms-04/)
to distinguish content (a **Source**) from a particular timed expression
of it (a **Flow**). An edit selects a Source; each consumer subscribes to
the Flow it needs. See the [project glossary](CONTEXT.md).

## Engineering approach

The single-threaded Rust storage engine uses Linux `io_uring`.
Bounded work per turn and preallocated resources make overload behaviour
testable. The same scheduling code runs against real I/O and a
deterministic simulator. Internal assertions stay enabled in release builds.

- [Reliability research: contracts, property tests and fault simulation](research/reliability.md)
- [Colour processing: BT.709 broadcast CLF and MXL comparison Flows](docs/processing.md)
- [Hitless replay design: protection boundaries, remote control and server loss](research/redundancy.md)
- [Proxy transport: JPEG, short GOPs and competing outbound traffic](research/proxy-rate.md)
- [JPEG XL benchmark for an upstream compression stage](research/compression.md)

Licensed under [Apache 2.0](LICENSE).
