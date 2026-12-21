# Development brief — Virtual Basketball Camera Generator

## Objective

Build a standalone application that generates multiple synchronised video feeds of a virtual basketball match, using real-world basketball tracking data to drive a shared 3D simulation.

The application will act as a collection of virtual broadcast cameras, providing realistic source material for developing, testing and practising live production workflows, including vision switching, instant replay, recording and playback.

The switching, recording and replay software is being developed separately. This application is responsible exclusively for generating the camera sources.

Prioritise realistic action, camera operation, temporal accuracy, repeatability and rendering performance over photorealistic graphics.

## Technology stack

Preferred initial implementation

- Rust
- [Bevy](https://bevy.org/) game engine
- wgpu with Vulkan backend on Linux
- Headless rendering to independent GPU textures
- glTF/GLB assets where appropriate
- Configurable application through TOML or equivalent

Relevant Bevy references

- [Render to texture](https://bevy.org/examples/3d-rendering/render-to-texture/)
- [Headless renderer](https://docs.rs/bevy/latest/src/headless_renderer/headless_renderer.rs.html)
- [Animation examples](https://bevy.org/examples/)

Avoid unnecessary dependencies on windowing systems. An optional interactive development preview would be useful.

## Basketball tracking data

Use **[SkillCorner Open Basketball Data](https://github.com/SkillCorner/opendata-basketball)** as the primary source of simulation data.

The dataset contains tracking data from ten Spanish Liga ACB basketball matches from the 2025–26 season, including derived basketball events.

Read the repository documentation and [tracking data dictionary](https://github.com/SkillCorner/opendata-basketball/blob/main/docs/data_dictionary/tracking_data.md) before implementing the importer.

The tracking data provides the following information.

- 25 Hz positional samples.
- Individual player identifiers and court coordinates.
- Three-dimensional ball coordinates.
- Game clock and shot clock.
- Period information.
- Frame indices and wall-clock timestamps.
- Associated event data, including shots, drives and picks.

Coordinates are expressed in feet relative to centre court. Convert into a consistent internal coordinate system, preferably metres.

Player coordinates represent ground positions. Skeletal movement, orientation and player height must be supplied by the simulation.

**Important data quality consideration.** Approximately half of the tracking frames may contain empty player and ball data during stoppages, breaks and other periods of dead time. Preserve the original timeline and explicitly handle missing observations. Do not interpolate blindly across extended gaps.

Support selecting individual matches and arbitrary time ranges within matches.

### Attribution

Credit SkillCorner for providing the underlying tracking data.

Render a small, tasteful, persistent watermark on every generated camera feed using the following text.

> Tracking data © SkillCorner

Position it in the upper-right corner, within the title-safe region, where it is unlikely to be obscured by lower-third graphics. Use a subtle contrasting shadow or translucent background to maintain readability.

The attribution should be independent of optional debugging overlays and remain visible in normal footage.

Also include attribution, a link to the dataset and the applicable [MIT licence](https://github.com/SkillCorner/opendata-basketball/blob/main/LICENSE) in the project documentation and distributed copies of the dataset. SkillCorner also requests notification when their data is used publicly.

## Simulation architecture

Maintain a single authoritative simulation world containing all players, officials where applicable, the basketball, court and environmental geometry.

All cameras observe the same simulation state.

```mermaid
flowchart TD
    A[SkillCorner match data] --> B[Tracking data importer]
    B --> C[Indexed match timeline]
    C --> D[Simulation clock]
    D --> E[Position interpolation]
    E --> F[Shared 3D world]
    F --> G[Virtual camera controllers]
    G --> H[Camera 1]
    G --> I[Camera 2]
    G --> J[Camera 3]
    G --> K[Camera N]
    H --> L[GPU render targets]
    I --> L
    J --> L
    K --> L
    L --> M[Video output interface]
```

Keep the following responsibilities logically separate.

- Data ingestion and normalisation.
- Simulation timeline.
- Player and ball movement.
- Character animation.
- Camera control.
- Rendering.
- Video output.
- Diagnostics and instrumentation.

The simulation should be capable of running independently of rendering.

## Temporal model

Timing accuracy is a primary requirement.

Use an explicit simulation clock independent of the game engine's default variable frame-rate update loop.

Support the following capabilities.

- Deterministic playback.
- Configurable output frame rates.
- Rational frame rates, including 60000/1001.
- Seeking to arbitrary timestamps.
- Pausing and resuming.
- Looping selected match regions.
- Configurable playback speed.
- Real-time and offline rendering.
- Frame-by-frame advancement.

Interpolate the original 25 Hz tracking observations to the requested output frame rate. Investigate linear and cubic interpolation, with particular attention to fast ball movement, bounce boundaries, sudden direction changes and interpolation overshoot.

Avoid accumulating floating-point timing errors. Derive presentation timestamps from frame indices and rational time bases.

Every camera rendering the same simulation timestamp must observe the same underlying world state.

Use seeded randomness for any procedural behaviour. Ensure seeking also restores or reconstructs stateful camera and animation behaviour.

## Visual environment

Create a recognisable, correctly proportioned basketball court with the following features.

- Hardwood floor.
- Accurate court markings.
- Three-point lines.
- Free-throw areas.
- Centre circle.
- Backboards, rings and nets.
- Court boundaries.
- Team benches.
- Basic stadium surroundings.
- Appropriate indoor stadium lighting.
- Contact shadows or equivalent visual grounding.

Use FIBA court dimensions as the initial reference, validating alignment against the tracking data.

The initial aesthetic should be clean and stylised. A visually coherent sports simulation is preferable to poorly executed photorealism.

Use original, appropriately licensed or procedurally generated assets.

## Players and ball

Represent all ten active players using visually distinct three-dimensional characters.

### Initial requirements

- Distinct team colours.
- Clearly visible jersey numbers.
- Recognisable human proportions.
- Configurable player heights.
- Directional orientation.
- Standing, walking and running animations.
- Visible basketball with realistic dimensions.
- Smooth positional movement.

### Subsequent improvements

- Dribbling.
- Passing.
- Receiving.
- Shooting.
- Jumping.
- Rebounding.
- Defensive movement.
- Procedural head and torso orientation.
- Inverse kinematics for hand-to-ball interaction.

Infer animation states from player velocity, acceleration, ball proximity, trajectory and available event data.

The recorded tracking data should remain authoritative. Avoid introducing a basketball physics engine that changes the outcome of recorded plays.

Where necessary, use procedural animation to reconcile the character pose with the observed ball position.

## Virtual camera operators

Each virtual camera should have an independent controller, physical position, orientation, field of view and tracking strategy.

Implement the following camera configurations.

| ID | Camera | Behaviour |
|---|---|---|
| 1 | Main wide | Elevated centre-court camera following the general action. |
| 2 | Main tight | Elevated camera following the player in possession. |
| 3 | Left baseline | Low-angle camera covering attacks towards the left basket. |
| 4 | Right baseline | Low-angle camera covering attacks towards the right basket. |
| 5 | Overhead | Fixed tactical view of the entire court. |
| 6 | Backboard | Fixed wide-angle camera behind or above a basket. |
| 7 | Player isolation | Tracks a selected player independently of possession. |
| 8 | Elevated corner | Alternative wide coverage of the action. |

Make camera configurations data-driven so additional cameras can be introduced without modifying application code.

### Camera behaviour

The camera controllers should emulate human broadcast camera operators.

A mechanically perfect camera that keeps the basketball precisely centred at all times would produce poor training material.

Implement the following configurable characteristics.

- Reaction delay.
- Maximum pan and tilt velocity.
- Maximum angular acceleration.
- Zoom speed.
- Tracking smoothness.
- Framing dead zones.
- Subject lead and anticipation.
- Minimum and maximum field of view.
- Subject acquisition and reacquisition.
- Occasional tracking errors.
- Post-event hold duration.
- Operator skill level.

Allow camera operators to follow different subjects even when observing the same play.

For example, after a successful basket, each camera might respond differently.

- The main wide camera follows the transition into the next possession.
- The tight camera briefly holds on the scoring player.
- The baseline camera follows the ball through the basket.
- The isolation camera continues following its assigned player.

The purpose is to create genuine editorial decisions for a vision switcher or replay operator.

Provide an optional idealised tracking mode for technical testing.

## Rendering architecture

Render each camera into an independent offscreen GPU texture.

Avoid rendering a combined multiview image and subsequently cropping individual camera feeds.

Share geometry, materials, assets, animation state and other resources wherever practical. Investigate sharing appropriate lighting and shadow calculations between camera views.

### Initial engineering targets

- Four simultaneous cameras.
- 1920 × 1080 resolution.
- 50 progressive frames per second.
- Configurable resolution and frame rate.
- Expansion to eight or more simultaneous cameras.

Benchmark before making performance guarantees.

Consider the following raw memory bandwidth requirements for eight 1080p60 feeds.

| Format | Per camera | Eight cameras |
|---|---:|---:|
| RGBA8 | 498 MB/s | 3.98 GB/s |
| RGB8 | 373 MB/s | 2.99 GB/s |
| Packed YUV 4:2:2 10-bit | 311 MB/s | 2.49 GB/s |
| NV12 | 187 MB/s | 1.49 GB/s |

Minimise unnecessary memory copies, GPU synchronisation points and CPU readback.

Investigate the following techniques.

- GPU-side colour conversion.
- Asynchronous texture readback.
- Multiple staging buffers.
- Pipelined frame processing.
- GPU texture sharing.
- External memory interoperability.
- Independent output backpressure handling.

Retain GPU-resident frames wherever practical.

## Video output interface

**The final video output formats and transport mechanisms will be specified separately.**

Do not commit the architecture to a particular codec, network protocol, pixel format or delivery mechanism.

Design a clean output abstraction capable of exposing rendered frames and associated metadata.

Conceptually, each frame should provide the following metadata.

```rust
struct FrameMetadata {
    camera_id: u32,
    frame_index: u64,
    presentation_timestamp: i64,
    simulation_timestamp: i64,
    time_base: Rational,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
}
```

The frame payload should support GPU-resident resources and, where required, CPU-accessible memory.

Define resource ownership, synchronisation and lifetime semantics explicitly.

A temporary preview or diagnostic output is sufficient for initial development. Avoid coupling simulation advancement to the completion of any individual output consumer.

## Diagnostics and ground truth

Provide optional per-camera debugging overlays containing the following details.

- Camera identifier.
- Frame number.
- Presentation timestamp.
- Original tracking frame index.
- Simulation time.
- Game clock.
- Shot clock.
- Period.
- Current tracking subject.
- Rendering performance.

Support machine-readable event metadata associated with the generated footage.

Where available, include the following information.

- Shot attempts.
- Successful baskets.
- Possession changes.
- Turnovers.
- Relevant player identifiers.
- Original event timestamps.
- Corresponding output frame indices.

Distinguish recorded events from inferred events.

This will allow downstream software to automatically validate replay accuracy, synchronisation, seeking behaviour and frame preservation against known events.

Instrument CPU frame time, GPU frame time, per-camera rendering cost, memory consumption, dropped frames and output queue depth.

## Offline rendering

Support the possibility of generating entire matches offline at arbitrary rendering speeds.

The same simulation and camera controllers should be usable for real-time rendering and offline generation.

Offline rendering will allow the following uses.

- Higher visual fidelity.
- Repeatable performance tests.
- Generation of large libraries of training footage.
- Testing without requiring a rendering GPU during playback.
- Generation of high-frame-rate sources for slow-motion replay.

Remember that rendering at 120 or 240 fps from 25 Hz tracking data produces interpolated motion. It does not recover genuine high-frequency observations.

## Suggested implementation milestones

### Phase 1 — Working simulation

- Download and inspect a SkillCorner match.
- Implement the tracking data importer.
- Render a correctly scaled basketball court.
- Represent players with simple coloured geometry.
- Render the tracked basketball.
- Implement deterministic playback and interpolation.
- Add a fixed overhead camera.
- Add SkillCorner attribution.

### Phase 2 — Multiple camera sources

- Add four independent cameras.
- Implement render-to-texture.
- Implement wide and tight tracking controllers.
- Support synchronised camera timestamps.
- Provide a development multiview preview.
- Demonstrate frame-accurate seeking and looping.

### Phase 3 — Broadcast realism

- Introduce animated player models.
- Implement realistic camera operator behaviour.
- Improve lighting and court appearance.
- Add additional camera positions.
- Incorporate event-aware camera decisions.

### Phase 4 — Performance and integration

- Implement the separately specified video output requirements.
- Benchmark simultaneous rendering performance.
- Optimise GPU resource utilisation and memory transfers.
- Validate frame synchronisation.
- Implement offline rendering.
- Add automated regression tests.

## Initial acceptance criteria

A successful initial implementation should be able to load a real basketball match, select a continuous passage of play and generate four synchronised, independently framed camera views of that passage.

It should be possible to restart the passage and reproduce the same player movements and camera framing, seek to a specific frame, and observe the same basketball action from every camera.

The generated footage must include SkillCorner attribution.

**The central engineering goal is to create a reusable, deterministic, multi-camera sports video source generator that behaves sufficiently like a real broadcast environment to exercise professional live production software.**
