# Replay MXL

## Two-camera director

Start the engine on Linux from the repository root (build prerequisites below):

```sh
cargo build --locked -p replay-live --bin switcher
bash scripts/switch.sh
```

For a Mac controller, forward the single connection in a separate terminal:

```sh
ssh -N -L 9812:127.0.0.1:9812 user@linux-host
```

On the controller, including a local Linux desktop:

```sh
cargo run --release --locked -p replay-player --bin director
```

**Live is on the right; program is on the left.** The timeline fills over the first ten seconds. Hover to see both cameras at the same source time. Click the A or B lane to cut at that frame, or press **1** or **2**. Right-click a marker to remove the cut. The program picture follows the selected proxy, independent of the hover position. Once a cut passes the red line, it has aired.

The engine generates two opposing court views at 1080p50. It writes half-second chunks to `recordings/.replay-rolling-v1/{A,B}/`, each containing 25 length-prefixed Zstandard v210 frames or 480×270 JPEGs. The length is a big-endian u32. It reads the archive from disk to publish MXL program exactly 500 frames behind capture. The first ten seconds are black. GPUI receives a rolling window of both proxies over loopback TCP port 9812 and sends only edits. One operator connects at a time.

Stop with **Ctrl+C**. The switcher deletes its temporary footage and the launcher removes the MXL domain. Cuts exist only in the running session.

## Storage limits

The switcher and single-camera blob server each take an exclusive lock on their storage root (default `recordings/`). Run one writer per root. Opening the root reclaims abandoned switcher chunks after a crash. Saved recordings and legacy `switch-*` directories count toward the cap and are never automatically deleted.

- **20 GB maximum per root, 20 GB free-space reserve** on its filesystem. The engine checks the projected write before creating media files. These are application limits, not an OS quota. Accounting uses file lengths rounded up to filesystem blocks; GB is decimal.
- **Rolling switcher:** keep up to 30 minutes of footage. At 19 GB, start trimming toward 17 GB. Eviction removes the oldest half-second across both cameras and both qualities together. The newest 15 seconds are protected for the 10-second program delay. If no eligible chunks can make room, capture stops with an error.
- **Saved single-camera recordings:** the blob server rejects writes with HTTP 507 when out of budget, including space for temporary replacement files. Existing recordings remain readable. Move saved footage out of the root to recover budget, then restart the writer to rescan.

The storage policy lives in `live/src/storage.rs`. The disk-backed recording tests use the Cargo build volume, which also needs the free-space reserve.

## Single-camera replay

Local, single-camera replay on Linux. Two MXL readers record the same live 1080p50 flow. GPUI fetches only the proxy; a separate playout process reads the lossless archive and publishes the program flow.

```text
camera ── MXL v210 ──┬── record archive ── PUT ──┐
                     └── record proxy   ── PUT ──┤
                                                blob (local disk)
GPUI preview ◄────────────────── GET proxy ──────┤
     │                                          │
     └── TCP commands/status ── playout ◄── GET archive
                                 │
                              MXL v210 ── monitor ── ffplay + lower third
```

## Build and run

Use a current Rust toolchain, CMake 3.24+, Ninja, a C++20-capable compiler, pkg-config, libcurl/OpenSSL development files, Python 3 and GPUI's Linux dependencies (including Vulkan, fontconfig, FreeType, XCB, xkbcommon and xkbcommon-x11). The program window uses `ffplay` with `v210` and `drawtext`. The first build downloads the pinned upstream MXL SDK and its dependencies using CMake. Keep `target/native` alongside the build; binaries link to the local `libmxl.so`.

```sh
cargo build --locked -p replay-live -p replay-player
python3 scripts/live.py --id match01
```

Press **Enter in the launching terminal** to stop the camera and finish both recordings. Replay stays available. Close either window or use Ctrl+C to stop the session. The launcher removes its temporary shared-memory domain and keeps the footage under `recordings/<id>/`. Use a new ID for each capture, or omit `--id` for a generated one.

