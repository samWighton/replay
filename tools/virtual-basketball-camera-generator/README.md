# Virtual Basketball Camera Generator

The generator lives in the separate `virtual_basketball_camera` repository.
The [original brief](BRIEF.md) describes its design. Replay only needs
two synchronised MP4 proxies and local `ffmpeg` and `ffprobe` executables.

Tracking data © SkillCorner, from
[SkillCorner Open Basketball Data](https://github.com/SkillCorner/opendata-basketball).
Keep the attribution visible on each feed.

## Using the cameras with DMF Replay

Allow 768 MiB free in `/dev/shm` before starting the producer, including
512 MiB for the Replay receiver. From the Replay root, choose two 50 fps
angles from the same render:

```sh
set_dir=../virtual_basketball_camera/renders/practice-01
cargo run --offline --locked --release -p replay-app --example practice -- \
  "$set_dir/wide.mp4" "$set_dir/tight.mp4"
```

In a second terminal, append the printed `--input ... --lag 3` line to
`target/release/replay run /dev/shm/practice-replay recordings --dual --delay 12`.
Use an existing recording root with adequate reserve. Check `replay status
/dev/shm/practice-replay` and `replay common /dev/shm/practice-replay`
before [marking a highlight](../../docs/operator-walkthrough.md).
Stop Replay first, then Ctrl-C the producer to remove its temporary domain.

The producer checks zero start, nominal and average rate, equal whole-frame
durations and exactly one video packet per 50 Hz presentation tick. It
accepts reordered packets and limits a loop to one hour. To run only these
checks without opening an MXL domain, use
`target/release/examples/practice check "$set_dir/wide.mp4" "$set_dir/tight.mp4"`.
The two files must depict matching action; timing alone cannot verify that.
FFmpeg scales
each proxy to 1080p50 narrow-range BT.709 v210 in memory. Both angles loop
under increasing absolute MXL indices. For index `i`, the zero-based proxy
frame is `(i - first) % loop_frames`, using the values printed at startup.
Late pairs are skipped rather than shifting the action. The producer does
not write decoded frames to disk; Replay still records at its normal rate.

## Anticipate a play

Use the current producer's `first` and `loop_frames` to preview the next
loop's events in source-time order, starting at the session's `next` tick:

```sh
session=/dev/shm/practice-replay
target/release/replay status "$session" |
  target/release/examples/practice upcoming "$set_dir/cues.jsonl" "$first" "$loop_frames" 10 10
```

`in_ticks` counts down to the action at 50 Hz. `check_from` is the earliest
session `next` after the last capture attempt for `[start,end)`, including
input lag. Windows crossing a loop seam or starting before the session are
omitted. These are predictions: check both recordings below before marking,
as writes may still be pending or pictures may have been skipped.

## Find recorded events

Copy `first` and `loop_frames` from the **current** producer. With the same
render's cue sheet, this command lists events with ten recorded frames
before the event and ten starting at the event, on both angles:

```sh
session=/dev/shm/practice-replay
set_dir=../virtual_basketball_camera/renders/practice-01
target/release/replay common "$session" |
  target/release/examples/practice cues "$set_dir/cues.jsonl" "$first" "$loop_frames" 10 10
```

Each JSON line identifies the event (`kind`, `id`), proxy frame (`index`),
zero-based loop (`cycle`), session `tick`, and source interval `[start,end)`.
No lines means no matching complete interval on that page. Gaps and loop
boundaries disqualify a window. If a continuation is reported, repeat with
`replay common "$session" FROM`. Capture lag affects when the event becomes
available, not its source tick.

This lookup is read-only. To protect a result, use its `epoch`, `start`,
`end` and `next` promptly:

```sh
REPLAY_EXPECT_EPOCH="$epoch" target/release/replay mark-range \
  "$session" "$start" "$end" "$((next + 3000))"
```

Replay checks coverage again before accepting the mark. A short recording
ring may evict the event before a manual command arrives. Cue sheets are
limited to 4,096 events of at most 4,096 bytes per line.
