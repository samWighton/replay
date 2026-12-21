# DMF replay

We enable a Dynamic Media Facility to use previously captured media in live production, whether captured milliseconds or years ago.

## Language

**Dynamic Media Facility (DMF)**:
A broadcast facility where software media functions are assembled into production workflows on shared infrastructure.

**Previously captured media**:
Media already recorded, including the recorded portion of an event still in progress.

**Essence**:
An individual component of media content, such as video, audio or timed data.

**Source**:
A UUID-identified piece of time-based content, independent of encoding and quality.

**Flow**:
A UUID-identified expression of a Source with a specific data format and timing.

**Grain**:
A timed unit of a Flow, such as a video frame or a group of audio samples.

**Editorial decision**:
A choice of which Source to present and when.

**Storage subscription**:
A standing request, which a consumer can revise or cancel, describing when each Grain of a Flow should be resident at the consumer.

**Residency window**:
The interval from the earliest time a consumer accepts a Grain until the consumer no longer needs to retain it.

**Delivery deadline**:
An optional time by which an encoded Grain must be available in the consumer's buffer.

**Sparse availability**:
A Flow may have gaps, and its Grains may become available out of chronological order.

**Source time**:
An unambiguous position on the captured media's timeline, even across timestamp wraparound.

**Time range**:
An interval on a media timeline, independent of how its endpoints are encoded.

**Presentation time**:
The instant on the live production clock when a selected moment is due to play.

**Missed frame**:
A scheduled video frame unavailable at its presentation time.

**Programme output**:
The continuous Flow produced by the processing layer according to the presentation schedule.

**Local media store**:
The storage engine's NVMe-backed store for media available on the production system.

**Rolling retention**:
The oldest eligible footage is removed first when age or capacity limits are reached.

**Temporary test footage**:
Generated media belonging to a test run, removed on graceful shutdown or reclaimed at the next startup after an interruption.

**Cloud archive**:
An optional blob store for media held remotely.

**Ingest**:
The process of making captured media available for production, whether recorded locally or uploaded independently.

## Relationships

- Video, audio and data **essences** are stored and addressed independently and synchronised through a shared time reference. Metadata can group related **Sources** without requiring joint storage or transport.
- Each **Flow** expresses exactly one **Source**. A **Source** can have multiple **Flows**, such as production video and a lower-resolution proxy.
- A **Flow** consists of a sequence of **Grains**.
- A **Flow** UUID and a **time range** identify the portion of media a consumer requests.
- A **storage subscription** remains in effect across gaps so newly available media can be delivered without another request.
- A **storage subscription** can express **residency windows** and optional **delivery deadlines** as functions of **source time**, allowing variable-rate playback and scrubbing.
- The consumer sets the **delivery deadline** early enough to decode and process the **Grain** before **presentation time**.
- The storage engine supplies requested **Grains**. The processing layer owns the presentation schedule and produces the **programme output**.
- Independent playback subscriptions can select different positions in the same recorded **Source** simultaneously.
- Processing may run ahead of **presentation time** when dependencies and resources permit. The **programme output** follows the live production clock.
- A **missed frame** is reported and replaced with black without shifting subsequent **presentation times**. Scheduled black between clips is not a miss.
- Missing a **delivery deadline** does not end the **residency window**. Delivery remains requested until expiry unless the consumer revises or cancels the request.
- Overlapping **residency windows** for the same **Grain** at one consumer share a single delivery. The consumer retains it until the last overlapping requirement ends.
- A subscription update is accepted or rejected as a whole. Rejection leaves the previous requirements active and gives the consumer a reason.
- Acceptance commits the storage engine to attempting delivery, not to meeting every **delivery deadline**.
- Newly eligible **Grains** are backfilled like any other gap in delivery.
- **Storage subscriptions** and delivery state end with the connection. A reconnecting consumer must re-establish its requirements.
- A **Flow** ID and timestamp identify immutable **Grain** content. Deleting a Grain does not free that address for different content.
- An **editorial decision** selects a **Source**. The UI and processing layer can each subscribe to a different **Flow** of that **Source**.
- Archive playback, delayed switching and slow-motion replay all map a media identity and **source time** to a **presentation time**.
- The **local media store** can operate independently of the **cloud archive**.
- During **ingest**, remote cameras may upload directly to the **cloud archive**. The storage engine can discover newly available media without having written it.
- Under **rolling retention**, an active playback subscription protects the footage it requires until the corresponding **residency window** expires.
- A **hold** protects already recorded Grains against rolling eviction until an exclusive expiry tick. It does not request delivery. Releasing a hold does not cancel a playback subscription or any other hold.

## Example dialogue

> **Developer:** Does a camera angle recorded five seconds ago count as previously captured media?
> **Director:** Yes, even while the camera is still recording.
