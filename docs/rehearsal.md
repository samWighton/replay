# Two-camera rehearsal and recovery

Use a prepared [Linux recorder](running.md#requirements) and a laptop with
the [native desk](remote-desk.md#start-here). This drill uses the recorder's
two internal test cameras. It writes a real rolling recording. For a
request-driven check without recording, use the [stepped fixture](remote-desk.md#reproduce-the-two-host-functional-check).

## Before starting

On Linux, choose an unused session name and a dedicated local NVMe
directory. Run from the repository root with cached dependencies.

```sh
cargo build --offline --locked --release -p replay-app --features bridge --bin replay
bin=target/release/replay
session=/dev/shm/replay-drill
root=recordings-drill
mkdir -p "$root"
export REPLAY_FRAMES=160
"$bin" plan "$root" --dual --delay 25
"$bin" doctor "$session" "$root" --dual --delay 25
```

The plan sizes the recording. For this drill allow 884,736,000 bytes
**in addition to** the 20 GB reserve, 128 MiB locked memory and 512 MiB
free shared memory. Review the doctor's findings before starting. Only
startup actually registers buffers, opens the recording and creates the
MXL outputs. Keep the bridge-enabled build installed for the laptop.

`doctor` emits JSON. Each item in `checks` includes `status`, `evidence`
and a suggested `action`. A `fail` exits nonzero. Review any `warn`
even when the exit status is zero. `unchecked` is expected for exclusive
locks, recording I/O, `io_uring` and media: the diagnostic does not take
ownership of the session or probe it by writing. For external cameras,
use `replay inputs` to check the named input Flows separately.

If the session is already in use, check its status and contact the
operator. A session name can outlive its process. Preserve old telemetry
before reusing a name: successful startup replaces the old logs.

## Start and identify the rehearsal

In the same shell, with the same options:

```sh
"$bin" run "$session" "$root" --dual --delay 25
```

In a second Linux terminal, confirm the epoch against the startup output.
Keep this shell open with the **original** epoch for shutdown.

```sh
bin=target/release/replay
session=/dev/shm/replay-drill
"$bin" status "$session"
epoch=$("$bin" status "$session" | jq -er .epoch)
REPLAY_EXPECT_EPOCH="$epoch" "$bin" status "$session"
```

Check `next` advances, `cameras` is 2 and `delay` is 25. After the initial
black interval expect replay programme A and preview B. Neither is
evidence of what a production switcher has taken to air.

On the laptop, substitute the recorder's trusted SSH alias and enter
the original epoch from the Linux terminal:

```sh
host=user@recorder
session=/dev/shm/replay-drill
desk=target/debug/replay-desk
printf 'Recorder epoch: '
read -r REPLAY_EXPECT_EPOCH
export REPLAY_EXPECT_EPOCH
"$desk" --check-remote "$host" "$session" --preview
```

Check both links pass and the epoch matches Linux. For this drill look
for Programme A and Preview B with matching source ticks, a `Review:
matched A/B` line and at least 10 frames in `Mark lengths`. During
initial fill the command may decode scheduled black before either
delayed picture is available. Check any substitution or late warning
against the Linux output reports before proceeding. Then open the desk
in that same shell. The pin applies to every live sample, including
after reconnects. A replacement session at the same path cannot supply
fresh pictures or enable edits. Verify any replacement independently
before changing the pin and reopening the desk.

```sh
"$desk" --remote "$host" "$session" --preview
```

Choose a short duration. **M** marks the elapsed delayed feed. **J**
compares sampled angles; use the arrows and optionally **I/O**. **B**
parks Preview. Wait for publication, then **Space** rolls. Check the
return to B while programme continues on A. See [transport controls](remote-desk.md#mark-cue-and-roll).

## If it fails

| Symptom | What to check first |
| --- | --- |
| Host key or login failure | Confirm the host identity with the venue engineer. Check the SSH alias and non-interactive account access. |
| Executable missing or bridge unavailable | Check the executable printed by `--check-remote`. Set `REPLAY_REMOTE_BIN` on the laptop if needed. Check that Linux used `--features bridge`. |
| Session inaccessible | Compare the exact path, account and epoch against Linux `status`. A directory alone does not prove the recorder is running. |
| Clock unconfirmed | Compare successive `status` reports. If the recorder advances, reconnect the desk first. If it does not, preserve the telemetry and escalate to engineering. |
| Pictures work but preview fails | Keep monitoring. Check the independent preview probe and dual delayed configuration. An unknown command outcome requires inspecting Preview before acknowledging. |
| No matched samples | Verify both buses showed different cameras at the same delayed source tick during the mark. A missed proxy does not by itself imply a recorder miss. |
| Session busy or recording root locked | Identify the current owner. Choose a separate unused session and recording root for a different drill. Never remove a live session directory to clear a lock. |

## Deliberate shutdown

Close the desk independently. To stop **only this rehearsal**, verify
the original pinned epoch in the second Linux terminal. If it no longer
matches, leave the replacement session alone.

```sh
REPLAY_EXPECT_EPOCH="${epoch:?missing original epoch}" "$bin" status "$session"
```

After confirming the identity and that the rehearsal can end:

```sh
REPLAY_EXPECT_EPOCH="${epoch:?missing original epoch}" "$bin" stop "$session"
```

After the recorder exits, inspect the retained publications before
reusing the session path:

```sh
REPLAY_EXPECT_EPOCH="${epoch:?missing original epoch}" "$bin" events "$session" --summary |
  jq '{epoch, partial_tails, reported_drop_increase, programme: .programme.boundaries, preview: .preview.boundaries}'
```

Compare Preview's `last_return` to the OUT tick and destination you saw.
Camera indices are zero-based (A = 0, B = 1). Check `first_problem` for
a late publication or black substitution. A cancelled still can also
produce a return. These logs rotate; see [retention limits](running.md)
before interpreting a missing event.

### Trace a parked cue

After shutdown, use the original epoch and the cue number from the desk
receipt or unknown-outcome warning. For example, for cue 2:

```sh
REPLAY_EXPECT_EPOCH="${epoch:?missing original epoch}" "$bin" events "$session" --cue 2
```

Check `selection` and `edits` first. For a clean park followed by Roll,
expect `park.matched == park.finish - park.at` and
`park.finish == roll.at`. The first moving tick counts only in `roll`.
`roll` is null if no accepted Roll
row remains. When present, `roll.matched` counts matching insert pictures
at the booked speed. Compare it with `finish - at`. Check `late` even
when every picture matched. `first_return` before `finish` indicates an
early return. For this drill expect `return_publication.kind` to be
`present`, `camera` to be 1 (B), and `source` to be the return tick minus
25. Check the return's own `offset_us` for lateness even if `late` is zero.
`first_unreported` flags missing evidence, not a playout failure. See
[cue evidence](running.md#preview-cue-evidence) for details.

To inspect the original edit rows:

```sh
REPLAY_EXPECT_EPOCH="${epoch:?missing original epoch}" "$bin" events "$session" |
  jq -c 'select(.cue.id == 2) | {seq,tick,kind,camera,source,end:.cue.end,due,finish,dropped}'
```

Look for `accepted_freeze`, then `cancelled` or a shortened still
(`trimmed`) followed by the accepted moving clip. The latter's `due`
and `finish` are the booked output interval. Compare those ticks with
Preview `present` and `miss` rows to see what was published. A cue can
expire without either a Roll or a Cancel. Missing rows cannot establish
that an edit failed, and another desk may have controlled the same cue.
