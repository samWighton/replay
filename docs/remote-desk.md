# Remote desk over SSH

For a complete recorder-to-laptop drill and fault checklist, see
[rehearsal and recovery](rehearsal.md).

For frame stepping, camera comparisons and sharing cut decisions from
archived proxy sequences, see [two-angle review](review.md).

For an offline experiment with HQ arrival, render lead and time-specific
edits, launch [Pipeline rehearsal](delayed-production.md#pipeline-rehearsal)
with `replay-desk --pipeline`. No SSH session is needed.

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

To use a system JPEG encoder on Linux, replace `--features bridge` with
`--features native-jpeg`. This enables the bridge and requires a C11
compiler, `ar`, 8-bit libjpeg development headers and the matching runtime
library (tested with libjpeg-turbo). The bridge still averages each
6×6 v210 block into one RGB pixel and encodes 320×180 at quality 78
with full chroma sampling. The compressed bytes can differ. The desk
uses the same protocol and decoder. This option has no effect on
recording formats or pre-encoded archive images.

To compare the two encoders offline on one to eight tightly packed
1080p v210 frames, use:

```sh
REPLAY_PROXY_FRAME=A.v210 cargo test --release --locked -p replay-app \
  --features native-jpeg --lib compare_proxy_quality -- --ignored --nocapture
```

Each pair uses exactly the same RGB thumbnail as its reference. Compare
JPEG sizes and decoded RGB errors here, then use `--measure-remote` for
delivery timing. This quality check excludes the initial downsample and
does not measure the fidelity of the production picture.

On **the laptop**, use a matching checkout, including `processing/`, `pipeline/`
and the portable `engine/residency/` state machine. The desk has its own
lockfile and does not link the Linux I/O engine or MXL SDK.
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
"$desk" --check-remote "$host" "$session" --preview
"$desk" --measure-remote "$host" "$session" 50
"$desk" --remote "$host" "$session" --png > buses.png
"$desk" --remote "$host" "$session"
"$desk" --remote "$host" "$session" --preview

# Compare the faster cadence before opting into it.
"$desk" --measure-remote "$host" "$session" 50 --50fps
"$desk" --remote "$host" "$session" --50fps
"$desk" --remote "$host" "$session" --preview --50fps

# Compare phase-aware 50 Hz requests on low-jitter links.
"$desk" --measure-remote "$host" "$session" 50 --align50
"$desk" --remote "$host" "$session" --preview --align50
```

`--align50` tries to reach the bridge 4 ms after each programme tick.
It subtracts the bridge's service duration from its output-boundary age,
then adjusts the next start interval to 17–24 ms. A request just before
the boundary lengthens the interval to cross it. No synchronised desk
clock is needed. Missing, inconsistent or out-of-period timing and
requests taking 20 ms or more revert to the nominal interval. One
request remains outstanding at most. This is a phase target, not a
guarantee: network jitter can move requests across a boundary. Compare
`before_next_reply`, repeats and decoded counts as well as elapsed
time. `phase_adjustments` counts non-nominal interval targets between
measured requests, excluding setup. Freshness and edit guards are
identical at every cadence.

The interactive monitor arms the next request timer on a background
worker so repainting the current picture need not delay that timer.
It still consumes one reply before scheduling another. Time waiting
to display a completed reply counts against freshness. A successful
sample scheduled before a Preview edit or its receipt cannot replace
newer state; link failures are still reported.

To bind the desk to one recorder run, set `REPLAY_EXPECT_EPOCH` in
the laptop shell to the decimal epoch from Linux `replay status`.
This guards both `--check-remote` links, live PNG export and all live
monitor samples, including reconnects and local sessions. A mismatch
blocks updates and edits. Recheck the intended epoch before relaunching.
Unset it to follow the session path across restarts. Saved snapshots,
remote stills and archive review are independent of the live pin.

Use `replay snapshot "$session" > /tmp/opencode/last.rpl` on Linux to
create the saved example. `--remote-still` also accepts `--png`. These
images are compressed proxies; use the original `.rpl` for scopes,
clipping checks and byte-exact grade verification.

`--check-remote` runs without opening GPUI. It prints the selected host,
executable and session, requests up to four picture samples, and checks
that the clock advances and the expected proxies decode. Read the
publication lines too: a decoded JPEG can show scheduled black or a black
substitution. Late pictures and black are flagged separately from link
failure. On delayed dual sessions the check reports whether this sample
has both angles at the same delayed source tick. In the live desk a bad
JPEG blanks only its own panel; the other picture and publication reports
remain visible. Invalid Preview images block parked Roll, and an incomplete
pair cannot enter comparison history. Packet framing or metadata failures
still invalidate the entire update. The check and remote still commands
reject malformed images.

`--measure-remote HOST SESSION COUNT [--50fps|--align50]` uses the read-only picture channel.
It reports one setup request separately (`setup_us`, including SSH attach)
then measures 2–100 requests, targeting 40 ms between starts. `--50fps`
tests a 20 ms interval with the same single outstanding request. Add the
flag separately to the live desk to use that cadence. `--50fps` alone
keeps the connection read-only; only `--preview` enables edits. JSON includes
median, p95 and maximum elapsed microseconds, the longest gap between
completed samples, requests exceeding the chosen interval, repeated monitor ticks and
decoded counts per bus. `preview_decoded: null` means no Preview bus.
`reply_bytes` totals framed monitor and JPEG replies, excluding setup.
`target_reply_bps` projects that mean packet size at the requested rate
in bits per second before SSH and network overhead. Compare like footage
and check for missing images; a missing proxy reduces packet size.
`observed_reply_bps` counts framed bits received after the first reply
through the last, divided by the elapsed time between those replies.
`unsampled_ticks` counts recorder ticks between consecutive replies that
the desk did not sample. This is expected at 25 Hz and is not a count
of missing recordings, failed publications or network packet losses.
`replies_per_second` measures the actual arrival rate between the first
and last reply. `fresh_sets_per_second` counts only subsequent replies
with an advancing tick, unexpired monitor and every expected proxy
decoded. `expired_replies` counts replies already outside the 500 ms
budget when observed, even if both images decoded. A skipped tick
doesn't earn an extra picture; a freeze can still deliver fresh output
ticks. Neither rate measures screen refresh.
Clock confirmation is independent of JPEG validity. A successful command
can report a stopped clock or a missing bus image; inspect the counts.
An exchange failure, epoch change, backwards clock or changed camera
identity ends the measurement rather than combining unrelated samples.

For the interactive remote desk, Engineering breaks down the longest
gap of at least 100 ms among the last 100 monitor replies. **Before
request** runs from the previous observed reply to the next retained
request, including pacing or a discarded reply after an edit.
**Request + decode** includes transport and processing. **UI pickup** starts once
the background worker has decoded the reply and ends when the desk
records it, including validation. All three times refer to the same gap.
They do not measure display refresh or change the 500 ms expiry.

`picture_requests.output_age` estimates an upper bound from the **scheduled
output boundary** to desk receipt after decode. The bridge samples the
MXL clock after JPEG encoding and reports time since that boundary. Add
the desk request duration minus bridge service time, plus 2 µs for
rounding. This charges both directions of transport to the response.
It assumes stable clock rates, but needs no clock synchronisation between
hosts. Only fully decoded replies with usable timings count toward
`samples`, `p95_upper_us` and `max_upper_us`. No usable samples gives
`null`, including with an older bridge. The timing extension is optional
when the monitor report is near its packet limit.

`before_next_reply` adds the time to the next reply to each usable
output-age estimate, excluding the last sample. This estimates how old
the previous return can get between updates. Compare it at both rates;
faster polling can reduce this age even when request latency is unchanged.
Check decoded counts and repeated ticks before interpreting the result.

**Engineering** pins current publication faults, missing local proxies,
capture interruptions, blocked ingest and overdue delivery counts above
the scrolling details. The separate feed gap countdown describes the
underlying input, not the selected bus. A proxy can be unavailable even
when publication succeeded. Session totals include past incidents; read
the published and scheduled ticks separately. The desk hides the alerts
when the connection goes stale. Saved snapshots refer to the saved tick.

If a read or write has been outstanding for at least one picture period
(20 ms) at the recorder sample, Engineering pins the count in flight
and oldest age for that direction. This is a warning, not a missed
deadline. Below session totals, compare the slow completion count,
session peak and prior poll time for that peak. For example, a 47 ms
read with a prior poll at +40 ms was still being checked near its end.
An 88 ms write with a prior poll at +3 ms also warrants checking
recorder scheduling. Neither measures drive latency alone. Timing is
optional; use `metrics` and the event log for further investigation.

Engineering shows the latest 100 accepted remote picture replies,
including attachment. Amber indicates a missing decode, p95 over the
request interval or a gap of at least 500 ms. A repeated tick counts as
another response but cannot refresh the safety clock. The window resets
on link failure, backwards clock or a new run. Durations include bridge
work, transport and JPEG decoding, plus UI scheduling in the windowed
desk. Request durations exclude time before the request. The separate
output-age estimate includes pre-request age when applicable. Neither
includes the intentional programme delay or actual screen presentation:
these are not camera-to-display measurements. Sampled tick gaps are
expected at 25 requests/s and do not count as recorder drops.

The check does not seed the live desk's review cache. With `--preview`
it independently requests a monitor report through the control link, even
if pictures fail. When both respond, the desk compares the recorder
epoch, delay, edit lead, and each camera's Source and Flow. The control
sample must not predate the preceding picture sample. The same identity
checks apply when the live desk reconnects its control channel. A parked
cue must agree with the Preview freeze in the same monitor report,
including its Source, first picture and scheduled interval. An earlier
queued shot can precede the cue, but cannot overlap it. The check
also lists available Mark lengths in frames or reports a busy Preview.
For a handover, compare the picture sample with the later read-only
control sample. The check identifies a changed cue, the scheduled hold
end or OUT, the next Preview booking and the latest shared protection.
The control channel carries no picture. A changed cue alone cannot tell
you whether someone rolled, cancelled or let the still expire.
It sends no edit. A failed check exits nonzero. If it
cannot confirm advancement, check the recorder clock before retrying;
four samples can fall on the same tick. A PASS does not prove sustained
cadence or guarantee that the recorder will admit a particular edit.

## Switching roles

Use the header or **1**, **2**, **3**. **Tab** switches between the last
two views, useful when one person is covering several roles. The desk
keeps the same monitor session, pictures and preview settings. A role
change closes open settings and pauses a mark review. **1** returns to
the same sample, trim, undo history and view (comparison or live returns).
Review still closes if the mark expires, Preview changes incompatibly or
monitoring is interrupted. Switching roles never extends a hold.
After switching back, use the newly displayed controls. A click from
the previous view cannot submit or acknowledge an edit, even if the same
cue is still parked. An already submitted preview edit can finish in the
background; return to Replay to see its receipt.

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
countdowns. A **LAST RECEIVED · Not live** overlay dims the returned
pictures themselves until the clock is confirmed again. A saved
snapshot shows the timing as it was when captured.
No view receives production switcher tally; replay programme may be off air.

**Published black substitution · 41–42** below a return means Replay substituted black
on that bus at output ticks 41 and 42. It stays visible for three seconds
of output after the substitution, even if the desk missed both samples.
Older recorders without run lengths show only the last affected tick.
Scheduled black and missing desk previews do not trigger this warning.

## Mark, cue and roll

Use **Replay** with `--preview` on a delayed two-camera session. Choose
the length and playback speed first. **From feed at acceptance** beside
A/B means the recorder uses the delayed feed when it accepts the command.
Selecting a local camera moment does not retarget those buttons. For
a specific range, check the mark or trim endpoints beside A/B.
With a matching server:

1. **M** marks the elapsed delayed feed on both cameras. The end is the
   exclusive feed boundary in the displayed monitor sample, even if the
   command arrives later. This marks the underlying feed, not an insert.
   Protection lasts up to 60 seconds from that sample. A known upcoming
   Preview insert shortens the Mark command deadline to its first tick.
   A newly observed active insert also invalidates the displayed **M**.
2. Wait for **Cue mark**. **A** or **B** parks the first marked frame on
   Preview for up to 30 seconds, capped by the mark expiry. If a later
   Preview booking leaves less room, **Hold ≤** shows a shorter still
   before you cue. The desk reserves the command window and edit lead
   and rounds the remaining space down to whole seconds. Below one
   second it offers no shortened cue. This only fits the still; check
   the separate Roll window before starting playback. If another
   desk makes a newer mark, your selection stays pinned while the server
   still reports that exact protected range. If it disappears, mark again
   or explicitly reselect **Cue mark** to use the latest shared mark.
3. Check the camera and picture. While cued, press **S** or click the
   speed and running time to switch between half and quarter speed on
   this desk. The picture stays parked, and the hold deadline stays fixed.
   Check the updated running time before rolling. If another Preview shot
   is booked, the desk checks the full run plus edit lead against its start.
   When only half speed fits, **S** can switch back from quarter speed.
   Nothing changes speed automatically. If neither fits, you can still cancel.
4. **Space** rolls from the first frame
   at the selected speed after the server lead. It is offered only after
   the server has buffered and published the first selected frame on
   Preview and the remote desk has decoded its current picture.
   **Awaiting proxy** means the publication was reported but the Preview
   picture did not arrive. Wait for the picture, check it, then press
   **Space** again. No Roll is queued while the picture is missing.
   Check the camera, speed and source range on the receipt. The ticks
   after **at** are the booked output interval, not a publication report.
   Note the cue number on the booking receipt for a
   [post-session publication check](rehearsal.md#trace-a-parked-cue).
   **Esc** cancels the cue. Expiry returns to the underlying
   feed without rolling. Cancelling does not release the shared mark.

Between marking and cueing on a remote desk, click **Compare** or press **J** to compare the
two angles. Opening a comparison pins the displayed mark on this desk,
even when another operator created it. A newer shared mark won't displace
your draft while the original hold is still confirmed. Leaving comparison
keeps the pin; reselect **Cue mark** to follow the latest shared mark.
**←/→** steps through received samples, not every frame. Hold an arrow
to jog with keyboard repeat. Repeat waits for each sample to be drawn
and stops at the last sample inside the trim in that direction. Press
again to cross the boundary. The two
jog controls show the jump in source milliseconds. At a trim boundary
you can browse beyond the selection to extend it. Cueing pauses while
the displayed picture lies outside the selection. Return with **Home**
or **End**, click a sampled segment, or extend the appropriate endpoint
with **I** or **O** before cueing.
Click a coloured segment to inspect that exact pair. Dark gaps cannot
be selected. **Home** and **End** jump to the first and last available
samples inside the current selection. In comparison these keys only
move the local cursor, including when inspecting a parked cue.
When either endpoint lacks a desk picture, an amber shortcut below the
strip shows how far the first sample is after In or the last sample
is before Out. Click it to inspect that sample without changing the trim.
Only matching source ticks from both delayed feeds are retained, in A/B
order regardless of routing. The **J** hint counts paired frames across
the full mark; the open review shows coverage of the selected trim.
**No pairs for this mark** does not prevent cueing recorded footage.
The desk keeps up to 50 recent pairs and retains up to 50 for one
pinned mark. Each of four waiting camera moments can also keep the
last two matched pairs from its final ten source frames, under 48 MiB
of decoded pixels combined. This lets a waiting moment survive the
rolling cache even while another mark is pinned. These are local
comparison pictures, not a recording or a hold. They join the pin
only after a successful mark receipt and confirmation of the exact
range and expiry. A gap never substitutes a different tick.
Reopening **J** after Roll can therefore show the original
samples after newer pictures fill the rolling cache. The pin retains
pictures, not discarded trim changes. Changing the selected mark, losing
confirmation of the hold or interrupting monitoring clears that retained
set. If monitoring interrupts comparison, the desk closes it and
discards the draft. Check the mark and confirmed trim before cueing.
No cache can recover a sample the desk never received. Where a proxy
is missing, both returns show the same camera, or the mark predates the
cache, some or all samples can be absent. **Set In** and **Set Out** (**I/O**)
select the displayed first and last pictures, both included. **Reset** (**R**) restores the full mark.
**Z** undoes and **Y** redoes up to 64 local trim changes, including
Reset. The displayed picture stays put. If the restored range excludes
it, return to a selected sample before Cue. Closing the comparison
clears this history; it never reverses a recorder command.
If In would follow Out, or you press **I/O** before the next picture is
displayed, cueing pauses. Set a valid endpoint or press **R** to resume.
The desk never silently cues the previous range after a rejected trim.
The review shows source length and projected running time at this desk's
selected speed. The strip keeps the same source-time scale as you trim.
Green samples are inside the selection. Thin grey samples are outside;
click one to inspect it before extending the trim. Amber locates the
displayed sample. Coverage counts only the selected range. Unsampled
spans indicate missing desk pictures, not necessarily recording gaps.
The two pictures stay on the inspected source tick. The Replay Programme
label follows the latest publication report and flags recent black
substitutions. It does not indicate external switcher tally.
If the remaining hold is too short or Preview is blocked, the cue keys
are unavailable.
Click **Cue A** or **Cue B** above the corresponding picture, or press
**A/B**, to cue that selection. Playback includes all recorded frames in
between, even those not sampled by the desk. The original shared mark is
unchanged. **J** or **Esc** discards unconfirmed changes.
No extra media request is sent when jogging.

**Check returns without losing a trim.** In mark review press **L** or
choose **View returns**. Programme and Preview continue updating. The
paused sample tick and range remain above them. Transport, trimming and
jogging are disabled here. **L** resumes on the same sample with the
same undo history. Wait for the held pictures to reappear before Cue.
**Esc** or **J** exits review and discards unconfirmed changes. Checking
returns never extends a hold, freezes a cue or pauses the link checks.

**Recover an earlier mark.** With Preview free and at least two confirmed
shared marks, press **K** or choose **Marks** in the mode menu. Use **←**
and **→** to browse by source end, then start and expiry. **Enter** pins
the displayed mark locally in Cue mark mode. It sends no edit. **Esc**
leaves the previous pin and trim intact. Selecting a different mark clears
the old local trim and releases its retained samples. Each mark keeps
its original expiry. If the recorder cannot confirm the full list or the
displayed mark has changed, go back and reselect. A monitor interruption
closes the browser. Check the pin and available comparisons when pictures
resume. The selector shows whether **Enter** keeps or clears a confirmed
trim. **A/B** cue only after
you have returned to the controls.

**Check the reverse while parked.** If the published cue matches your
pinned selection and it contains paired samples, **J Compare A/B** opens
a read-only comparison of that selection. Arrows move only the local
cursor. Neither trimming nor transport is available here. **J** or **Esc**
returns to the live controls; it does not cancel the still. Check the
remaining Roll window there. The hold continues counting down. The desk
leaves comparison automatically if the cue changes, rolls, expires or
loses picture confirmation.

After the recorder confirms a trimmed cue, this desk remembers that
selection for the reverse angle. Once Preview is free, check the **Trim**
range and press **A** or **B** to park the same moment again. **R** on
the returns page restores the full pinned mark; **J** reopens the trim
if matched samples are still cached. A new mark or reselecting the mode
clears the remembered selection. Nothing is automatically cued or rolled.

In **Cue mark**, **Next M** changes the length of the *next* feed mark.
It leaves the pinned range and reverse-angle trim intact. If **M** is
unavailable, the strip shows the limiting camera and available frames
against the requested length. Choose a shorter duration or wait for more
protectable history. The pin changes only after the new mark is confirmed.
If **holds full** appears, a shorter duration will not free a slot.
The countdown shows the limiting camera's next expiry. Existing marks
can still be cued. The desk never releases another operator's protection.

**A/B follow the visible recipe.** In Replay and Latest mark they roll
immediately after the server lead. In Two angles the key selects the
first angle. In Freeze it selects the still. **End** ends a running
preview insert. Its label shows the underlying feed at the sampled tick.
That can differ from the scheduled **OUT** destination: ending early
leaves future feed cuts in place. End expires at the next cut, so check
the refreshed destination if the command expires. A feed gap warns of
a missing or failed picture at the sampled tick.
Replay and Director show the earliest known capture gap still to reach
each delayed camera feed. The countdown uses the sampled server tick.
**Now** counts only the known remaining missing frames; an ongoing gap
can grow. This warns about the underlying camera even under an insert or
when routed elsewhere. It does not predict a Programme miss. The warning
clears on stale monitoring. Older servers omit `inputs[].upcoming_gap`
(a half-open source interval), so silence alone cannot prove continuity.

Replay and Director both show the next feed cut. **Under insert** means
the underlying route changes while the current replay or still covers
it. **At OUT** means the cut coincides with the scheduled return. After
an early End, watch for a continuing feed-cut countdown: the immediate
return can be A even though the feed will still switch to B.
Held keys and modified shortcuts are ignored. While a
menu is open, Esc closes it and transport shortcuts are disabled.

The call line shows a scheduled angle change separately from the return
to delayed feed. For adjacent bookings on the same camera at the same
speed, **Jump back** or **Jump forward** counts source frames from
the expected next frame. The countdown and run length still
use playout time. Continuous splits need no jump call. A new freeze
on a different frame shows **Still change**. Older reports without
complete shot boundaries cannot confirm jumps.
The final two seconds are highlighted. Buffered duration
is expressed in playout time, including holds and repeats. Recorded media
is not necessarily in memory. A future return awaiting capture is distinct
from a known gap. Neither a booking receipt nor buffer coverage proves
that a picture was published.

Before the cue starts, Replay and Director show the time until it starts
and the booked hold duration. Once active, **hold left** counts down to
expiry, separately from source length and the Roll window.
**Expiry →** shows what is scheduled if the still runs out
without a Roll or Cancel. An adjacent insert starts immediately; in that
case the eventual feed return is not the expiry destination. The desk
omits the prediction until the schedule confirms the boundary.
When the next shot limits the two speeds differently,
**Windows** counts down the time left for Linux to accept each speed.
**Only ½×** means quarter speed would overlap the next booking. A common
**Roll window** appears in the final two seconds before admission closes.
These times include the recorder's required lead but do not allow for
network transit. They do not confirm picture readiness or reserve a slot.
The operator's selected speed stays local until Roll is
booked. **OUT** counts down to the end of the entire contiguous replay.
For two seconds after a return, the desk can show the recorder's exact
first publication after that block: camera and delayed source tick,
scheduled black or a black substitution, including any late flag.
This evidence survives skipped monitor samples and clears on the next
insert. It describes that boundary only, not the entire sequence.

## Recovering a connection

During startup and reconnection, wait for two fresh advancing clock samples.
An expired or backwards clock closes local comparison and discards its
trim and shortcut bindings. The protected mark on Linux keeps its original
expiry. Check the current Preview state before making another selection.
Samples are aged from the start of the request. A backwards tick in the
same epoch cannot replace the pictures. A new epoch resets the recipe
and invalidates old receipts. A preview-link failure leaves picture
monitoring independent. Only a read-only monitor probe reconnects the
control channel; edits are never automatically resent.

**End** and return cuts bind the displayed preview revision and return
tick. A later edit can invalidate that choice even if it preserves the
return time. Check the new schedule before deciding again. The desk
disables these actions against older servers without revision support.

If the outcome is unknown, check Preview, its queued shot and any active
cue. For Roll and Cancel, the warning identifies the original cue number,
camera and source range even if another operator has replaced the cue.
Wait for a fresh report at or beyond the original command's expiry tick
with its Preview picture available. Only then can you acknowledge the
warning in Replay. An
expired deadline prevents late admission but does not reveal whether
the command already ran. Acknowledgement only re-enables controls. If the timeline
no longer resolves the uncertainty, check the server log before rebooking.

## Watch the cameras before replay delay

Open this read-only view alongside the bus desk when you need to follow
the action at the input. It has its own SSH process and never sends edits.

```sh
# Recorder-generated cameras
"$desk" --check-cameras "$host" "$session"
"$desk" --cameras "$host" "$session"

# External producers: use the Linux MXL directory passed to replay run --input.
"$desk" --check-cameras "$host" "$session" /dev/shm/production-inputs
"$desk" --cameras "$host" "$session" /dev/shm/production-inputs
```

The check requires two fresh, advancing samples and decoded images from
all configured cameras on the confirmed sample. JSON identifies the
Source and input Flow UUIDs, Grain, source tick and estimated upper age
in microseconds. `capture_lag`, `lookback` and `bus_delay` are ticks at
50 Hz. `REPLAY_EXPECT_EPOCH` pins both modes to a specific recorder run.

The bridge requests the same Grain index from every camera:
`epoch + next - 1 - lookback`. Internal writers have already published,
so lookback is zero. External producers get one tick, even if the
recorder waits several ticks to ingest HQ. A slow producer can therefore
show an unavailable proxy and still record successfully. The camera path
neither reads disk nor waits for replay processing. By default, each
request makes JPEGs directly from the production MXL inputs.

To compare camera delivery over one persistent connection per test:

```sh
"$desk" --check-cameras "$host" "$session" --measure 100 "$domain" --proxies "$proxy_a" "$proxy_b"
"$desk" --check-cameras "$host" "$session" --measure 100 "$domain" --proxies "$proxy_a" "$proxy_b" --align50
"$desk" --cameras "$host" "$session" "$domain" --proxies "$proxy_a" "$proxy_b" --align50
```

`--measure 2..100` excludes the setup request. It reports incomplete
delivery rather than failing on a missing JPEG. Check `clock_confirmed`,
`camera_requests.a_decoded`, `b_decoded`, `fresh_sets_per_second`,
`repeats` and `unsampled_ticks` together. `input_age` estimates age at
decode, `before_next_reply` estimates how old that set gets before the
next reply. Both include the external lookback and use complete sets
only. Neither measures display latency. The default targets 20 ms.
Experimental `--align50` subtracts just the declared lookback from
phase feedback to aim for a request 4 ms after each recorder tick.
Stale or inconsistent feedback falls back to fixed pacing. The age
and freshness checks always charge the full lookback.

### Use paired MXL camera Flows

Run `target/release/examples/practice paired A.mp4 B.mp4` on Linux for
a two-angle rehearsal. Use its `--input … --lag 3` line for the recorder.
Use the **separate** `--proxies` line with the desk, for example:

```sh
"$desk" --check-cameras "$host" "$session" "$domain" --proxies "$proxy_a" "$proxy_b"
"$desk" --cameras "$host" "$session" "$domain" --proxies "$proxy_a" "$proxy_b"
```

The camera bridge reads only the two small Flows in this mode. Each
must be 320×180 progressive 50 Hz v210, narrow-range BT.709 SDR, with
the production Flow's `source_id`, that Flow as its only `parents`
entry and no publication delay. The bridge gets the production Source
from the recorder, so the proxy domain need not contain the HQ pictures.
Use the same absolute Grain index on both paths. The check returns
`input_sources` (upstream Source UUIDs), `proxy_flows` and `flows`
(production Flow UUIDs) in camera order. `sources` are the local
editorial aliases used in Replay commands and camera reminders.
Pairing requires both upstream identities; a legacy production Flow
without `source_id` can still be sampled directly.
Swapping the two IDs fails attachment. A missing proxy stays blank;
it never triggers a read of the larger picture.
`publication_offset` reports the scheduled HQ offset in ticks. If it
exceeds the camera lookback, a direct HQ thumbnail request is early.
Use `--proxies` to watch the action before that publication.

For a producer that publishes dedicated proxies promptly at the start
of each tick, try **`--current`** after the proxy UUIDs, before `--align50`:

```sh
"$desk" --check-cameras "$host" "$session" --measure 100 "$domain" \
  --proxies "$proxy_a" "$proxy_b" --current --align50
```

This optional camera mode asks for `epoch + next - 1` on both proxy
Flows (`lookback: 0`). It can save one period, but the producer now
has only the request phase to finish publishing. Missing pictures
remain blank. Neither an earlier pair nor an HQ image substitutes.
Compare decoded counts and held age against the one-tick default before
using the same flags with `--cameras`. The bridge and desk must both
support the option. Recorder sampling and delayed buses are independent.

For producers that start scaling **at** the boundary, replace `--current`
with **`--current-wait`**. A bridge arriving early can wait for the exact
proxy until 12 ms from the source boundary. A and B share this cutoff;
if A uses all the time, B is sampled immediately. A later request still
checks both once without waiting. `wait_until_us` reports the configured
cutoff, not measured wait. This is a budget for MXL availability only;
if the SDK returns an incomplete slice count during publication,
the reader can check the same header once more without waiting inside
that budget. Both the initial and post-copy checks must pass before
using the picture. No other camera or previous Grain substitutes for it.
JPEG and delivery add time. Compare against the one-tick default when
the path cannot sustain 50 sets/s. Neither option changes the time
associated with a copied camera moment.

When a picture returns, its camera label retains the last missed proxy
tick for three seconds. This reports a specific desk sample that was
unavailable or undecodable. It is not evidence of lost HQ. An unsampled
tick between requests does not trigger this alert.

By default the rehearsal producer prepares both sizes from the same decoded
frame before its boundary and publishes proxies first. This tests
the pairing and separate readers, not independent network arrival.
The final hop to the desk still uses JPEG over SSH.

To rehearse a slower production path, run the producer below, then
use its printed domain in a second Linux shell. No recorder is needed
for the check.

```sh
target/release/examples/practice paired A.mp4 B.mp4 --hq-lag 5
target/release/examples/practice verify-pairs "$domain" 5 150
```

`--hq-lag` delays production publication by 0–1450 ticks (here 100 ms).
The original Grain index stays intact. For nonzero offsets two independent
decoders per angle read the same timestamp-checked file, starting at the
same picture. Each decoder rotates four buffers regardless of the delay.
Use the **printed** recorder `--offset` and `--lag` values. The verifier
instead takes the **producer** lag and 1–1500 pictures per camera.

The check reads each proxy one period after its boundary, then reads
the same HQ index after the specified additional lag. It regenerates
the small frame and checks every byte including padding. At declared offsets of
two ticks or more, HQ must still be unavailable at the first probe.
JSON lists zero-based missing or different pictures per angle. The
check exits unsuccessfully on any mismatch, unexpected early HQ or
verification pass crossing the next boundary. This checks two sample
times, not the exact instant HQ arrived. It holds at most
`min(count, lag + 1)` small pictures per angle. To check nine seconds
of separation without a recorder, use `--hq-lag 450` and
`verify-pairs "$domain" 450 150`.

To rehearse uneven arrivals, append `--burst-b 2..6` to `paired`.
Camera A stays clocked. B releases each group of HQ pictures together,
in order, on the final picture's boundary. Both proxies still run at
50 Hz. The publication offset is the nominal schedule; the burst adds
zero to `group size − 1` ticks of lateness. The producer swaps up to
five extra frame buffers and never changes a Grain's original index.

```sh
target/release/examples/practice paired A.mp4 B.mp4 --hq-lag 50 --burst-b 4
# In another terminal, with the printed domain:
target/release/examples/practice verify-pairs "$domain" 50 60
target/release/examples/practice verify-pairs "$domain" 53 150
```

The first probe deliberately samples too soon for some B pictures.
The second samples at source + 54 (one proxy period plus 53), matching
the printed recorder `--lag 54`. This uses four ticks of the ten-slot
history. It tests bounded publication jitter on local shared memory.

The viewer targets 20 ms between requests with one outstanding at a time.
Input age is estimated from the scheduled Grain boundary at render time,
not camera exposure or physical screen refresh. The desk hides stale
pictures after 500 ms and blanks an unavailable angle independently.
Camera pictures never confirm bus publication, recording or switcher tally.

### Carry a camera moment into Replay

Replay shows source ranges as the first and **last visible** picture
in the mark browser, booking confirmation and unknown-outcome message.
For example, `510–519` always contains ten pictures. The recorder
protocol uses the equivalent half-open range `[510,520)`.

1. With both camera pictures fresh, press **C** or click **Copy moment**
   in Camera inputs when the action happens. The picture is selected on
   pointer press, not release. The clipboard records the displayed source tick,
   recorder epoch and both Source/Flow pairs. It contains no pixels.
2. In Replay with `--preview`, close any open menu or comparison and
   paste with **Ctrl+V** or **Cmd+V**. You can paste or dismiss a local
   reminder during a cue or replay. That does not change the active
   Preview or queue a command. **P** remains unavailable until Preview
   is free; the history window continues moving meanwhile. The desk
   checks the session and ordered camera identities. If the moment is
   ahead of the delayed feed, a countdown shows when it will arrive.
    On external inputs, **HQ due** and **Sample** show upcoming scheduled
    handoffs before that feed boundary. Even when the nominal publication
    offset is zero the recorder can sample several ticks later. These
    are not recording confirmations. Engineering shows both intervals:
    publication to sampling and sampling to delayed feed. The monitor
    and Preview links must agree on this schedule within a session.
   If a reported capture gap intersects your selection, Replay names
   the affected angles and suggests a shorter preset if one clears
   that gap. If fewer than ten pictures remain, choose another moment.
   Copying and pasting are local: **nothing is protected yet**.
3. Choose the length under Replay or Cue mark. Once both feeds cover
   the interval, check its inclusive endpoints and press **P** or click
   **Mark moment**. The copied picture is the **last** frame; for
   example, ten frames ending on tick 519 request `[510,520)`. The
   ordinary **M** shortcut still ends at the displayed feed boundary.
4. Wait for the shared mark receipt before selecting a camera to cue.
   **X** dismisses a local moment. It never releases a shared hold.

Replay keeps up to four local moments. A valid paste selects that moment.
**N** cycles through the others, or click a waiting source tick directly.
Each waiting moment shows its feed countdown, a known gap or the current
range check for the selected length. **Range fits** describes the latest
sample, not a hold. Selecting a moment never sends a command.
A fifth distinct paste asks you to dismiss one first. A failed paste leaves
the previous selection visible. Gap warnings follow each moment, even
while another is selected. After dismissing or marking a moment, explicitly
select another before **P** can act on it. No reminder reserves history.
The camera view cannot arm edits. The delayed desk rechecks
history, available hold capacity, Preview state and the command deadline.
Missing the window never moves the requested end forward or schedules
an automatic command.

## What crosses the link

* **Pictures:** a persistent SSH process runs `replay bridge SESSION pictures`.
  One `pictures` request samples the latest monitor state. The bridge
  copies both MXL outputs at `epoch + tick - 1` before encoding each as
  320×180 BT.709-derived JPEG. When both pictures are present, the sidecar
  encodes Preview on one persistent helper while encoding programme on the
  requesting thread. It collects both results before accepting another
  request. If helper creation fails it encodes serially. The separate
  Preview **control** channel never waits for the JPEG worker.
  Readers are reused across samples and
  reattached on an epoch change. An unavailable publication has an empty
  image slot, never the previous picture. Live proxy slots require a complete
  JPEG ending in its end-of-image marker at exactly 320×180. The desk checks
  dimensions before allocating the picture and decodes YCbCr directly to
  BGRA. A missing proxy is not evidence
  that playout missed its deadline.
* **Preview:** `--preview` opens another SSH connection running
  `replay bridge SESSION preview`. The bridge parses the same control
  grammar as the recorder. It permits `monitor` and only bounded
  `@EPOCH before TICK` preview feed cues, freezes, double-feed cues, mark
  recalls, exact shared marks (1–100 frames, up to 3000 ticks), cue,
  play, cancel, current replay clears and returns. The engine rechecks the
  guard when applying the command. The desk does not retry an edit on
  disconnect; check the new monitor state if the outcome is unknown.
  This allowlist limits the bridge, not the permissions of an SSH account
  with shell access.
* **Backpressure:** one request in flight per channel, no media backlog.
  The desk targets a minimum 40 ms between picture requests by default,
  20 ms with `--50fps`, or the phase-aware interval above with `--align50`. Each response
  must complete before the next request, so WAN round trips can reduce
  cadence. The 500 ms freshness budget starts at request dispatch or
  earlier if the bridge reports pre-request output age. An advancing
  tick alone cannot make an old output fresh. Repeats never extend the
  budget. Missing timing uses request dispatch; inconsistent service
  duration exhausts the budget. At 100 ms the session header or camera
  age turns amber, including when replies stop arriving. This is an
  early warning about the freshness budget used, not a measurement of
  one-way network latency. The check runs on updates and a 50 ms UI
  timer, so display of the warning depends on the UI being responsive.
  Expiry at 500 ms disables edits and clears parked
  comparisons. Two fresh samples showing forward motion are required to
  recover. `--check-remote` and the `clock_confirmed` measurement use
  the same test. The desk releases superseded proxy
  textures. The SSH transaction budget is ten seconds on a new channel
  and two seconds on a reused one, including partial reads and writes.
  An exchange failure identifies the channel, whether the link was new
  or existing, and whether the request or reply failed. A Preview reply
  timeout does not tell you whether the recorder accepted the edit.
  Closing the client leaves playout and accepted edits intact.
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

For the complete transport drill use `bridge::tests::stepped_fixture`
instead, with its printed `/dev/shm/replay-step-test-XXXXXX` path and
the laptop test `preview::transport::tests::stepped_preview_transport`.
Start from a fresh fixture, with no other clients. Stop it the same way.
Each four control requests advance one synthetic tick, up to 100 ticks.
The test marks `[10,20)`, cues A, verifies the recorder rejects a Roll
before publication, cancels, cues `[12,18)` on B, waits for
publication and rolls at half speed. It checks the original shared mark,
every scheduled source tick through the return,
both proxy slots and programme isolation. It cues the same trimmed moment
on A without entering the edit points again, then cancels. A second client
checks recorder and camera identity over its own Preview link, then changes
the return route of another replay. The first client's older End must
be rejected even though the return tick still matches. The drill checks
the replay continues and returns to the chosen feed. A third replay ends
early: the desk verifies the immediate return to delayed A and the
preserved cut to B at the original OUT. This exercises transport and
scheduling without measuring frame rate or storage throughput.
For a second drill on a fresh fixture, set `REPLAY_TEST_QUARTER=1`
on the client test command. It switches speed while parked and verifies
all 24 output ticks of the six-frame selection at quarter speed.
Optionally add `REPLAY_TEST_INTERRUPT=1` to the client command to close
the picture socket while B is parked. The drill expects one failed sample,
checks the same cue over the independent Preview connection, then reconnects
and verifies advancing pictures before issuing Roll once. Unexpected link
failures still fail the drill.

For a lost Roll receipt drill, set `REPLAY_TEST_LOST_ROLL=1` on the
**client**. It sends Roll once, reads only the first byte of the
bridge reply, then closes that Preview connection. A read-only probe
reconnects it. Even when the moving pictures match, controls must stay
locked until the admission deadline has passed, fresh pictures have
arrived and the test explicitly acknowledges the unknown outcome.
The scheduled range is used only to verify the fixture's pictures.
No edit is retried.

For an independent check of the full transport drill, set
`REPLAY_TEST_TRACE=1` on the **Linux stepped fixture**. At shutdown it
checks the retained Cancel rows for cues 1 and 3, the selected B range,
each repeated picture and the delayed B camera and source at the
explicit return for cue 2. It uses temporary
shared-memory log segments and synthetic zero offsets, not measured timing.
Leave this unset for a partial drill or a read-only check.

Set `REPLAY_TEST_BOOKING=1` on the Linux stepped fixture to reserve a
future A still at tick 145. The full desk drill checks one-second parks
for both angles instead of the default 30 seconds; the server checks
that the original future booking survives all edits at shutdown.

For a separate no-Roll drill use `REPLAY_TEST_EXPIRY=1` on **both**
ends and `REPLAY_TEST_BOOKING=1 REPLAY_TEST_TRACE=1` on Linux. Leave
the other drill options unset. Cancel A after its first publication,
then let B expire without sending further edits. The test checks that
Roll closes while Cancel is still available, that all 50 B still ticks
match and that delayed B returns after both exits. The two retained
cue traces must contain no accepted Roll.
Add `REPLAY_TEST_RESELECT=1` on the client to create a second mark,
select the first through **K → Left → Enter**, and verify that both cues
use the original protection while the newer shared mark remains latest.
