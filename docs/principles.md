# Time-shifted live production

We're building a system that lets a director see what just happened, compare synchronised camera angles and revise cuts before the audience sees them. In the current prototype, a Mac controller previews two cameras while a Linux engine records them and plays the programme out through MXL, ten seconds behind live.

The longer-term goal is to combine delayed live feeds, replays, prepared packages and archived footage on one editable timeline. For now, we're exploring storage and delivery across local machines without cloud storage.

## Draft principles

### Architecture

- **Separate responsibilities.** Give the UI, editorial control, media storage and transport, and MXL processing clear interfaces.
- **Define behaviour before wire formats.** Agree on what each operation means before choosing how to encode or transport it.
- **Keep deployment flexible.** Let components run together or on separate machines without changing their responsibilities.
- **Make each component testable in isolation.** A simulated peer should be enough to develop and verify either side of a protocol.
- **Reuse open standards where they fit.** Start with NMOS for discovery, TAMS for time-addressed storage and MXL for local media exchange. Evaluate OTIO for editorial interchange and QUIC or MoQ for delivery.

### Media and time

- **Address media by source and time.** Let consumers find footage without knowing its filename, storage location or chunk boundaries.
- **Make availability discoverable.** Advertise which representations and time ranges exist, including gaps and moving retention boundaries.
- **Keep representations aligned.** A frame chosen in a proxy should resolve to the corresponding production frame.
- **Make time domains explicit.** Define how capture time, source position, programme position and output deadlines relate across machines and media rates.

### Editorial intent

- **Store edits as intent.** Describe which source to present, at what time and speed, while preserving the original footage.
- **Keep edits separate from viewing activity.** Scrubbing and previewing should never change the programme.
- **Make the on-air boundary clear.** Operators should know which edits have been accepted and which frames are already committed to playout.
- **Reuse media by reference.** A replay can retain a source range, and a package can reference an existing composition.

### Media delivery

- **Keep scrubbing local whenever possible.** Cache enough proxy footage near the operator to avoid a network round trip on each cursor movement.
- **Communicate current interest.** Let consumers describe the sources, time ranges and quality they need, then revise or withdraw that interest.
- **Distinguish urgency from deadlines.** A cursor preview is useful immediately; a future programme frame must be ready by a specific time.
- **Share overlapping work.** Reuse retrievals and cached frames across consumers, and stop speculative work when nobody needs it.
- **Use predictable demand.** Prefetch scheduled programme frames and likely browsing destinations before they're requested for display.
- **Plan for slow requests.** Use measured latency distributions across retrieval, transport and decoding to decide how far ahead to work.
- **Protect playout under load.** Reduce preview quality or discard stale previews before allowing interactive work to disrupt programme output.

### Resource limits

- **Let each machine manage its own limits.** Bound RAM, disk and network use according to local capacity, even when remote demand grows.
- **Distinguish cached copies from retained footage.** Evict recoverable copies first and protect originals needed by saved edits or imminent playout.
- **Make capacity failures explicit.** Refuse work that cannot fit safely rather than exhausting the host or silently losing retained media.
