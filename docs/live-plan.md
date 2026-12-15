# Local live replay MVP

Build and commit in runnable slices on `feature/live-replay`. Keep the existing offline creator and player available. One session uses one recording ID and two independent local MXL flows (camera and program).

1. **Media path:** build the upstream MXL library, publish a paced synthetic camera, support finite and interruptible runs, and read back the flow. Use a separate program monitor with a visible treatment.
2. **Storage:** run a loopback, disk-backed S3-style object endpoint. Two independent MXL consumers write immutable archive and seekable proxy chunks. Publish each rendition's high-water mark only after its chunk is readable. Drain the final partial chunk on camera stop.
3. **Playout:** fetch archive frames off the output thread. Cue, take and hold over TCP. Report buffered source frames and published position separately. Keep preview seeks independent of program.
4. **Operator:** connect GPUI to the growing proxy timeline and TCP controls. Display cue readiness and output position. Retain offline playback.
5. **Acceptance:** capture through both consumers, seek across a chunk boundary during capture, check actual MXL output against the archive, stop the camera, verify tail frames and replay after stop. Document launch, teardown and local limitations.

Scope: one machine, one operator, video only. No AWS resources or credentials required. Hardware fabrics and production storage authentication are separate validation steps.
