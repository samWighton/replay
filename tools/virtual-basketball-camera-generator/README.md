# Virtual Basketball Camera Generator

The generator lives in the separate `virtual_basketball_camera` repository.
The [original brief](BRIEF.md) describes its design. Replay only needs
two synchronised MP4 proxies and local `ffmpeg` and `ffprobe` executables.

Tracking data © SkillCorner, from
[SkillCorner Open Basketball Data](https://github.com/SkillCorner/opendata-basketball).
Keep the attribution visible on each feed.

## Using the cameras with DMF Replay

From the Replay root, choose two 50 fps angles from the same render:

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

The producer checks zero start, nominal and average rate, and equal whole-frame
durations. It assumes constant frame pacing and matching action. FFmpeg scales
each proxy to 1080p50 narrow-range BT.709 v210 in memory. Both angles loop
under increasing absolute MXL indices. For index `i`, the zero-based proxy
frame is `(i - first) % loop_frames`, using the values printed at startup.
Late pairs are skipped rather than shifting the action. The producer does
not write decoded frames to disk; Replay still records at its normal rate.
