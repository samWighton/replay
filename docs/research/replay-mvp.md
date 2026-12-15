# Replay MVP: proxy preview and full-resolution playout

**Status:** Proposed architecture.

The operator needs a responsive, frame-accurate preview. Only the MXL/DMF playout host needs the full-resolution media. Keep those bandwidth requirements separate and give both systems the same recording timeline.

```text
Blob storage
  ├── Proxy media ──────────────► GPUI operator app
  │                               │          ▲
  │                          commands    output status
  │                               ▼          │
  └── Archive media ────────────► Playout service ──► MXL ──► DMF consumers
```

## Three components

1. **Blob storage:** Store the archive, proxy renditions and a recording manifest. The manifest maps source frame numbers to objects and byte ranges or decode points for each rendition. Storage chunk boundaries can differ between renditions.
2. **GPUI operator app:** Fetch and cache a proxy for scrubbing, frame stepping and choosing replay points. Send commands using the recording ID and source frame number, independent of proxy resolution or encoding.
3. **MXL/DMF infrastructure:** Run a playout service close to the archive storage. Fetch and buffer archive media, decode or unpack as needed, and publish uncompressed frames to MXL on the output clock. Report readiness, actual output position and errors to GPUI.

## First operator workflow

1. **Preview:** Scrub locally without disturbing program output or requesting archive data for every mouse movement.
2. **Cue:** Send a recording ID, target frame and cue ID. The service fetches the archive frames and prepares the output buffer. A newer cue supersedes an older one.
3. **Ready:** Confirm the matching cue ID and prepared source frame. Show preview position separately from output status. A visible proxy frame does not mean the archive is ready.
4. **Play:** Start the prepared cue on the playout host's clock. Report the source frame actually published to MXL. GPUI displays this feedback rather than estimating output position from its own playback timer.

## First experiment

Use one recording, one proxy and one playout host. Start with a **640×360p50 proxy** of the **1920×1080p50 archive**, preserving every source frame and event marker. At packed 10-bit 4:2:2 this reduces the payload from 2,073.6 to 230.4 Mb/s. If the operator link needs a lower bitrate, test compression with short or independently decodable seek intervals.

The existing [R2 seek experiment](../../r2-bench/README.md) used 360p25. It is useful evidence for proxy retrieval, but does not establish frame-accurate 50 fps preview or sustained archive delivery. Measure the two paths separately:

| Path | Measurements |
|---|---|
| Preview | Scrub to visible frame, bandwidth and seek accuracy |
| Archive | Cue to ready, sustained throughput and buffer underruns |
| Output | Play to first MXL frame, agreement with the selected proxy frame and output cadence |

Test seeks across chunk boundaries and rapid cue changes. Confirm that the first published frame matches the most recent accepted cue. Validate MXL locally before [cross-host testing](mxl-fabrics.md).

## Open decisions

- Is the archive stored uncompressed or in a production codec decoded by the playout host?
- Does the MVP need replay while recording is in progress? If so, expose separate proxy and archive availability so the UI can identify the latest playable frame.
- Does the operator need a return video feed to monitor actual program output, or is frame-position feedback sufficient?
