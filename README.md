# DMF Replay

DMF Replay is a project for broadcasters who want to bring previously captured
media into a live [Dynamic Media Facility (DMF)](https://tech.ebu.ch/docs/white_papers/EBU_White_Paper_The_Dynamic_Media_Facility_Reference_Architecture.pdf).
The footage might be a camera angle recorded five seconds ago or an archive
clip recorded years ago.

**Status: design and research.** The discovery prototype demonstrated delayed
two-camera switching. This branch describes the new implementation and its
first acceptance test. There is no runnable build on `main` yet.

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
client to schedule a previously recorded range for normal-speed playback.

```text
Virtual camera ── MXL ──► Storage engine ◄──► Local NVMe
                               │
                        Requested frames
                               ▼
Scheduling CLI ─────────► Playout function ── MXL ──► Independent reader
```

The reader checks **which frame appeared and when**. The programme stays
black outside the scheduled range. If a frame is unavailable, playout reports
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

Later, a **GPUI controller** will let operators work with proxies while
playout uses production-quality media. An **optional cloud archive** will
extend the available footage, including recordings uploaded directly by
remote cameras. Local operation requires no cloud services.

We use the [AMWA NMOS identity and timing model](https://specs.amwa.tv/ms-04/)
to distinguish content (a **Source**) from a particular timed expression
of it (a **Flow**). An edit selects a Source; each consumer subscribes to
the Flow it needs. See the [project glossary](CONTEXT.md).

## Engineering approach

The plan is a single-threaded Rust storage engine using Linux `io_uring`.
Bounded work per turn and preallocated resources make overload behaviour
testable. The same scheduling code will run against real I/O and a
deterministic simulator. Internal assertions stay enabled in release builds.

- [Reliability research: contracts, property tests and fault simulation](research/reliability.md)
- [JPEG XL benchmark for future compressed storage](research/compression.md)

Licensed under [Apache 2.0](LICENSE).