```sh
# Capture ten seconds, then keep replay running.
python3 scripts/live.py --id ten-seconds --frames 500

# Reopen without starting capture.
python3 scripts/live.py --open ten-seconds
```

`--no-monitor` omits ffplay. `--root PATH` selects the storage directory. Use a local filesystem and allow at least 300 MiB free in `/dev/shm` for two 500 ms rings plus overhead. The camera also accepts SIGINT or SIGTERM independently; the launcher prints its PID.

If linking fails with `-lxkbcommon-x11`, install the development package (`libxkbcommon-x11-devel` on Fedora). If only the runtime library is available, this local workaround needs no system changes:

```sh
mkdir -p target/link
ln -sf "$(cc -print-file-name=libxkbcommon-x11.so.0)" target/link/libxkbcommon-x11.so
export LIBRARY_PATH="$PWD/target/link${LIBRARY_PATH:+:$LIBRARY_PATH}"
```

## Operate

1. Scrub the preview timeline or jog with the arrow keys. J/K/L reverse, pause and play the preview; Home/End jump to the first/latest published proxy frame.
2. **C — Cue** prepares the displayed source frame. The existing program continues. A new cue replaces only the pending cue.
3. Wait for **READY**, then **T — Take**. Playout starts at the prepared frame, not at any later preview position. Program starts black before the first take.
4. **H — Hold**, **R — Roll** at 1×, **F — Half** at ½× control program. GPUI reports the source frame published to MXL, buffered frames and missed output ticks. The monitor samples the actual MXL head; its display latency is separate. The lower third is monitor-only.

## Contracts and limits

- **Media:** local shared-memory MXL, 1920×1080 progressive, 50 fps, BT.709 v210. A session uses one `REPLAY_ID` and a fresh `REPLAY_DOMAIN`. The camera announces the first MXL index and final count via local coordination files. Both recorders require contiguous indices; a ring overrun is an error. This is a synthetic source, not a generic flow discovery service.
- **Archive:** one lossless Zstandard-compressed v210 frame per object. Each decoded frame is 5,529,600 bytes. Compression depends on the scene; test patterns compress much better than camera noise.
- **Proxy:** independently seekable 480×270 JPEGs at the same 50 fps. Frame numbers are zero-based and match the archive. GPUI caches up to 150 decoded proxy frames.
- **Storage:** `blob` implements the anonymous path-style PUT/GET/HEAD subset used here, not a full S3 server. Default `REPLAY_STORE=http://127.0.0.1:9810`, launcher port `REPLAY_PORT=9810`. Paths are `/replay/<id>/<archive|proxy>/<frame|manifest>`. Frame objects are immutable. Each track atomically updates its manifest after frame 0, every five frames and at stop. The `frames` count is an exclusive upper bound. There is no signing, bucket administration, listing or multipart API. One object per frame favours simplicity over object count.
- **Control:** one operator at `REPLAY_CONTROL=127.0.0.1:9811`. Newline-delimited JSON, one status reply per request. Examples: `["match01",{"Cue":40}]`, `["match01","Status"]`, `["match01",{"Take":1}]`. Take must match the ready cue's generation. Five buffered frames are required unless fewer remain in a completed recording. While rolling, an underrun repeats the last frame and increments `stalls`.

## Verification

```sh
cargo test --workspace --locked
```

`live/tests/pipeline.rs` launches isolated processes on ephemeral ports, records 103 frames, rejects a stale take, checks program during capture and after stop, and compares MXL output with decompressed archive bytes. It needs `/dev/shm` but no display or cloud credentials.

The [implementation plan](docs/live-plan.md), [proxy design](docs/research/replay-mvp.md), [MXL Fabrics research](docs/research/mxl-fabrics.md) and [R2 benchmarks](r2-bench/README.md) describe the development path. The original offline `replay-create` and `replay-player RECORDING.json` workflow uses a different, densely packed raw file format.
