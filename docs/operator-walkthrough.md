# Two-camera replay from a delayed programme

Rehearse with two local virtual cameras. Keep programme on delayed A while
you cue a one-second highlight, then air it at half speed with a cut to B.
All CLI times are **session ticks** (50 per second). End ticks are exclusive.

## 1. Establish the delayed feeds

From the checkout, use the release binary on a [prepared Linux host](running.md#requirements).
Choose an unused session name and a dedicated local NVMe recording directory.
Allow 128 MiB locked memory, 512 MiB free in `/dev/shm` and 20 GB free
beyond the 884,736,000-byte recording file. In terminal 1:

```sh
REPLAY_FRAMES=160 target/release/replay run /dev/shm/replay-drill recordings-drill --dual --delay 25
```

In terminal 2, use Bash with `jq`. Use the **Source** UUIDs printed at
startup, not the MXL Flow IDs. After a few seconds:

```bash
bin=target/release/replay
s=/dev/shm/replay-drill
a=ed180445-195c-4205-a442-f69c93ab277e
b=508e5b21-824c-4eda-9601-84be40958302
"$bin" status "$s"
"$bin" routes "$s" programme
"$bin" routes "$s" preview
```

Check `cameras: 2`, `delay: 25` and advancing `next` (the first unpublished
tick). After 25 black ticks, programme follows A and preview follows B,
both showing source tick `t - 25` at output tick `t`.

**Routing** (`routes`) runs underneath **replay** (`timeline`). `cut`
queues a delayed camera selection; `take` swaps the two selections. Neither
moves a replay. Leave the routes alone for this drill.

## 2. Protect both angles

Mark at the capture edge, half a second ahead of the delayed pictures.
Run each step only after the previous one succeeds.

```bash
mark=$("$bin" mark "$s" 50 6000)
echo "$mark"
read -r first end expiry < <(jq -r '[.start,.end,.until] | @tsv' <<<"$mark")
for cam in "$a" "$b"; do
  "$bin" holds "$s" "$cam"
  "$bin" available "$s" "$cam"
done
```

Expect the same `[first,end,expiry]` on both cameras. The 50 frames end
just after the earlier of the two newest completed pictures. Protection
lasts 120 seconds from the mark; `expiry` is an absolute session tick.
Each camera has `160 / 2 - 25 delay - 4 writes = 51` slots for distinct
protected replay frames. Expect `additional_frames: 1` after this mark.
Reusing those frames on both buses costs no extra disk slots.

For an immediate confidence check, recover the single mark from this
drill and play angle A over preview B. The epoch guard prevents the recall
from reaching a replacement session:

```bash
snapshot=$("$bin" marks "$s") &&
  epoch=$(jq -er .epoch <<<"$snapshot") &&
  read -r first end expiry < <(jq -er '.marks | select(length == 1) | .[0] | @tsv' <<<"$snapshot") &&
  REPLAY_EXPECT_EPOCH="$epoch" "$bin" recall "$s" preview "$a" "$first" "$end" "$expiry" --half
```

Expect two seconds of A followed by delayed B. Programme stays on delayed
A. The same mark is still available for the scheduled preview below.

## 3. Cue, inspect and promote

Read the next two blocks first. Paste the first block together, then
**promote within 15 seconds**, before preview starts. Programme starts
30 seconds from the sampled `next`. Half speed repeats each frame twice.

```bash
n=$("$bin" status "$s" | jq -er .next)
p=$((n+750))
g=$((n+1500))
"$bin" preview "$s" "$a" "$first" "$end" "$p" --half
"$bin" timeline "$s" preview
"$bin" inspect "$s" "$p"
```

Look for preview A at `source_tick = first` with a half-speed `insert`.
Programme still follows delayed A (`insert: null`). `delivery` is a snapshot:
a future delayed picture can be `missing` before capture. Inspection neither
requests a read nor guarantees delivery.

```bash
"$bin" promote "$s" "$p" "$((p+100))" "$g"
"$bin" timeline "$s" programme
```

Promotion copies whole, contiguous upcoming shots. Preview still plays
independently. If you watched it first, cue it again at a fresh future
tick after it finishes; an aired preview cannot be promoted.

## 4. Switch replay angle and roll the cut

Run before `g`. Split the programme copy halfway, then move the first B
picture six output ticks later. Check each edit for `accepted`.

```bash
"$bin" angle "$s" programme "$a" "$g" "$((g+50))"
"$bin" roll "$s" programme "$((g+50))" "$((g+56))"
"$bin" timeline "$s" programme
"$bin" inspect "$s" "$((g+55))"
"$bin" inspect "$s" "$((g+56))"
"$bin" inspect "$s" "$((g+100))"
```

At `g+55` expect A at `first+27`; at `g+56` expect B at `first+28`.
The roll gives A three more source frames without changing the finish.
At `g+100` programme returns to delayed A at `g+75`. Any route changes
during an insert would still determine the return camera.

## 5. Bail out or recover

For a normal finish, wait until `status` shows `next >= g+100` before
running this block; expect `removed: 0`. To bail out, run it immediately.
`clear` interrupts the replay and drops the entire programme queue.

```bash
"$bin" clear "$s" programme
"$bin" routes "$s" programme
"$bin" inspect "$s"
"$bin" metrics "$s"
```

Programme resumes its delayed route at the returned `at`, even mid-repeat.
Preview, queued route cuts and holds survive. Use `"$bin" clear "$s" preview`
separately if needed.

- **Rejected edit or lost reply:** check both timelines and `holds` before
  retrying. A lost reply can hide an accepted edit. With empty timelines
  and the mark still held, restart at step 3 with a fresh `n`.
- **Gap or miss:** check `status` → `input_health`, both `available` ranges
  and `metrics` → `programme.last_miss`. A missing insert picture goes
  black for that tick; the clock keeps running. A rejected mark adds no
  protection. Wait for complete coverage before marking a new moment.

## 6. Release and stop

Release the exact mark while it is still active; skip `unmark` if expired.
Booked shots retain their own protection.

```bash
"$bin" unmark "$s" "$first" "$end" "$expiry"
"$bin" stop "$s"
```

Wait for terminal 1 to exit. The anonymous recording disappears on last
close. Graceful shutdown removes the session socket and MXL domain. Save
`events.jsonl` and `events.jsonl.1` if needed. After a crash, confirm the
engine has exited, then reuse **only your own marked session** to reclaim
stale files; restart replaces its logs and starts a new clock. Leave the
session marker in place. Never recursively delete `/dev/shm`, a producer
domain or a recording root. If you created `recordings-drill` solely for
this run, `rmdir recordings-drill` removes it only when empty.
