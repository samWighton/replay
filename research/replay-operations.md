# How sports replay works with the director

**The operator offers a shot. The director decides whether and when to use
it. The replay server plays it. The production switcher puts it to air.**
Roles can be combined, especially on small shows. Those four decisions
still matter when designing the controls.

## Signal path and responsibilities

```text
Camera ISOs ──┬─────────────────────────────► production switcher ──► show PGM
              └─► continuous recorder ──► replay X / Y ──────▲
                         │                      │
                         └─► operator review    └─► director multiview
                               + transport ◄─────── switcher tally (if provided)
```

* **Replay operator** watches isolated camera feeds (ISOs), including
  cameras not currently on air. Continuous, synchronised recordings
  (“record trains”) remain searchable while new pictures arrive. The
  operator finds the moment, judges which angle tells the story, cues
  the start, offers it over talkback and runs it on call. Useful moments
  can be retained for packages.
* **Producer, replay lead or VT coordinator**, where present, filters
  competing offers, assigns operators or assembles a sequence. In the
  [Fox NFL truck interview](https://www.youtube.com/watch?v=u_V8IlitveE),
  operators describe “selling” a look directly to the producer.
  [Premier League VT coordination](https://peterbroadcast.com/blog/how-vt-coordination-works-premier-league.html)
  describes a coordinator tracking which channel is ready.
* **Director** follows the live action, chooses what the audience should
  see, calls the replay order and decides when to get out. In a
  [Champions League truck](https://www.champions-journal.com/1000/directors-cut),
  the director calls successive replay outputs A, B and C. Output letters
  identify feeds to the switcher, not necessarily camera letters.
* **Vision mixer / switching technical director** operates the production
  switcher on those calls, including transitions into and out of replay.
  A switching director may operate it directly. See
  [The Broadcast Bridge's control room interviews](https://www.thebroadcastbridge.com/content/entry/20993/live-sports-production-control-room-teams-workflow).
  The director can see replay returns before taking one.

## One basketball play

Illustrative talkback, not a standard script. Agree output names, who
calls rolls, who triggers the wipe and which tally is authoritative before
the show. A **roll** may precede a **take** to allow for a transition.

| Action | Talkback / operator decision |
| --- | --- |
| The guard drives. The operator tags the moment across cameras. | Stay aware of the live game. A tag is a time reference, not a finished clip. |
| Play stops. Jog backwards, compare angles at the same instant, find a clean lead-in. | Wide shows the drive; baseline reveals the contact. Choose the second if the director wants the foul. |
| Park replay X on the lead-in, confirm pictures, offer content and actual running time. | Operator: “X, baseline contact, four seconds. Reverse on Y.” Two seconds of source at half speed takes four seconds on output. |
| Director: “Stand by X.” | Hold the first frame. Do not jog X to look for the reverse. Use an independent preview or second output. |
| Director: “Roll X … wipe X.” | Operator starts X. Vision mixer transitions to X. The operator watches tally and remaining time. |
| Director: “Forget Y, ready one.” | Operator drops the second offer. If useful, count down: “Two, one, out.” The director can leave early if play resumes. |
| Director: “Take one.” | Vision mixer returns to camera 1. Confirm X is clear before searching on that output. Keep the angle for highlights if needed. |

The operator can also roll from the record train without first naming or
saving a clip. A common sequence repeats the **same** moment from a
second angle; a continuous cut from wide to tight is a different edit.

## Typical controls and why they matter

| Control | Operator's intent |
| --- | --- |
| Live / E‑E, Return | Follow the incoming feed or return from a search. This targets the controlled replay channel; it does not tell the switcher to take live. |
| Mark / POI, Last Mark | Tag the incident in one gesture, then jump back. Keep a live mark distinct from the position being reviewed. |
| Jog wheel, fast jog | Search forwards/backwards and settle on one frame. This controls position. |
| Camera keys, sync or gang, multiview | Inspect several angles at one timecode, then choose a source without losing the play. |
| In, Out, Go to In/Out | Define and check the usable range. Out conventions differ; show the last included frame and duration. |
| Cue, Play / Roll, speed lever (T-bar) | Park at the start, start transport, then vary playback speed or hold. Speed is independent of jog. |
| PGM / PRV, channel select, Take | Prepare a second shot without disturbing the first. An internal replay Take changes the replay feed, not necessarily the show's programme. |
| Stop / Dump, clear, clip banks and playlists | End a run, discard a selection, save or assemble highlights. Stopping an on-air source before the switcher leaves can expose a freeze. |
| Talk | Where the intercom is integrated, hold a physical key to offer a shot without taking a hand off the controller. |

### What the director sees depends on the routing

Before assigning keys, ask the switching director: **“Do you want two
separately switchable replay returns, or one return with me chaining
the angles?”** These lead to different working arrangements:

* **Independent X and Y.** The switcher sees two sources. Roll X, keep Y
  parked, then roll Y if called. The vision mixer decides the transition
  between them. Ganging the two transports would remove that independence.
* **One return with internal preview.** The switcher sees X. The operator
  prepares the next angle in private preview and uses the replay panel's
  Take to change what X carries. If X is on air, that internal change is
  visible immediately. Agree who owns the sequence.

Riedel documents [output selection and ganging](https://manuals.riedel.net/simplylive/2.1/working-with-program-outputs)
and the [internal Take](https://manuals.riedel.net/simplylive/2.1/using-the-take-key).
Its Take guidance warns that a stored clip can stop at Out while the
switcher is still on the replay. A record train can provide moving
pictures beyond the intended end. Agree whether a roll will carry on,
hold, or return to feed, and tell the director about hard stops.
DMF's scheduled return is to the **delayed** feed, not the live edge.

### Four distinctions to preserve in a remote controller

* [Jog versus T-bar](https://manuals.riedel.net/simplylive/2.1/t-bar-and-jog):
  changing the search position and changing output speed have different
  consequences. Changing speed also changes the time left to call out.
* [Mark versus Last Cue](https://manuals.riedel.net/simplylive/2.1/using-cues-and-marks):
  a remembered point can refer to a live input, an output or a historical
  review position. “Cue” can mean a bookmark on some panels.
* [Live versus All Live](https://manuals.riedel.net/simplylive/2.1/going-to-live):
  returning an output need not lose the operator's search position.
* [Talk](https://manuals.riedel.net/simplylive/2.1/using-the-talk-key)
  is an intercom function. An offer over talkback neither starts transport
  nor changes the switcher. Tally should come back from the switcher.

References: [EVS LSM-VIA remote, viewer and MultiReview](https://evs.com/products/live-replays-storytelling/lsm-via),
[EVS LSM-VIA manual, sections 3–5](https://manuals.plus/m/1a89a3f312fc035b67694920a3062351a4fed84e55a6b43bc8bc4152d3f1fae2.pdf),
[Riedel Simplylive synchronised replay review](https://manuals.riedel.net/simplylive/2.1/using-the-replays-key),
[Blackmagic Replay Editor manual](https://documents.blackmagicdesign.com/UserManuals/DaVinciResolveReplayEditor.pdf).
[Blackmagic's integrated workflow](https://www.blackmagicdesign.com/products/davinciresolvereplay)
illustrates the smaller-show alternative: Run and Dump can trigger a key
and stinger automatically. Do not assume this routing on an external mixer.

## Implications for DMF Replay

1. Keep camera pictures and the selected instant dominant. Give mark,
   jog, source, cue and roll stable controls reachable without looking
   away. Show relevant choices in context, not every permutation of
   source, speed and duration. Keep engineering diagnostics accessible.
2. The [delayed-feed workflow](../docs/remote-desk.md#mark-cue-and-roll)
   now supports **mark → compare sampled angles → park Preview → roll
   when called**. Sampling the two returns does not provide frame-accurate
   all-camera search. Archive review does, but has no live playout authority.
   Keep immediate scheduled replay separate from the parked cue.
3. Show output identity, first-frame evidence, speed, actual running
   time and time remaining. A scheduled booking, a published Grain and a
   switcher tally answer three different questions. Without switcher
   feedback, on-air status is unknown. Never infer it from DMF programme.
4. Keep the authoritative playhead and protected media on Linux. A remote
   mark should identify whether it refers to the live edge or to the
   displayed Source and timestamp; an operator looking at a delayed proxy
   must not silently mark the later server receive time.
