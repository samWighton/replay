DMF replay

The purpose of this project is to explore techniques for bringing
non-live essences into a DMF based studio.

We will create:
- A user interface
- A storage engine
- An MXL based processing layer

To make testing easier, we will also create:
- Virtual cameras
- Local blob storage
- Program viewer

Any part of this system that is playing back media will need that media
provided by the storage engine. So we need a protocol to communicate to
the storage engine what footage _will_ be needed and when. e.g. the UI
might want from the storage engine 10 seconds of buffer filled and every
chunk as soon as it becomes available - no further requests should be
needed. e.g.2 the processing layer might know a cut is coming up, so it
will communicate the entry point (and the relevant essence) to the 
storage engine well ahead of time.

Footage (and edits) could be 
- live
- live + a fixed delay (eg 20 seconds)
  - Switching and edits can take place within that delay
- replay
  - Similar to the above but allowing for different playback rate and
    changes in offset
- archive
  - Footage from some time ago, typically not related to the current
    broadcast

Ideally we produce a generalised solution that would allow all of the
above through a common interface.

## Subscriptions

A client can add, change or remove a subscription to an essence. It describes
the buffer it wants to maintain as a range in source time, `[start(t), end(t))`,
where `t` is the current reference time. For example, `[t - 10s, t)` requests
the last ten seconds of a live feed. The playback position stays local.

The storage engine backfills the buffer as quickly as possible. If a live
chunk arrives late, the engine sends it as soon as it becomes available,
provided it's still wanted. The client doesn't need to ask again.

The client retains footage while any subscription needs it. The server
tracks what it has sent or has in flight for each client and flow, so
overlapping subscriptions and small changes don't cause duplicate delivery.

## Ideas to explore

We could treat a sequence of edits like they are an essence. This could
allow for replay of a previous production from the original footage and
cuts. The edits could be modified during this replay.

A user interface might be getting lower bit-rate video footage from the
storage engine. When a cut is made, the processing layer then also will
need to (potentially) change the subscriptions.

The above raises an interesting one. when communicating a subscription,
we need to be able to describe something that 'will be needed in the
future'
