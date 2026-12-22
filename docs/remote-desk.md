# Remote desk over SSH

For frame stepping, camera comparisons and sharing cut decisions from
archived proxy sequences, see [two-angle review](review.md).

Run the recorder and MXL functions on Linux. Run the native GPUI desk on
the operator's Mac or Linux workstation. No display, forwarded GUI, web
server or new listening port is required on the recorder. The SSH account
must already be able to read the session and use its control socket.

## Start here

On **Linux**, build the optional bridge into the CLI. This is a separate
process when invoked; the running recorder does not encode JPEGs. Keep
this binary in place: rebuilding without `bridge` omits that subcommand.

```sh
cd ~/projects/replay_mxl
cargo build --release --locked -p replay-app --features bridge --bin replay
```

On **the laptop**, use a matching checkout, including `processing/`. The
desk has its own lockfile and does not link the Linux engine or MXL SDK.
macOS uses GPUI's `runtime_shaders` feature. Add `--offline` to builds
when all locked dependencies are cached.

```sh
cargo build --locked --manifest-path desk/Cargo.toml --target-dir target
desk=target/debug/replay-desk
host=user@recorder
session=/dev/shm/replay-drill
ssh -T -oBatchMode=yes -oStrictHostKeyChecking=yes "$host" true
```

Use an existing SSH host alias for nonstandard ports, identities or jump
hosts. The default remote executable is `projects/replay_mxl/target/release/replay`
relative to the SSH login directory. Set `REPLAY_REMOTE_BIN` **on the
laptop** to override it, e.g. `/opt/replay/bin/replay`. Use simple paths
without spaces or shell expansion. Remote shell startup must leave stdout
clean. The desk disables interactive authentication, forwarding and
connection sharing and requires an already trusted host key.

```sh
# No live session needed: this path is on the server.
"$desk" --remote-still "$host" /tmp/opencode/last.rpl

# With a running session: export one pair, monitor, or edit preview.
"$desk" --remote "$host" "$session" --png > buses.png
"$desk" --remote "$host" "$session"
"$desk" --remote "$host" "$session" --preview
```

Use `replay snapshot "$session" > /tmp/opencode/last.rpl` on Linux to
create the saved example. `--remote-still` also accepts `--png`. These
images are compressed proxies; use the original `.rpl` for scopes,
clipping checks and byte-exact grade verification.

## Switching roles

Use the header or **1**, **2**, **3**. **Tab** switches between the last
two views, useful when one person is covering several roles. The desk
keeps the same monitor session, pictures and preview settings. A role
change closes any open settings menu. An already submitted preview edit
can finish in the background; return to Replay to see its receipt.

| Key | View | What it shows |
| --- | --- | --- |
| 1 | Replay | Published output ticks, scheduled playback, usable history per camera, shared mark expiry and, with `--preview`, the preview controls. |
| 2 | Director | Larger replay returns, published camera or black substitution, scheduled duration and return countdown. Read only. |
| 3 | Engineering | Delivery evidence, misses, read pressure, capture and storage details, and scopes for local picture snapshots. Read only. |

The remote desk and preview sessions start in Replay. Local read-only
sessions and local snapshots default to Engineering. Override the initial
view by putting `--role` first:

```sh
"$desk" --role director --remote "$host" "$session"
"$desk" --role replay --remote "$host" "$session" --preview
"$desk" --role engineering --snapshot desk/monitor-example.json
```

Roles are layouts, not account permissions. Omit `--preview` for a
monitor-only workstation even when the user switches to Replay.
The archive viewer (`--review`) has its own camera-selection shortcuts.

Schedule times are sampled from Linux at 50 ticks per second, not
extrapolated on the laptop. A stale clock hides the operator and director
countdowns. A saved snapshot shows the timing as it was when captured.
No view receives production switcher tally; replay programme may be off air.

## What crosses the link

* **Pictures:** a persistent SSH process runs `replay bridge SESSION pictures`.
  One `pictures` request samples the latest monitor state. The bridge
  copies both MXL outputs at `epoch + tick - 1` before encoding each as
  320×180 BT.709-derived JPEG. Readers are reused across samples and
  reattached on an epoch change. An unavailable publication has an empty
  image slot, never the previous picture. A missing proxy is not evidence
  that playout missed its deadline.
* **Preview:** `--preview` opens another SSH connection running
  `replay bridge SESSION preview`. The bridge parses the same control
  grammar as the recorder. It permits `monitor` and only bounded
  `@EPOCH before TICK` preview feed cues, freezes, double-feed cues, mark
  recalls, current replay clears and returns. The engine rechecks the
  guard when applying the command. The desk does not retry an edit on
  disconnect; check the new monitor state if the outcome is unknown.
  This allowlist limits the bridge, not the permissions of an SSH account
  with shell access.
* **Backpressure:** one request in flight per channel, no media backlog.
  The desk targets a minimum 40 ms between picture requests. Each response
  must complete before the next request, so WAN round trips can reduce
  cadence. A stationary publication clock for 500 ms marks the remote
  view stale and disables editing. The desk releases superseded proxy
  textures. Closing the client leaves playout and accepted edits intact.
* **Wire format:** requests are one ASCII line (up to 512 bytes before LF).
  Each reply starts with `RPL1`, then three fields: monitor JSON or control
  reply (1–8192 bytes), programme JPEG, preview JPEG (each 0–256 KiB).
  Each field starts with its own big-endian unsigned 32-bit byte length.
  Control replies have two empty slots. `bridge FILE still` sends one
  packet immediately and exits. The bridge uses stdout for packets only.

The two SSH processes separate control from media queuing, but share the
network path. This is a functional transport for trusted operators. It
does not establish WAN latency, sustained frame rate or production access
isolation. For a hosted deployment, check proxy age and command round
trips under contention before deciding on streaming transport and rate
adaptation. Keep the authoritative clock and all edit admission on Linux.

## Reproduce the two-host functional check

On Linux run the dedicated fixture test. It publishes two fixed Grains in
a temporary MXL domain, uses the recorder's real control service with a
synthetic schedule and prints a unique session path. It does not record
to disk or advance a live media clock.

```sh
cargo test --locked --release -p replay-app --features bridge --bin replay \
  -- --ignored --exact bridge::tests::remote_fixture --nocapture
```

On the laptop, substitute the **printed test path** and run once:

```sh
REPLAY_TEST_HOST="$host" REPLAY_TEST_SESSION=/dev/shm/replay-bridge-test-XXXXXX \
  cargo test --locked --manifest-path desk/Cargo.toml \
  -- --ignored --exact preview::tests::remote_preview_cue --nocapture
```

The client checks both pictures, the preview half-speed cue and its
receipt, refreshed state on both channels, expired-command rejection and
programme isolation. On Linux finish the fixture with
`target/release/replay stop /dev/shm/replay-bridge-test-XXXXXX` using
only the printed fixture path. The server checks that preview was booked
and programme was untouched. The fixture also has a bounded idle lifetime.
