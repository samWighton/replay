# Eight cameras: where to put the machines

23 December 2026 · local measurements, architecture and public prices

**Start with the pictures at the venue.** Keep capture, NVMe, proxy generation
and the programme render together if possible. Send the desk small pictures and
timestamped decisions. For a cloud production, put that same group close to the
contribution decoders. Neither design needs RDMA to the desk. A second site
should have its own inputs, not depend on remotely reading the first site's RAM.

**The current limit is recording.** The live recorder supports two
angles. The [eight-camera volatile trial](#five-minutes-with-a-bounded-programme-return)
passed five minutes of local MXL, grading and confidence monitoring at
30 s delay using regenerated HQ pictures. The [separate disk test](#local-eight-input-storage-screen)
failed mixed capture and replay reads on the single client NVMe.
No hourly price below is an accepted eight-camera production configuration.
For the next purchase decision compare [drive endurance](#screen-the-drives-before-buying-a-recorder)
and [Sydney costs at equal output load](#compare-the-same-output-load).

## What has actually been demonstrated?

| Evidence | What to take from it |
|---|---|
| [EBU / NVIDIA, IBC 2026](https://tech.ebu.ch/news/2026/the-dmf-showcase-with-nvidia-at-ibc) | Three on-premises nodes, Holoscan for Media and containerised functions from five vendors exchanging MXL Flows. The EBU also reports a cloud demonstration on the AWS stand. This establishes interoperability, not a minimum server specification. |
| [AWS, NAB 2026](https://aws.amazon.com/fr/blogs/france/nab-show-2026-lia-agentique-accelere-la-transformation-de-lindustrie-media-entertainment/) | Three EC2 G6 instances, shared memory inside each, EFA/RDMA between them. Do not infer that the upstream 1.0 SDK alone contained the later 1.1 Fabrics API. |
| [Matrox ORIGIN on AWS](https://aws.amazon.com/blogs/media/asynchronous-media-processing-on-aws-achieving-broadcast-quality-at-scale/) | Vendor reports scaling a mixer from 10 to over 110 1080p50 inputs by adding nodes to EKS. CPU I/O and GPU effects services, frame-specific control tracks and a distributed media fabric. Useful asynchronous precedent; **not** evidence of 110 upstream MXL inputs or NVMe replay. |
| [TVU / AWS](https://aws.amazon.com/blogs/media/mxl-is-the-foundation-heres-what-it-takes-to-build-the-house/) | MediaMesh addresses remote contribution outside the local exchange. Treat WAN transport as a separate product/function with its own delay and loss budget. |

The [MXL Fabrics guide](https://dmf-mxl.github.io/mxl/latest/FabricsGettingStarted/)
shows libfabric providers including TCP, verbs and EFA. A TCP example is not
proof of deterministic high-bandwidth transfer. RoCE needs NIC, switching and
QoS engineering. [EFA traffic cannot cross AZs or VPCs](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/efa.html).
Multi-AZ orchestration does not change that. Replay currently uses a
[pinned local SDK](../mxl/native/CMakeLists.txt), not a deployed fabric.

## Local eight-input storage screen

`disk_window` tests one candidate storage path separately from the
volatile MXL and processing trials. It uses the recorder's `Store`,
`Ring` and eight independent `Residency` instances. Use an existing
recording directory on the device being tested. Each invocation
preallocates an anonymous 2,831,155,200-byte direct-I/O ring and
enforces the 20 GB free-space reserve before, during and after the run.
At full rate **100 turns write 4.42 GB** even though each angle wraps
at 64 slots. Nothing is retained after exit.

```sh
cargo build --release --locked -p replay-app --example disk_window
target/release/examples/disk_window recordings 100 6 4
```

Arguments are directory, 50–250 turns, read lead and write slots per
camera. Lead zero is a capture-only control. Four write slots leave
16 registered read buffers for a lead of 1–6 ticks. Five leave eight
for 1–4 ticks. The shared pool always fits 48 frames (265,420,800 B).
Every 20 ms, attempt eight full 5,529,600-byte writes. With reads
enabled, deliver two pictures from 12 ticks earlier, switching pairs
every 25 turns. The two read windows share physical read buffers in
earliest-source order. A busy buffer stays owned until completion,
even after its delivery has expired.

The registered buffers are prefilled. Each write stamps the source,
camera and block number into every 4 KiB block. Every delivered read
checks all 1,350 stamps. This excludes the cost of copying real inbound
media, encoding proxies and grading. It checks block identity rather
than every payload byte. Times include userspace queueing and
completion service, not just device latency. `submit_us` is the time
from the scheduled boundary through submission, not write completion.
The report distinguishes admission gaps, absent deliveries and reads
observed complete only after the boundary. Any of those, or a submission
pass reaching 20 ms, fails the screen. The last write burst drains
separately; compare `elapsed_us`, `drain_us` and the number of pending
writes before each burst when interpreting a short pass.

`timely` excludes late reads from `verified`. For absent deliveries,
`miss_states` follows `misses` in order. `capture_gap` requires a
matching rejected capture. `writing` means the write had not completed,
`not_dispatched` means the picture was on disk but no read had started,
and `reading` means the read was still outstanding. These describe
state at the delivery check, not device-level causes. On drain the
completed read count must equal verified deliveries plus those still
reading at their check.

On the WDS500G3X0C with Btrfs NOCOW, the first 100-turn screen at
six ticks of read lead and four writes per camera lost 16/800 captures.
All seven missing reads out of 176 were of those absent pictures.
The other 169 reads passed. The worst submission pass was just
0.483 ms but write completion p95 was 78.482 ms and maximum 91.590 ms.
Read p95 was 8.810 ms and maximum 11.984 ms. The first two failures
were G and H at source 56, **before** the first wrap. A clean
volatile programme rehearsal does not qualify this drive for recording.

Three subsequent 100-turn screens ran in this order. The capture-only
control has no read demand. Both mixed runs used three ticks of lead.

| Writes per angle | Captures | Reads on time | Write p95 / peak (ms) | Read p95 / peak (ms) | Final drain (ms) |
|---|---:|---:|---:|---:|---:|
| 5, capture only | 800/800 | — | 18.428 / 20.937 | — | 20.524 |
| 4, mixed | 782/800 | 170/176 | 80.671 / 91.443 | 10.077 / 14.550 | 56.871 |
| 5, mixed | 463/800 | 48/176 | 292.111 / 360.264 | 123.079 / 130.248 | 243.794 |

All six absent deliveries in the first mixed run matched capture gaps.
In the second, **59 of 128 absent deliveries** were for admitted
captures. Only 68 reads completed, 20 too late to use. Before burst
75 the three runs had 1, 22 and 39 writes pending respectively. Even
the worst submission pass stayed below 0.76 ms. The third run had no
evictions. The drive's state was not reset between trials, so the
deeper queue alone cannot be blamed. Neither depth passed mixed I/O;
do not tune away capture gaps by counting reads only when submitted.

The [WD_BLACK SN750 product brief, p. 2](https://products.wdc.com/library/SpecSheet/ENG/02-05-WW-04-00054.pdf)
lists the 500 GB model at up to 2,600 MB/s sequential write (one
thread, queue depth 32) and 300 TBW. Eight inputs alone need 85.1%
of that peak before reads or filesystem overhead. At 7.962624 TB/h
the nominal endurance allowance equals just 37.7 hours of capture
from new. This compares host byte counts with a client-workload
rating, not a prediction of failure time. Shorten the ring to save
space, not wear. For a venue running 200 three-hour events a year
for five years, allow **23.89 PB of host writes per recording path**
before rehearsals. Four balanced two-camera drives would each see
5.97 PB. Check both aggregate endurance and worst-case read placement:
one drive may serve both selected cameras while recording its pair.

### Screen the drives before buying a recorder

With fixed two-camera placement, a drive writes **11.0592 MB every
20 ms**. The hot drive must also read 11.0592 MB per turn if both
replay angles are on it. Test that **552.96 MB/s in each direction**
at once, after the drive has warmed up, with the actual ring layout.
Rotating the read pair spreads the average load but can hide a long
hold on a single pair. Include a fixed-pair run, then alternate pairs
at cuts and check the first picture after each change. Use the same
capture and read deadlines; draining the queue after a cut cannot
rescue a missed frame.

For the event schedule above, one three-hour show writes **5.972 TB
per drive**. Divide the five-year host writes per drive by rated
decimal capacity and 1,825 days to screen drive writes per day (DWPD):

| Capacity per drive | Average DWPD required | Full-drive writes per three-hour event |
| --- | ---: | ---: |
| 1.92 TB | 1.70 | 3.11 |
| 3.84 TB | 0.85 | 1.56 |
| 7.68 TB | 0.43 | 0.78 |

For example, 3.84 TB at 1 DWPD over five years gives 7.008 PB,
only about 17% above that schedule. Adding 20% more recorded hours
would exceed it. Verify the vendor's TBW, workload and warranty terms.
For a continuously armed recorder this event schedule is invalid:
each pair writes 47.776 TB per day even when nobody saves a replay.

### What would qualify an eight-camera recorder?

For a three-hour event at 50 Hz, require **540,000 source turns and
4,320,000 captured pictures** from live Flows. With the same two reads
starting on turn twelve, expect 1,079,976 deliveries. Every selection
must resolve to the original Flow and Grain on recorded media, including
the oldest permitted protected picture after wrap. Reproducing the
pixels from a second generator does not exercise retention.

Run first with the two reads on the busiest drive, then with rotation,
real protection churn and live changes at both 10 s and 30 s delay.
Check every enabled camera set, independent Programme receiver, return
and cut against a separate decision log. Preserve missing, refused,
late, black and skipped outcomes individually. Report consecutive
failures and the first picture after each change, not just throughput.
Include cold startup, handoffs and output drain. Time the actual desk
receiver separately from the local JPEG deadline. Use a dedicated
test rig: just one such capture writes 23.89 TB before any repeats.

A five-minute run is only 1/36 of this input duration. Even a perfect
result cannot distinguish an occasional shared scheduling stall from
a stable system. The seven lanes share resources; counting them as
seven independent trials would overstate the evidence.

## Scale by reducing crossings

* One tightly packed v210 camera is 5,529,600 B × 50 = 276.48 MB/s.
  Eight write **2.21184 GB/s**, or 17.69472 Gbit/s before overhead. Reading
  two independent outputs adds 552.96 MB/s; reading all eight continuously
  instead adds another 2.21184 GB/s. Count physical reads, not UI tiles.
* 10/20/30 seconds of eight-camera history cost 22.12/44.24/66.36 GB.
  A proposed 1,800 slots **per camera** costs 79.63 GB and buys 36 seconds,
  **not** a match archive. At 30 seconds, only 296 slots per camera remain
  after four capture slots, before other reservations. The dual recorder
  [now admits](../docs/running.md) 3,600 total slots with an explicit byte
  cap, up from 1,800 total at `0dd94ff`. See the [two-camera trial](#thirty-second-delay-trial)
  below. An hour of eight-camera ingest writes 7.963 TB
  even when overwriting; price drive endurance separately from capacity.
* Eight × 12 registered buffers = 530,841,600 B, above the 256 MiB
  per-ring limit. Four independent two-camera pools fit individually;
  consider NUMA-local shards with a common clock and a single decision log.
  This needs new cross-shard admission and output routing. The current live
  application is **two cameras**. Local grouped residency is not a distributed
  transaction.
* Keep the proxy branch independent of HQ backlog. In a [mixed CPU
  experiment](frame-cost.md#eight-paced-proxies-competing-with-one-eager-hq-programme)
  the HQ rate stayed near 84 fps while the slowest of eight proxies reached
  148 ms with two JPEG lanes versus 17 ms with four. Cross a shard boundary
  with selected HQ plus a bounded next-angle preroll rather than all ISOs.
  At 2× catch-up even one selected angle can require 4.424 Gbit/s. Reserve
  both sides of a transition. Backfill and archive yield first. Compression
  is a separate transform producing another Flow, not an NVMe setting.
* For [redundancy](redundancy.md), duplicate contribution before the fault
  boundary. Run independent A/B ingest, retention and rendering with identical
  committed decisions, timebase and transform versions. Select by output tick
  and decision identity at the receiver. Use normal routed transport between
  sites. Budget for the slower path; reject an edit that cannot reach both
  before commitment in protected mode. Restarting a pod cannot recover lost
  local history. A shared camera, switch, clock error or bad edit can defeat
  both paths. This is a proposal.

## Thirty-second delay trial

**Capture failed the continuity requirement.** On 23 December 2026 a
Linux release recorder with two generated MXL inputs and two delayed
outputs reached tick 2,069 at 50 Hz. The local WDS500G3X0C NVMe used
Btrfs NOCOW, direct I/O, 3,600 slots, a 20 GB cap and a 20 GB reserve.
Minimum free headroom above reserve was 290.24 GB. The ring filled and
evicted 515 pictures. Of 4,138 capture attempts, 23 lacked a free write
buffer (10 A, 13 B). No input or disk-slot gaps were reported.

The last observed outputs at tick 2,068 both contained source tick 568.
The first three-frame hole on both cameras began at 609 and would reach
the delayed feeds at 2,109. Hence zero reported misses or late outputs
at the snapshot **does not establish clean playout**. Both buses decoded
100/100 sampled proxies during ring turnover (local exec bridge, median
12.75 ms, p95 16.50 ms request to decode). Those pictures predated the hole.

Four write buffers per camera cover only four 20 ms capture periods.
This run identifies exhaustion, not whether device latency, filesystem
work or delayed completion servicing caused it. Record completion tails
and check output after the holes reach playout before sizing a production
pool. More recording seconds alone cannot replace a dropped capture.

### Follow-up with completion telemetry

Two fresh rings, same host and four write buffers per camera. Times run
from driver tracking through observed completion, not device-only latency.

| Delay / slots per camera | Completed writes | Write p99 / max | Read max | Capture gaps |
|---|---:|---:|---:|---:|
| 10 s / 650 | 2,682 | 14.61 / 21.80 ms | 9.64 ms | 0 |
| 30 s / 1,800 | 4,526 | 19.97 / 205.50 ms | 11.08 ms | 14 |

The second session continued reading delayed pictures throughout a write
stall. All eight writes for sources 1863–1866 took 182–206 ms. Both
cameras lost `[1867,1874)`. The monitor identified that exact upcoming gap
on both feeds at tick 2270. The session ended before its delayed output
tick 3367. Rehearsing the [exported window](../docs/delayed-production.md#rehearse-uneven-hq-delivery)
starting at 1800 with a graded cut at frame 70 missed seven handoffs at
both 10 and 30 seconds. **Those misses are simulated.** Neither changing
camera nor adding render lead could retrieve these pictures.

The trials differ in duration, working set and desk activity. They do not
isolate delay as the cause. Testing only the p99 against a 20 ms period
would have missed the write backlog.

### Write-pool sizing

`REPLAY_WRITE_BUFFERS` selects 4–12 fixed write buffers per Flow at
startup. Read capacity stays at eight. A deterministic regression in
`app/tests/delay.rs` withholds write completions for eleven capture
periods after ring turnover while reads continue, then completes writes
in reverse order. Four, eight and twelve buffers lose seven, three and
zero pictures per camera respectively. This exercises the scheduler and
storage state machine, not SSD performance.

At twelve writes the dual pool is 221,184,000 bytes. Even two such
camera pairs exceed the current 256 MiB per-ring cap when combined.
With eight cameras budget 884,736,000 bytes for four such pools, plus
MXL histories, processing buffers and other locked memory.

A 30-second delay run with twelve writes recorded all 4,538 attempts.
Its longest write was only 28.87 ms, so **it did not reproduce the earlier
write stall**. Nine outputs instead missed waiting for reads (26.06–37.18
ms to observed completion). The clock still published their substitutions
in time. One read for source 559 was queued only about 22 ms before the
miss at tick 2059 despite a nominal two-tick feed window. The media loop
had already spent much of the first period publishing and capturing.
These independent failures need independent budgets.

### Feed read window

`REPLAY_FEED_TICKS=2…6` gives each extra tick its own registered buffer.
In a deterministic two-tick read interruption after ring turnover, the
two-tick window missed three consecutive pictures; windows of three and
six missed none. The same schedules retain three slots per insert bus.
The Linux `delayed` acceptance test with twelve writes and six feed ticks
verified 200 MXL output pictures with edits, no misses, no late commits
and no capture gaps. That was a **12-tick delay** and an 80-slot ring
to leave room for identical holds and inserts, not a 30-second soak.

The next 30-second delay trial used 12 writes and six feed ticks with
1,800 disk slots per camera. Over 2,267 clock ticks, the retained log
showed 3,000 startup black publications, 1,534 pictures presented and no
capture gaps, misses, late outputs or telemetry drops. All 1,534 reads
for those presentations were dispatched five tick numbers before their
due tick. The longest read took 34.778 ms. Of 4,534 writes, 4,533 had
observed completions (maximum 80.046 ms); the final B write at 2266 was
unconfirmed at shutdown. The loopback desk decoded 100/100 pairs with
12.865 ms median and 16.547 ms p95 request-to-decode.

This is a short clean output interval, about 15 seconds after startup.
It did not exercise the earlier 205 ms write tail. Use `events SESSION
--summary` to locate individual camera tails: in the earlier 12/2 trial
the longest read on **each** camera was a discarded read of source 559.
Looking only at `ready` would have excluded both.

To check the new `prior_poll_us` evidence, deliberately suspended only
the test recorder eight times for about 46 ms each. With 80 total slots,
12 write buffers, six feed ticks and 12 ticks of delay, 10 of 21 long
transfers had more than 40 ms between the previous poll start and the
completion callback. One write took 70.656 ms but was only 8.221 ms old
at the previous poll. All 196 synthetic captures recorded, yet 29 outputs
were late. This demonstrates a service interruption signature, not the
cause of the earlier 205 ms write. Check both the completion age
and the polling interval before attributing a stall to storage.

## Sydney cost screen (USD per running hour)

Use a rolling store, inputs already inside the cluster, local NVMe, x86 Linux,
shared tenancy, no reservations or Spot. For **raw** ingress screen for at
least 25 Gbit/s non-burst advertised networking (not an Internet guarantee).
For **compressed** ingress assume eight 50 Mbit/s feeds decoded locally.
No instance below has proven the required sustained mixed I/O or codec budget.

| Example | NVMe | Advertised network | USD/h | EC2 SKU |
|---|---:|---:|---:|---|
| c6id.4xlarge, speculative compressed-input floor | 950 GB | up to 12.5 Gb/s | 1.05840 | JS4QCG2PPKZ8V4UF |
| m6idn.8xlarge, single-host raw network candidate | 1,900 GB | 50 Gb/s | 3.21984 | TTSNN8A6SH8C2ZQC |
| i4i.8xlarge, reject for raw headroom | 2 × 3,750 GB | 18.75 Gb/s | 3.291 | WN5TS7ADANDRRFTT |
| i4i.12xlarge, three-drive candidate | 3 × 3,750 GB | 28.125 Gb/s | 4.937 | ARNUK37K8MYTG33D |

These are candidate prices, **not a proven minimum**. The cheap single-drive
case may fail on writes alone. Verify sustained write plus replay, CPU/GPU
decode, NIC per-flow limits and host availability before selection. Multiple
drives require explicit placement. Do not treat instance storage as durable.

Example: one 20 Mbit/s programme and two 2 Mbit/s returns to one Internet
destination = 10.8 decimal GB/h (~10.06 GiB/h). Budget $1.23/h using decimal
GB at $0.114/GB, ignoring free allowances, headers and retries. Thus the
three-drive case is **~$6.17/h** or **~$12.34/h** for two independent
machines each sending all three outputs. Each extra 4 Mbit/s desk adds
~$0.21/h. A raw v210 programme alone would be ~$113/h by the same convention.
Add contribution, boot volumes, startup time, software, processing accelerators,
cross-zone traffic, archive, receiver, connectivity, support and tax separately.
Compare on-prem as `(purchase − resale + lifetime maintenance) / productive
hours + kW × electricity tariff + wear + connectivity`; e.g. $12k net over
6,000 hours plus 0.6 kW at $0.25/kWh gives $2.15/h before wear and links,
versus $12.15/h at only 1,000 hours. Illustrative inputs, not a hardware quote.

Price provenance: [EC2 Sydney CSV](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonEC2/current/ap-southeast-2/index.csv)
version `20261222214950`, `TermType=OnDemand`, `APS2-BoxUsage:<type>`,
`RunInstances`, no preinstalled software, `Hrs`. Filter the term column
explicitly: reserved rows can also contain the word OnDemand.
[Transfer CSV](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AWSDataTransfer/current/index.csv)
16 Dec 2026, `KRXM4TG87VW2NPHA`, Sydney outbound first paid 10 TB/month.
Current links roll forward.

### What if only a rolling history is needed?

For a short, disposable window, compare an explicitly **volatile RAM**
store with NVMe. The current recorder requires direct I/O; this would
be another backend, not a `tmpfs` configuration. Eight 1080p50 rings
with 1,800 slots each occupy 74.16 GiB. At 30 seconds' delay, allowing
12 capture slots and **another ten seconds per angle** for disjoint
protected moments needs 2,012 slots per angle, 82.89 GiB total. This
exceeds today's per-camera slot limit. A 128 GiB host would have about
45 GiB left for MXL, decoders, private renders, registered buffers,
processes and the OS. Prefault and keep the history resident; fail
admission rather than rely on swap. One host loss erases its history.
Any archive requires an independent path.

The same Sydney CSV, filtering Intel/AMD Linux, ≥128 GiB and ≥16 vCPUs,
gives these **compute screens**, not a quote for a working recorder.
With eight compressed contributions, decoding and grading on 16 vCPUs
in particular may be unrealistic. A vCPU is not necessarily a core.

| Volatile candidate | vCPUs | Network | USD/h compute | With 24 Mbit/s out | With 73.73 Mbit/s out | SKU |
|---|---:|---:|---:|---:|---:|---|
| r6a.4xlarge | 16 | up to 12.5 Gb/s | 1.0872 | 2.32 | 4.87 | AXKTCZVS28CWWPM7 |
| m6a.8xlarge | 32 | 12.5 Gb/s | 1.728 | 2.96 | 5.51 | DGK8ZCF89ZCRBT8V |
| m6in.8xlarge | 32 | 50 Gb/s | 2.808 | 4.04 | 6.59 | 5RC4S2D2B8PYM6YV |

Only the last passes the raw network screen. Its saving against
`m6idn.8xlarge` is just $0.412/h. The bigger variable can be **where
the desk pictures go**. Adding one copy of the [eight-angle rehearsal
JPEG payload](frame-cost.md) at 49.73 Mbit/s to the 24 Mbit/s example
adds $2.55/h in Internet egress. On `i4i.12xlarge` that makes **$8.72/h**
single or **$17.44/h** if two independent paths both transmit everything.
That excludes protocol overhead and assumes those returns are separate
from the eight camera tiles. This is not a measured eight-camera WAN
session. A separate [short-GOP payload study](proxy-rate.md) estimates
$0.32/h for eight additional AVC tiles at CRF 23, at the cost of
inter-picture dependencies and new codec work. The [separate decoder
experiment](proxy-rate.md#separate-decoders-behind-a-shared-rate-limit)
missed 150/1,500 warm sets with simultaneous refresh on a simulated
25 Mbit/s link, and none with staggered refresh at essentially the same
rate. The initial join exceeded 20 ms even on 50 Mbit/s. Fan out once at the
destination when desks share a site, or
send only selected tiles. Keep full-rate programme/preview monitoring
independent of background multiview cadence.

If a separate Programme JPEG is also needed, the five-minute
[confidence trial](#independent-programme-confidence-return) produced
49.888 Mbit/s for cameras and 6.258 Mbit/s for Programme during their
respective active periods. With the same 24 Mbit/s contribution this is
80.146 Mbit/s steady payload. At $0.114/GB decimal, that is $4.11/h
egress, **$9.05/h** including one `i4i.12xlarge` or **$18.10/h** for
two independently transmitting paths. The additional Programme JPEG
alone costs $0.32/h per copy. Don't count it twice if already in the
24 Mbit/s. These are sizing examples, not a production minimum: the
original immediate-read trial missed one return deadline. Later
[bounded checks](#five-minute-confirmation-after-pairing-v210-loads)
improved local results. Neither establishes a WAN SLA. Use the
[dedicated return screen](proxy-rate.md#what-would-a-dedicated-programme-confidence-path-need)
to distinguish average payload cost from the link capacity needed
to finish a late picture.

### Compare the same output load

Hold egress at 80.146 Mbit/s for each independent path. At 200 events
of three hours per year, this is 21.64 decimal TB per path per year,
about 1.80 TB/month if evenly distributed. Use the same first-tier
assumptions as above, with other account traffic excluded.

| Sydney candidate | Single USD/h | Both paths USD/h | Single, 600 h/year |
| --- | ---: | ---: | ---: |
| m6in.8xlarge, hypothetical RAM history | 6.92 | 13.84 | $4,152 |
| m6idn.8xlarge, 1,900 GB NVMe | 7.33 | 14.66 | $4,399 |
| i4i.12xlarge, three NVMe | 9.05 | 18.10 | $5,429 |

Annual figures use unrounded rates, with instances running only for
the programme. This understates paid time for warmup and rehearsal.
For a venue comparison at the same 600 h/year, a $12k net purchase
spread over five years and 0.6 kW at $0.25/kWh is **$4.15/h**.
Against the three-drive cloud example that leaves about **$2,939/year**
for drive replacement, site connectivity and other incremental venue
costs before reaching the same subtotal. Recompute with actual quotes
and include any extra cloud-side costs on the other side. Neither
the 1,900 GB candidate nor the proposed three-drive placement
has passed mixed recording. The latter would have to balance eight
inputs across three devices, not the four-pair layout above.

On three local disks, a 3/3/2 assignment puts 829.44 MB/s of writes
on each busier disk. Simply placing A–C, D–F and G–H together can add
552.96 MB/s of reads on one of those disks. With the rehearsal's fixed
A/B, C/D, E/F, G/H read pairs, round-robin A/D/G, B/E/H, C/F instead
puts each partner on a different disk. The busiest mixed disk then
sees at most 829.44 MB/s write plus 276.48 MB/s read. That bound fails
as soon as both requested angles share a disk, e.g. A and D. Test
that case as well; don't constrain editorial choices to pass a storage
benchmark. These are byte budgets, not measured EC2 service rates.

### Is copying eight inputs into RAM plausible?

`cargo run --release -p replay-app --example ram_window -- 4 500`
times a volatile byte-movement floor. Each 20 ms release copies eight
synthetic 5,529,600-byte inputs into independent 16-slot windows and
reads two pictures from 12 ticks ago. Both reads hit the same camera
pair, which changes every 25 releases. The working history is 707.79 MB,
not 30 seconds of media. Each turn copies 55.296 MB (2.765 GB/s at
50 Hz, excluding cache and memory-bus overhead). Stamps at both ends
check selected camera and tick. All 128 remaining slots are verified
after the timed phase. Input bodies are fixed per camera. This measures
no network, capture device, MXL, codec, disk or protection policy.

On the Ryzen 3700X, 500 paced turns each with one and four persistent
workers had zero 20 ms overruns. Median / p95 / maximum finish offset
including coordinator wake and barriers: **7.764 / 8.114 / 9.857 ms**
and **6.116 / 6.375 / 7.923 ms** respectively. Four shards did not
give four times the throughput. The slowest shard also owns both reads.

`ram_window 4 1500 --mxl 1` instead uses an isolated MXL domain with
eight full-size 50 Hz Flows. Four publisher threads write independently
of four capture threads. Each capture shard copies its two inputs into
the volatile windows one period after their source boundary. `--mxl`
accepts 1–3 ticks within a five-Grain history. The output reports
worst-shard finish per tick separately for publishers and capture;
`missing_masks` pairs a zero-based source index with missing camera bits.
Missed captures cannot be selected from a previous ring generation.
Late turns fail even if all pictures could be retrieved. The rotating
reads end in private buffers, not public programme outputs.

The four-shard 30-second run retrieved **12,000/12,000** full-size
Grains and checked 2,976 delayed reads (two per tick following a
12-tick warm-up). No publisher or capture pass reached
20 ms. Publisher p95 / maximum was 10.611 / 12.724 ms; capture was
11.712 / 13.983 ms. The windows overlap across different source ticks:
do not sum their p95 values. This demonstrates local synthetic transfer
with a 320 ms RAM ring per input, not an eight-camera recorder or
30 seconds of retained history.

One worker pair per camera (eight shards, 500 turns) also retrieved
everything, but p95 rose to 11.370 ms publishing and 12.159 ms capturing.
Keep four shards as the next local comparison point.

Adding `--paired` runs another worker per shard at the source boundary.
It derives 320×180 v210 from a separately regenerated copy of the same
stamped input pattern. It publishes the proxy with the matching Source,
parent Flow and index, then reads it back and compares all bytes. Reported
proxy finish includes that check. All eight must finish in 20 ms even
when capture lag is longer. This models parallel access to source pixels,
not the cost of splitting a single camera buffer. It includes neither JPEG
nor network delivery. The fixture is colour bars, not live motion.

`--hq-phase-us 3000` after `--paired` lets the proxy workers start
3 ms before the full-size memory transfers. Both the HQ publisher
and capture wake later within their respective periods. All reported
finish times and late tests still use the original boundaries. This
trades some HQ margin for less simultaneous memory traffic during
proxy generation. It does not add any history, retime a Grain or
postpone the next deadline.

With no phase adjustment, four paired shards over 1,500 ticks checked
12,000 proxy readbacks and 12,000 HQ captures with no gaps, mismatches
or late passes. Proxy / HQ publisher / HQ capture p95 was 13.407 /
13.252 / 14.264 ms; maxima 17.372 / **19.505** / 18.346 ms. The
slowest publisher left less than half a millisecond of margin.

With a 3 ms HQ phase over 500 ticks, proxy p95 fell to 9.267 ms.
At 4 ms over 1,500 ticks the proxy p95 was **7.160 ms** (maximum
13.511 ms). The cost was later HQ: publisher p95 14.817 ms, capture
p95 15.735 ms. Their maxima were 18.462 and 18.221 ms respectively.
All 12,000 pictures per branch and 2,976 delayed reads passed again.
Try this scheduling split before adding cores. The measured gain is
local; test actual producer jitter, proxy encoding, bus publication
and disk pressure before adopting a phase in a production chain.

### When should an independent bridge sample the current proxy?

```sh
cargo build --offline --locked --release -p replay-app --features native-jpeg --example ram_window
target/release/examples/ram_window 4 250 --mxl 1 --paired --hq-phase-us 4000 --desk-us 12000
```

`--desk-us` adds a separate reader thread per shard. At the requested
offset from the source boundary, each reader tries each local proxy once
at the original index, then JPEG-encodes every available picture using
the bridge implementation. The worker encodes its two pictures in series.
No retry, substitute, transport or GPU. `desk.missing_masks` records the
zero-based turn and absent camera bits (A = 1, H = 128). A partial set
can finish fast because it does less work. Require complete sets **and**
finish before the next boundary. Publication, verification, capture and
delayed reads still have to pass independently.

At four shards, HQ phase 4 ms, native libjpeg, 250 ticks per phase:

| Desk sample phase | Complete eight-angle sets | JPEG finish p95 / max |
| --- | ---: | ---: |
| 4 ms | 55 / 250 | 10.061 / 14.635 ms |
| 8 ms | 218 / 250 | 14.948 / 16.938 ms |
| 12 ms | 250 / 250 | 17.355 / 18.090 ms |
| 15 ms | 250 / 250 | 18.546 / 19.491 ms |

At 8 ms **all 54 individual misses were the second camera of a shard**.
Both cameras read exactly at their own turn; rotating order would change
who suffers, not the set deadline. The 4 ms request that worked for the
[precomputed two-input rehearsal](frame-cost.md) is too early here.

A separate 1,500-turn run at 12 ms delivered 12,000 JPEGs, 12,000
byte-checked MXL proxies, 12,000 stamped HQ captures and 2,976 private
reads. JPEG finish p95 / peak was 17.280 / 18.659 ms, HQ publisher
15.184 / 16.486 ms and capture 15.968 / 18.989 ms. These are independent
maxima from their respective boundaries. Proxy verification can finish
after a successful desk sample because verification follows publication.
The synthetic JPEGs totalled 52,079,424 bytes over 30 seconds; **do not**
use these colour bars for WAN sizing.

`--desk-us 4000:12000` instead wakes at 4 ms and gives the MXL reader
the time **remaining until 12 ms from the source boundary** to wait for
the exact Grain. Both inputs in a shard share the same cutoff. A ready
pair proceeds immediately. A late wake still samples nonblocking. This
is a wait budget, not a guarantee on when the OS schedules a reader,
and never extends the 20 ms JPEG finish deadline.

In separate 30-second runs, waiting from 4 to 12 ms rather than always
starting at 12 ms reduced p95 JPEG finish from **17.280 to 13.128 ms**.
All 1,500 sets passed both ways. With the wait, the slowest JPEG finish
was 17.230 ms but peak HQ capture rose to **19.547 ms**. Less than half
a millisecond of remaining capture margin argues for keeping proxy work
independently schedulable and testing under real contention. Neither run
qualifies this host for live production.

After [removing redundant overflow branches](frame-cost.md#proxy-follow-up)
in proxy scaling, the same 1,500-turn `4000:12000` test again passed
every input and read. Last checked MXL proxy p95 fell from 9.537 to
**3.521 ms**, last JPEG from 13.128 to **10.510 ms**. Peak HQ capture
was 18.873 ms. Immediate sampling at +4 ms still dropped pictures:
230/250 complete sets in a separate short test, versus 55/250 before.
The bounded wait still matters even when p95 looks good.

### Split a single source into both paths

With the faster scaler and reader waiting from 2 to 12 ms, the
independently generated `--paired` baseline still depends on when the HQ
copies compete for memory. Four shards, 500 turns per setting:

| HQ phase | Complete JPEG sets | Proxy verification p95 | Last JPEG p95 | HQ capture peak |
| ---: | ---: | ---: | ---: | ---: |
| 0 ms | 184 | 13.544 ms | 14.801 ms | 17.179 ms |
| 2 ms | 499 | 8.768 ms | 12.411 ms | 16.788 ms |
| 4 ms | 500 | 3.840 ms | 9.222 ms | 18.322 ms |

All HQ passes finished within the original period. Only the last
configuration passed the combined check. A JPEG percentile can include
partial sets.

```sh
target/release/examples/ram_window 4 1500 --mxl 1 --shared --hq-phase-us 4000 --desk-us 2000:12000
```

`--shared` replaces `--paired`. Each shard now stamps one bank of
source pictures at the source boundary and passes an immutable reference
to a separate scaler via a one-entry channel. The same memory feeds
the HQ publisher at the selected phase. Both paths use the original
absolute Grain index. Two fixed banks per shard total 88,473,600 bytes
across eight inputs. The publisher never waits for a free queue slot
or overwrites a borrowed bank: either failure stops the experiment.
The proxy worker checks the source identity stamps before scaling;
an independent reader checks the published v210 payload byte for byte.
This exercises shared ownership before local MXL publication. The
publisher still copies to MXL, and capture still copies out to private
RAM.

For 1,500 turns with shared bars, all 12,000 proxy and HQ pictures and
2,976 delayed reads passed. JPEG p95 / peak was 9.090 / 18.771 ms,
HQ capture 15.597 / 18.913 ms. The independently generated comparison
missed one H sample (1,499 complete sets), JPEG p95 9.976 ms and HQ
capture p95 15.639 ms. These isolated runs show that the shared
handoff fits this workload, not that it eliminates late pictures.

To substitute moving pictures, use `--shared-clips DIR` instead of
`--shared`. Supply `A.v210` through `H.v210`, each exactly eight packed
1080p pictures (44,236,800 bytes). The eight banks total 353,894,400
bytes. Each picture is stamped on its first and last word at release,
so this is still synthetic. Before claiming success the tool also
compares the interior bytes of the final 16-slot history for each
camera to the corresponding original bank.

With the eight scaled rehearsal angles used in the paced CLF trials,
all three 1,500-turn windows passed: 36,000 stamped HQ captures,
36,000 checked proxy pictures, 36,000 JPEG encodes and 8,928 private
reads. One 30-second window yielded 187,078,911 JPEG bytes, **49.89
Mbit/s** excluding framing. This is a 160 ms loop of upscaled archive
material, not a broadcast camera quality or bitrate forecast.

| HQ phase | Proxy verification p95 | JPEG finish p95 / peak | HQ capture p95 / peak |
| ---: | ---: | ---: | ---: |
| 4 ms | 5.913 ms | 10.968 / 15.420 ms | 15.753 / 19.577 ms |
| 3 ms | 5.947 ms | 10.935 / 14.862 ms | 14.560 / 17.542 ms |
| 4 ms repeat | 5.777 ms | 10.658 / 14.983 ms | 15.660 / 18.070 ms |

The extra millisecond of HQ time at 3 ms looks useful, but a second
3 ms trial missed camera F on turn 978. All 12,000 HQ captures and
2,976 delayed reads succeeded. Last proxy verification peaked at
14.830 ms, JPEG at 15.988 ms with only 1,499 complete sets. Retain the
4 ms comparison point and evaluate the proxy wait budget separately.

### Can the same host grade a selected picture every tick?

```sh
cargo build --release --offline --locked -p replay-app --features native-jpeg --example ram_window
target/release/examples/ram_window 4 1500 --mxl 1 --shared-clips "$dir" \
  --hq-phase-us 4000 --desk-us 2000:12000 --grade 5 cast.clf
```

This adds **one** private programme grade, not eight. Every 25 turns
the two rotating reads move to another pair. On the second visit
the other member supplies programme: **A C E G B D F H**, repeating
every 200 read turns. The first 12 turns warm the read window, so
the first shot lasts 13 frames. The selected picture goes to a
pool of 1–12 persistent whole-frame
workers. The capture shard swaps its independent read buffer for an
empty one, with twelve additional buffers total. A full pool drops the
grade, never delays capture for an available worker, and fails the run.
Late and missing grades use zero-based original source indices.

`replay-window-2` records the zero-based `grade.camera_cycle`, actual
`verified_by_camera` counts (including late grades), and the angle on
each retained slow job. The worker checks the expected angle and exact
graded bytes independently. For eight-frame clips this needs 64 full
reference pictures (353,894,400 bytes) before the timed experiment.
Earlier `replay-window-1` runs selected only A, C, E and G for grading
even though they read all eight angles. Their reference cost was half
as large. Use the matching schedule when comparing measurements.

### Can a processor borrow an immutable history picture?

In a 3,000-turn run with four shards, 29 of the slowest 32 capture
turns came from the shard doing both selected reads. But the worst
two came from **other** shards. The E/F capture at source 119 started
at +6.713 ms and finished at +32.469 ms, including 17.305 ms on E
alone. This motivates reducing read traffic, not attributing every
late capture to reads. In shorter 1,500-turn repeats at aligned HQ
phases of 3, 3.5 and 4 ms, the selected pair accounted for 30, 27 and
30 of the slowest 32 respectively. All three failed combined acceptance.

Add `--loan` immediately before `--programme` to give the worker an
immutable reference to the programme history picture. The other
angle still copies to independent storage. The test still checks both
stamps and verifies each graded picture against the serial reference.
At 50 successful loans per second this avoids 276,480,000 bytes/s of
frame copies (payload, not measured DRAM traffic). It does not avoid
MXL publication, capture or processor reads.

Both modes preallocate the same number of processor input buffers.
A loan reserves a unique spare **before** exposing the original; the
capture shard installs that spare only when the history slot wraps.
The original cannot become a spare until both the worker and history
release it. Even if all workers stall, every lent cell already has its
replacement. Refusal counts as a missing grade, never as a delayed
capture. `grade.loaned` counts accepted rotating loans including subsequent
worker declines. This is a volatile rehearsal, not a change to disk
retention, grading inside the storage engine, or an MXL reader keeping
a borrowed SDK pointer beyond its lifetime.

A 250-turn check with six workers, 5 ms quiet time and 16 ticks of
private lead admitted 238 loans and delivered 238 graded pictures.
With two workers over 150 turns, only 68 of 138 potential loans were
accepted and eight grades made the deadline. The remaining 130 output
pictures were black. Both checks completed the capture window.

Four 60-second tests in copy, loan, loan, copy order used four shards,
4 ms HQ phase, 2–15 ms desk wait, six workers, 5 ms quiet and a 320 ms
private budget. Same per-cell allocations and bounded input pool for both.

| Across two trials each | Copy | Loan |
| --- | ---: | ---: |
| Capture p95 / peak, ms | 16.563 / 31.798 | 15.662 / 19.390 |
| Late capture / HQ publish turns | 12 / 5 | 0 / 0 |
| JPEG sets incomplete / late | 0 / 3 | 1 / 0 |
| On-time graded programme | 5,975 / 5,976 | 5,976 / 5,976 |
| Fully passing runs | 0 / 2 | 1 / 2 |

Among the 32 slowest capture turns per run, the selected first angle
appeared 48 times for copy and 41 for loan. Median read plus handoff
for those outliers was 4,022 versus 7 µs. This is a selected tail,
not the median cost across all reads. The second loan run passed all
3,000 turns but publication peaked at 19.882 ms. The first missed a
JPEG set and its publication peak left only 37 µs. The captures gained
margin without demonstrating robust service across the system.

A subsequent uninterrupted five-minute loan run also used the faster
vertical v210 proxy sums. All 120,000 captures, 29,976 delayed reads,
128 surviving cells and 14,988 graded programme outputs passed their
content checks. Grade p95/peak was 183.390/256.297 ms; programme
publication peaked at 3.680 ms. **Combined acceptance failed** on five
release turns. At turn 3,624 both A/B publication and A/B capture were
late; D was missing from the next JPEG set. One more publication and
two other captures were late. The slowest capture (23.076 ms) started
at +13.865 ms and did not perform a delayed read. A five-minute
programme pass can coexist with an impaired operator view.

### Private grade and programme deadlines

The first 12 turns fill local history. Thus 1,500 turns require
2,976 delayed reads and 1,488 verified grades. Each finish includes
the capture pass up to handoff, worker queue, transform and verification,
measured from the scheduled read tick before the HQ phase. That tick
is 13 periods after the original picture at `--mxl 1`. The grade must
finish strictly before another 12 periods (240 ms) have elapsed by default.
Capture, publication and JPEG deadlines remain 20 ms. For moving clips
the verifier precomputes 32 reference grades before starting the clock,
compares every interior byte, and recomputes the stamped edge rows
on each turn. This tests selection, ownership and timing, not independent
CLF conformance. The grade-only mode discards the verified private result.

In a 30-second trial with five workers and the 33³ cast, all 12,000
HQ inputs, 2,976 reads and 1,488 grades passed. Grade p95 / peak was
102.570 / 135.288 ms. **Combined acceptance failed**: the desk missed
D at tick 1,047 and B at 1,078 despite a JPEG finish p95 of 8.369 ms.
Both were second cameras in their shards. Capture peaked at 19.774 ms.
Shorter 500-turn checks with four and six workers passed all local
checks, with grade p95 / peak 136.763 / 156.443 and 102.272 / 120.033
ms respectively. More workers need not improve the desk or ingest.

At 3.5 ms phase with six workers, 1,488/1,488 grades passed but one
JPEG set was incomplete, one HQ publication turn and two capture turns
reached 20 ms. In a deliberate two-worker overload, the desk passed
150/150 while only **8 of 138** grades met the 240 ms budget. The full
pool dropped 52 and 78 more finished late. Keeping proxies responsive
cannot be used to infer HQ readiness.

Append `--programme` to take the next step: move verified results into
13 private slots by default, indexed by source even when workers finish out
of order. A clocked consumer checks the exact slot at the handoff, then
publishes the picture on a separate temporary MXL Flow one tick later.
With lag 1 that is source +26 ticks (520 ms), a deliberately short
stress case. The consumer never waits for a grade. Missing and late
results become black; expired presentation ticks are skipped, not
burst-published. The receiver compares every published Grain to the
staged bytes, including substitutions. `grade.programme` reports these
separately and any black, skip or publication at least 20 ms late fails
combined acceptance. This uses the same isolated four-Grain loopback
as the paced two-input rehearsal. It adds no public recorder output.

`REPLAY_WINDOW_EARLY_OUTPUT=1` moves the Programme copy into the
interval between handoff and presentation. The single producer opens
one SDK Grain, copies the staged picture and leaves zero valid slices.
The Flow head advances only at commit, after the presentation boundary
and any injected delay. If the tick expires the writer cancels the open
Grain. A handoff already at presentation uses the ordinary write path.
`early_copy_us` records `[begin, finish]` from the handoff boundary, or
null for that fallback. For prepared pictures the interval from attempt
to publication now measures commit. Verification still uses the receiver.

Opening a Grain immediately recycles the corresponding history slot.
Cancellation cannot restore it. A process with direct access to shared
memory can see the payload before commit. Use only on the isolated
four-Grain rehearsal Flow with current-tick readers. This does not
extend the private edit deadline or change the live recorder.

In four alternating 800-turn trials the early copy reduced p95
publication offset from 2.714/2.769 ms to 0.106/0.107 ms. Copying
before the boundary took 1.317/1.096 ms p95 across 788 Grains each.
All four passed with identical three proof JPEGs and 70 insert returns.
The independent return p95 was 7.702/7.504 ms without early copy and
8.153/7.898 ms with it. Faster publication alone did not improve the
observed return tail. Delaying commit to +6 ms while sampling at the
boundary without waiting produced zero returns out of 788, despite
all 788 pictures being prepared in advance and read back after commit.

A second comparison with per-picture receipts also passed all four
ordinary trials. At 31 injected 40 ms slips on the rotating schedule,
31 prepared pictures were cancelled and the 31 following expired
ticks skipped before opening. All 31 recoveries wrote directly on
their presentation tick. The other 695 prepared pictures committed
normally. The monitor saw exactly the 726 published pictures.

With early copying enabled, vary only the independent reader's start.
Keep its +12 ms wait cutoff. Run in order 2, 0.5, 0, 1 ms and then
reverse, 800 capture ticks each. All eight runs delivered 788 returns
and matched the same 70 insert and three proof JPEGs. Completion p95
from the presentation boundary, in ms:

| Reader start | Return JPEG | All eight camera JPEGs, from input boundary |
|---|---:|---:|
| +2 ms | 7.648 / 8.592 | 5.408 / 5.388 |
| +1 ms | 7.133 / 7.185 | 5.578 / 5.654 |
| +0.5 ms | 7.325 / 6.765 | 5.870 / 5.601 |
| 0 ms | 6.911 / 6.880 | 5.721 / 5.771 |

Starting at the boundary improved the return p95 at some cost to
camera sampling. Seven runs passed. The last +2 ms run failed on
capture turn 556: last ingest +21.103 ms, complete turn +21.142 ms,
E/F shard runnable wait 12.969 ms during F with no recorded page
faults. There was no missing HQ. This comparison does not isolate
the cause of that scheduling delay.

One independent-reader experiment split each full-resolution copy
into 256 KiB calls, below the rehearsal's 1 MiB non-temporal threshold.
All four 800-turn runs delivered 788 returns and matched the 70 insert
and three proof JPEGs. Median read duration rose from 1.177/1.155
to 1.425/1.378 ms. Return p95 rose from +7.880/+7.757 to
+8.566/+8.757 ms. Keep the single copy. The first baseline also
missed camera A's JPEG at 445: +14.129 ms end of sampling,
+16.052 ms end of publication and 12.013 ms runnable wait during
rendering. Both block trials and the last baseline passed.

To test how much variance a relaxed deadline absorbs, place
`--grade-lead L` after any `--reserve-us` and before `--programme`.
For `L` from 12 to 50 the experiment allocates L independent processor
inputs and L+1 private results with programme enabled. Each extra 20 ms
costs 11,059,200 bytes across those two pools. The sixteen-slot capture
ring is unchanged. Presentation is at source + lag + 12 + L + 1 ticks.
For example, L=16 at lag 1 schedules output at +30 (600 ms) with a
320 ms grade budget. This changes both buffering and actual presentation
time, rather than rescoring a finished trial. It cannot sustain a worker
pool slower than 50 pictures/s indefinitely.

An initial 250-turn, five-worker loopback passed all 238 programme
Grains, including 3.169 ms worst publication offset. With just two
workers, 138 output Grains read back correctly but **129 were black**:
exactly the 60 unsubmitted and 69 late grades. One proxy set was
incomplete. Counting readbacks alone would have hidden near-total
programme failure. The next change swaps the staged picture instead
of copying it into another private buffer.

With swapped staging, four shards and six grade workers over 1,500
turns at 4 ms phase, all 1,488 verified grades made the clocked output.
Publication p95 / peak was 2.146 / 3.113 ms. But **four incomplete desk
sets and two slow capture turns** still failed the combined test. In a
500-turn check at 3.5 ms and five grade workers, doubling from four
to eight shards increased black substitutions from 0 to 37 and incomplete
desk sets from 2 to 5. Keep four shards as the comparison point.

### Give source-time work an earlier CPU window

Insert `--quiet-us 2000` after the CLF path and before `--programme`.
Each grade worker checks elapsed TAI phase every eight complete
scanlines. In the first 2 ms of a tick it sleeps for the balance of
that interval. Work already running can spill over. This does not
reserve cores, delay the source or move any deadlines. `total_sleep_us`
sums elapsed sleep over workers, not wall time. Omitting the option
uses the ordinary whole-frame transform.

The first experiment failed before producing usable measurements.
The SDK's nearest-index conversion sometimes returned a future
boundary, so the worker's elapsed-time check failed. The worker now
measures phase relative to its known release tick. A disconnected
queue no longer hides the worker's error with a capture panic.

With six workers, four shards, 4 ms HQ phase and clocked MXL, 500-turn
trials at 0 / 2 / 3.5 / 5 ms quiet time yielded JPEG p95 of 11.191 /
9.113 / 8.944 / 9.375 ms and grade p95 of 104.637 / 115.833 /
128.824 / 154.232 ms. All 1,952 grades reached programme. Only
2 and 5 ms passed all local checks. The zero and 3.5 ms trials each
had an incomplete desk set and three late capture turns. This uses
processing slack to make the early pictures more predictable; it
does not make the grade itself faster.

Repeated at 1,500 turns after correcting the elapsed clock. All three
trials verified 1,488 programme Grains without black, skips or late
publication. Only the **5 ms quiet** trial passed all local checks:
12,000 HQ captures, 2,976 delayed reads and 1,500 complete eight-camera
JPEG sets. Peak JPEG / HQ capture / grade / MXL publish: 16.236 /
19.335 / 219.520 / 3.502 ms. Only 665 µs remained on the worst
capture. At 2 ms, turns 401–403 lost HQ inputs and one delayed read
was absent. None of those losses hit the selected grade. Seven JPEG
sets were incomplete and 15 capture turns late. Without quiet time,
four JPEG sets were incomplete and five capture turns late. One clean
30-second run is not evidence of sustained continuity.

The next 5 ms repeat delivered the same counts and all 1,488 graded
programme pictures, but **failed**: one HQ publish took 20.525 ms.
Capture peaked at 19.964 ms. Keep the separate publisher deadline.

Extending the same configuration to **60 seconds** verified all 24,000
HQ captures, 5,976 private reads and 2,988 graded programme pictures.
Programme publication peaked at 3.200 ms and grading at 217.989 ms.
The combined check still failed. Aligning by scheduled **release tick**
instead of original picture shows four faults on two turns:

| Turn | Proxy verification | JPEG set | HQ publish | HQ capture | Programme |
|---|---:|---:|---:|---:|---:|
| 1723 | 17.629 ms | B missing | 14.285 ms | 21.865 ms | 1.625 ms |
| 1725 | 16.875 ms | 17.733 ms | 20.284 ms | 21.807 ms | 2.334 ms |

At release turn `t`, the capture reads source `t − 1` and programme
publishes source `t − 26` for this lag. This grouping shows concurrent
pressure, not which thread caused it. Both incidents fell outside a
30-second test.

To separate the two bursts of HQ traffic, `--hq-phase-us 4000:2000`
starts publication 4 ms after the source boundary and capture 2 ms
after its own scheduled boundary one tick later. A single value sets
both phases as before. Both deadlines remain at 20 ms relative to the
respective boundaries. An earlier capture can see a missing Grain if
publication runs late. Check masks as well as finish times.

In 500-turn trials at publish:capture phases 4:2, 2:4 and 4:3 ms,
the processor missed 21, 61 and six programme pictures respectively.
The aligned 4:4 ms comparison passed. Each used six grade workers with
a 5 ms quiet interval. Starting bulk copies earlier coincided with
longer proxy verification times (p95 11.144, 12.484, 9.380 versus
4.033 ms). Do not assume staggering automatically reduces contention.

To separate **matched HQ shards** instead, place `--hq-spread-us S`
after the phase setting, before proxy options. Both sides of each
shard move by `floor(S × shard / (shards − 1))` µs. With four shards,
`--hq-phase-us 4000 --hq-spread-us 1500` starts the A–B, C–D, E–F
and G–H groups at +4, +4.5, +5 and +5.5 ms respectively on their
respective clocks. This changes neither the capture lag nor the
scheduled read and render deadlines. Require multiple shards and
both final phases at most 10 ms. Omit spread for aligned operation.

`hq_distribution` retains the median, p95 and peak in that order for
each shard's start, elapsed work and finish, in µs over the **whole**
run, plus its late count. Compute elapsed time per observation before
ranking. Elapsed includes scheduling stalls during work, but excludes
the initial wait. The slowest shard can differ from turn to turn;
neither summing late counts nor subtracting percentiles recovers the
aggregate. Hover the HQ peak or fault count for per-shard phase, p95
work, worst finish and late turns.

With four HQ shards, eight proxy shards, four grade workers, 15 ticks
of grade lead and 10 s delay, all six 1,500-turn trials passed (spread
0, 1.5, 3, 3, 1.5, 0 ms). At 3 ms, per-shard publication work p95
fell from 6.350–6.450 to 2.598–5.203 ms. But the last shard starts
later. Over the 2,000 concurrent turns per setting, aggregate HQ
publication p95 rose from 10.749 to 10.897 ms and peak capture finish
from 12.420 to 14.158 ms. JPEG p95 was 4.707/4.761/4.668 ms and grade
p95 70.825/73.786/70.986 ms for 0/1.5/3 ms. Keep the aligned 4 ms
start: shorter individual transfers did not buy more collective margin.

At the aligned 4 ms setting three more 60-second runs each verified
24,000 HQ captures, 5,976 selected reads and 2,988 graded programme
pictures. None passed all deadlines. With seven grade workers and
5 ms quiet, four desk sets were incomplete and eight captures ran late.
At 5.5 ms quiet, seven workers missed one set and three capture turns.
The six-worker 5 ms repeat missed only F at turn 2603, where proxy
verification finished at 14.157 ms against a 12 ms sampling cutoff.
This is a reason to test a longer **local** wait, not to extend the
camera bridge cutoff without measuring actual delivery.

### Lower the priority of private transforms

The Linux rehearsal accepts `--grade-nice INC` after `--quiet-us`
and before `--reserve-us` or `--programme`. A positive increment
of 1–19 lowers the scheduling priority of the grade threads only.
Each worker checks its effective nice value before consuming work.
The setting is relative to the launching thread and may not exceed
nice 19. Omit it to inherit normal scheduling. This does not reserve
CPU or memory bandwidth. A lower priority can delay a grade enough
to cause black even if the proxies are all on time.

At `--desk-us 2000:15000`, four shards, 4 ms HQ and six workers, the
500-turn trials with 5 ms quiet passed with inherited priority and
with nice +3. Nice +8 missed one HQ publish and one capture deadline.
At +8 without quiet time two JPEG sets were incomplete and eight
captures were late; the end of this trial may overlap a desk build,
so exclude it from capacity estimates. All four runs delivered 488 graded programme
pictures. Compare longer samples before choosing a setting. Only
the rehearsal waits up to 15 ms here; the bridge remains at 12 ms.

Four 60-second trials in order +3, inherited, inherited, +3 did
**not** support lowering priority. With the 5 ms quiet period, all
four returned 2,988 clocked pictures without late or skipped programme
publication. The +3 trials staged six and one black pictures and each
missed a JPEG set. Inherited priority staged one and zero black pictures
and delivered all 6,000 JPEG sets. The second inherited run missed only
one capture deadline (20.069 ms), still a failed trial. Keep inherited
priority. These outcomes show why a 500-turn screening pass is not
sufficient to select a scheduling policy.

### Decline unstarted grades under overload

For a deliberate overload trial, use two grade workers and add
`--reserve-us 80000` immediately before `--programme`. This requires
**more than 80 ms still available** at worker dequeue. If insufficient
time remains, recycle that input immediately and try the next job.
Omitting the option disables this policy. A 1 µs reserve practically
only removes already expired jobs. No running transform is preempted.
The `declined` source indices are a subset of `grade.missing`, so count
them once. The inspector distinguishes these from inputs which never
reached a worker. All still count against acceptance; the desk cannot
turn spare processing time into missing content.

`grade.refused` records `[source, reason]` at dispatch when the selected
HQ picture was present but no job could be submitted. `inputs_held`
means no reusable input, including loans still in history. `pool_busy`
means dispatch could not take the pool lock and `queue_full` means
the channel could not accept the job. Dispatch never waits for either.
The inspector checks that each missing grade has exactly one explanation:
absent selected HQ, refused at dispatch or declined at dequeue. Older
reports lack dispatch reasons.
The black count separates late grades, missing inputs, worker declines
and handoff misses. Click **refused at dispatch** to follow the next
affected source to its programme turn and read the recorded reason.

In two 600-turn paired-fixture overload trials (2 s presentation,
40 ms sampling slack, 300 ms grade budget, two workers, 5 ms quiet,
loans), all 4,800 HQ captures passed in each. With no reserve, **243**
dispatches lacked free inputs and 332 grades completed late: only
13/588 timely outputs. With 120 ms reserved there were no dispatch
refusals or late grades, but 247 jobs were declined. The resulting
341/588 timely outputs still failed programme acceptance. H also
missed one JPEG check at source 259 in the latter run: sampling ended
at 12.096 ms, before publication began at 13.021 ms.

Two-worker overload, four shards, 4 ms HQ phase, no quiet time, 250
turns each. All 238 scheduled programme Grains were read back per run,
including black. No publication skips or late output. The fixture
rotates the selected pair every 25 turns, giving nine camera changes.

| Service reserve | Never submitted | Declined | Late grades | Timely graded outputs | Longest black run | Missed cuts |
|---|---:|---:|---:|---:|---:|---:|
| Disabled | 106 | 0 | 124 | 8 | 4,600 ms | 9 |
| 1 µs | 44 | 63 | 121 | 10 | 2,920 ms | 9 |
| 80 ms | 0 | 106 | 8 | 124 | 140 ms | 6 |
| 120 ms | 0 | 112 | 0 | 126 | 60 ms | 5 |

Rejecting already expired work barely helped. Accounting for service
time before starting the transform preserved many more pictures but
still missed five cuts at 120 ms. All four runs failed. Do not treat
this experiment as a production fallback or use the same reserve for
other transforms without measuring them.

### Separate proxy and HQ publication clocks

`--paired-clips DIR` makes two copies of each eight-picture fixture
loop before starting. Each side stamps the same picture at the same
source index, but HQ publication can wait for `--offset D` ticks.
This costs an extra 353,894,400 fixture bytes for eight inputs,
independent of D. It simulates a delayed producer by regenerating the
same input. It does not buffer 30 seconds of live pictures. The default
`--shared-clips` experiment still shares a single stamped bank.

```sh
target/release/examples/ram_window 4 3000 --mxl 1471 --offset 1470 \
  --paired-clips "$clips" --hq-phase-us 4000 --desk-us 2000:12000 \
  --grade 6 "$lut" --quiet-us 5000 --grade-lead 16 --loan --programme \
  > paired-window.json
```

`--mxl N` stays relative to the source. Require `1 ≤ N − D ≤ 3`
for the five-Grain HQ histories. D is at most 1,500 ticks. For overlap,
allow more than N + 63 turns (12 for read selection, up to 50 for
processing and one for publication). The HQ writer declares the local
publication offset and the receiver checks it before the trial. Both
MXL inputs retain the source Grain. Timings are relative to each lane's
scheduled release, so a 29.4 s offset does not grant a 29.4 s copy budget.

Here the first proxy, HQ publication, capture, grade release and
programme are scheduled at turns 0, 1470, 1471, 1483 and 1500.
`first_grain` is the first **input** index. The desk checks it against
the first programme index and the selected lead. The programme runs
30 seconds behind the source, but all six measured lanes run together
for only 30 seconds of the 60-second input window. In the inspector,
**F** or **All lanes** jumps to the first then last overlapping turn
on the release clock. Its count groups faults on the same release
turn once and excludes the lead-in and tail. The overall verdict
still includes both. Clean overview segments wholly outside that
interval are grey on the release clock. **T** follows the selected
source across clocks.
For 10 seconds of programme delay use N=471, D=470 with the same lead.

Both initial runs passed with the process-local 1 MiB glibc threshold
and the +12 ms sampler cutoff. The 10 s trial used 1,000 input turns;
the 30 s trial used 3,000. Each programme began exactly 500 or 1,500
Grains after the recorded first source index. All 988 and 2,988 outputs
respectively were graded, on time and read back without substitutions.

| Programme delay | Six-lane overlap | Peak JPEG | Peak HQ publish / capture | Peak grade | Peak programme |
|---|---:|---:|---:|---:|---:|
| 10 s | 10 s | 14.085 ms | 13.860 / 15.471 ms | 118.223 ms | 3.614 ms |
| 30 s | 30 s | 12.332 ms | 13.562 / 12.038 ms | 139.631 ms | 2.902 ms |

Peaks cover the entire trial including lead-in and tail. The 30 s
trial's grade peak during overlap alone was 110.853 ms. The extra
20 seconds went to simulated upstream delay, **not** to the renderer:
its budget stayed at 320 ms in both. These short runs do not establish
an advantage for either delay.

A subsequent five-minute input run with 30 s programme delay,
the faster eight-bit display conversion and per-render CPU timing
**failed on one of the 13,500 fully concurrent turns**. All 120,000
HQ captures, 29,976 reads, 128 tail cells and 14,988 graded programme
pictures passed. At turn 4,113 the JPEG sampler returned `pending`
for D and H at 12.083 ms, before either publication started.

| Camera | Render start | Elapsed render | Thread CPU | Publication interval |
|---|---:|---:|---:|---:|
| D | 2.340 ms | 11.774 ms | 1.914 ms | 14.114–14.147 ms |
| H | 7.954 ms | 6.881 ms | 1.528 ms | 14.835–14.890 ms |

On the same release turn, HQ capture of E at **source 2,642**
took 10.675 ms elapsed and 1.844 ms CPU. Neither that observation
nor the proxy data identify a specific scheduler or blocking cause.
The overlap JPEG p99 was 10.315 ms and peak 16.003 ms; the latter
does not imply all cameras were delivered. The incomplete set
itself finished in 13.165 ms with two fewer pictures to encode.

### Schedule a different look on a source interval

In `ram_window`, put `--look START:END OTHER.clf` immediately after
`--grade WORKERS BASE.clf`. For example, to change the grade at a
camera cut and change it back ten cuts later:

```sh
target/release/examples/ram_window 4 1500 --mxl 472 \
  --offset 470 --paired-clips loops --hq-phase-us 4000 \
  --proxy-shards 8 --desk-us 2000:12000 \
  --grade 4 base.clf --look 213:463 other.clf \
  --quiet-us 5000 --grade-lead 15 --loan --programme > timed.json
```

Source 212 uses the base look, 213–462 the replacement, and 463 the
base again. Boundaries need not be cuts. Require a picture on both
sides (`0 < START < END < TURNS − 12`) and distinct CLF ProcessList
IDs. This is a predeclared replacement, not two transforms in series
or a live change to an in-flight render. Neither capture nor the proxy
path applies the look. Workers choose by original source index even if
jobs finish out of order. Verify each completed picture against its
camera, loop position and scheduled look **before** offering it to
programme. The second set of precomputed reference pictures for eight
eight-frame loops costs 353,894,400 bytes for this rehearsal.

`grade.look` records start, exclusive end, replacement ID and number
of verified renders (including late renders). `grade.process_list`
identifies the base. A verified picture can still miss presentation.
In the native inspector, **V** alternates between the two boundaries.
It stays on programme if selected, otherwise moves to grade. Violet
identifies the replacement interval, amber overrides it for faults.
On the release clock, read the label on **each** lane: a grade and
output happening now can correspond to different looks. **O** follows
one source to its matching output or grade.

For local pictures, use `replay-desk --pipeline --window timed.json
--bank loops base.clf --look other.clf`. Both IDs must match. At
a camera switch **R** opens a single-cut simulation with the CLF
scheduled for that incoming source. It does not import the entire
look timeline. Reopen a copied test with `--bank loops SELECTED.clf`.

Three 500-turn checks used +70/+72 (2 s to presentation), base 33³
and replacement 65³. With `[213,463)` all 250 replacement and 238
base pictures passed, including both cuts. Injecting +40 ms on the
incoming HQ shard removed all 19 first pictures, ten inside that
interval. All ten missing replacements stayed black. A separate
one-picture `[13,14)` insert and return delivered all 488 pictures but
**failed combined acceptance** at release turns 360–361 with two
incomplete JPEG sets, one late proxy, a late HQ publish and two late
captures. On turn 360 D publishing source 290 waited runnable for
28.007 ms and H capturing source 288 for 30.763 ms. This incident
was far from either look boundary.

The five-minute 30 s run (D1470/N1472, four grade workers, 15 ticks,
eight proxy shards, scheduler sampling) passed including lead-in and
tail. 13,500 turns overlapped all six lanes. All 120,000 HQ inputs,
29,976 selected reads, 128 tail cells, 15,000 JPEG sets and 14,988
outputs checked out, including all 599 cuts. `[2488,12488)` delivered
10,000 replacement pictures and both base segments delivered 2,488
and 2,500. Grade p95 by segment was 70.791/72.456/74.875 ms; the
96.250 ms maximum was in lead-in. Peaks in ms: proxy 9.320, JPEG
13.515, HQ publication 19.171, capture 14.445, programme 4.027,
through verification 13.779. Just 829 µs remained on HQ publication.
At source 4777 B spent 9.957 ms runnable in an 11.214 ms publish step.

At 75 Mbit/s the FIFO model with paced competing media **missed** one
20 ms deadline by 11 µs. D11853 spent 9.358 ms runnable during a
10.070 ms proxy read. The minimum whole-Mbit/s rates for JPEG alone,
bursty and paced competition were 63/75/76. At 100 Mbit/s the worst
modelled completion across these cases was 15.886 ms. This excludes
network and decoder delays.

### Change the look after private rendering starts

Add `--revise-after T` immediately after `--look START:END OTHER.clf`
to rehearse a delayed editorial decision. Require `--programme` and
`0 < T < grade lead`. The decision is due
at the **read** tick for START plus T, not T ticks after capture or
after a render completes. With lead 15 and T=10 that leaves 100 ms
to the first grade deadline, 120 ms to presentation, less actual
decision lateness. The earlier public proxy schedule never changes.

The interval is known to the harness in advance. Before the decision,
it renders the base look and pins the immutable HQ inputs of at most
`min(T, END − START)` affected pictures within the existing input pool.
The edit thread resubmits these inputs in source order without a second
history read or copy. Old renders may finish before or after the edit.
The private slot compares source then revision; only the requested
final revision can be staged. A missing replacement produces black
even if the old picture was ready. No proxy, old grade or retry fills
that hole. New inputs beyond the held prefix that need the new look
before the edit thread wakes are refused as `decision_late`.
This exercises one scripted change, not arbitrary live recuts.

`grade.revision` records T as `after`, decision lateness `offset_us`
and `reused` triples `[source, old_finish_us, resubmit_us]`. The last
two times are relative to that source's scheduled read. Render counts
and grade latency refer to final work only. A requeued job can be
refused, so input reuse does not imply a successful replacement.
**V** selects the change; **O** follows the same picture between grade
and programme. Inspect grade for old completion versus actual edit
and resubmission. The legend's edit margin is time from decision to
the first grade deadline, not spare time after the replacement.

Four 500-turn checks changed `[213,263)` with 15 ticks of grade lead.
T=1, 5 and 10 passed, leaving 223.53, 143.71 and 43.12 ms after
the first replacement respectively. At T=14 the first old grade
had finished at +59.983 ms, the edit occurred at +280.059 ms and
the replacement finished at +335.261 ms, too late. Sources 213, 214
and 216 were black for late replacements; 228 and 229 were black
because all input slots were still held. This is a downstream cost
of the edit, not missing capture. It matters beyond the changed prefix.
With a 40 ms cut injection at T=5, the first source was missing;
only the next four inputs were reused. A one-frame same-camera change
at 220, T=7, reused only source 220 and delivered the unmodified
return at 221, despite the decision arriving after both reads.

With `--cancel-drafts` immediately after `--revise-after T`, workers
also check the actual decision flag before each eight-row group of
an obsolete draft, including after any quiet sleep. A stopped draft
never reaches verification or a result slot. The next job must still
render the entire frame and pass the normal byte check. The option
does not cancel a final render or reclaim its deadline. For both modes
`grade.revision.draft_work` lists `[source, rows_rendered, render_cpu_us]`.
Below 1,080 rows, the old time in `reused` is the stop observation,
**not** a finished result. The desk reports the stopped row and CPU
time rather than treating a partial picture as ready.

Eight 350-turn runs, cancellation off/on/on/off at both T=1 and
T=11, all passed (2,704 timely outputs). At T=1, draft CPU dropped
from 43.482/34.645 to 13.535/11.870 ms; the two cancelled drafts
stopped after 456 and 304 rows. First replacement completion was
74.894/77.263 ms without cancellation versus 76.134/91.508 ms with
it. At T=11, stopping the last two drafts saved 888 and 736 rows;
total draft CPU was 361.498/390.184 vs 358.413/350.139 ms. The
first replacement finished at 291.748/274.209 vs 273.939/278.401 ms.
Use cancellation to bound wasted work, not as a guaranteed reduction
in the notice required.

With `--reserve-us`, only the final request is subject to the worker
start cutoff, including when it reuses a pinned input. The draft never
counts as a second decline or loan. `grade.declined_at_us` parallels
`grade.declined` in source order and measures the actual worker check
relative to each scheduled read. The inspector shows time left at that
check versus the requested reserve. Declining means black, not success.

At T=14 with cancellation, eight 350-turn trials compared 0, 40, 55,
70, 70, 55, 40 and 0 ms of reserve on the same 50-picture change.
Both zero-reserve runs returned 213–214 too late, then refused 228–229
for lack of free inputs. Each nonzero reserve prevented those later
refusals. Both 40 and 55 ms declined 213–214 in each run, with 215
late once each. Both 70 ms runs declined 213–215. **All eight failed
the cut.** A reserve can reduce subsequent damage but cannot replace
giving an edit enough notice.

A five-minute 10 s rehearsal (D470/N472, four workers, eight proxy
shards, lead 15, T=8, cancellation enabled, no reserve) passed with
14,500 concurrent turns plus lead-in and tail. It checked 120,000 HQ
inputs, 29,976 reads, 128 tail cells, 15,000 JPEG sets and 14,988
timely outputs including all 599 cuts. At source 2488 the old picture
was ready at +62.720 ms. The decision at +160.063 ms reused eight
inputs; six drafts had finished and two stopped at 864 and 368 rows.
The first replacement was ready at +219.748 ms, 80.252 ms before
handoff. All 10,000 replacement pictures passed; the return at 12488
finished at +55.992 ms. Full-run maxima in ms were 10.511 proxy,
12.010 JPEG, 14.443 HQ publication, 13.107 capture, 219.748 grade,
3.787 programme and 12.132 through verification. Whole-Mbit/s FIFO
minima for 20 ms were 63 alone, 75 burst and 74 paced.

### Test one camera change in the pipeline lab

In an eight-angle `replay-window-2` report, **J** selects a cut and
**C** finds a missed one. **R** or **Test G → B cut** opens a separate
200-frame offline simulation for that transition. The selected lane's
source determines the cut even on the release clock. The original
inspector stays open. Equivalent CLI for the first G → B switch:

```sh
replay-desk --pipeline --window eight.json --rehearse 88 --json
replay-desk --pipeline --window eight.json --rehearse 88 --test-json > cut.json
replay-desk --pipeline --test cut.json --sweep
```

Pass a zero-based **source**, not an absolute Grain or a release turn.
The window centres the cut where possible and slides inward at either
end. It needs at least 200 inputs, a known first Grain, and no capture
overruns in those 200 ticks: the aggregate maximum does not identify
which cameras arrived before the boundary. Confirmed HQ gaps remain
absent. Each other HQ input is modelled at capture lag plus one assumed
write tick. The proxy count is the number of ticks missing either of
these two JPEG samples. It does not affect simulated HQ availability.

The outgoing camera becomes lab **A**, the incoming camera lab **B**.
The test holds A until the change and B afterwards; it does not replay
the other six cameras or subsequent cuts. Delay starts at the measured
presentation delay rounded up to a whole second and limited to 10–30 s.
The read, render and edit budgets are lab assumptions with no added
stall. The original cut's outcome and delay are retained separately in
`probe.rotation`, along with the source index, corresponding test frame
and camera letters. A skipped output can therefore pass this input-only
simulation; the actual skipped Grain still failed. **Copy test** retains
the trace and origin; copying a recipe alone does not.

### Check the programme clock independently of the grade

To study contention, use `--programme --programme-phase-us N` to
start every publication at or after +N µs on its own tick, 0–19,999.
This consumes existing headroom. The budget remains 20 ms, not
20 ms plus N. `grade.programme.phase_us` records this setting.
The inspector names a nonzero phase above the lanes. Choose either
the steady phase or the following cut-only injection.

Six 1,500-turn runs in 0/8/12/12/8/0 ms order all passed. Same 10 s
output delay, +470/+472, 15 grade ticks, 4 HQ and 8 proxy shards.
Across all runs 72,000 HQ inputs, 9,000 JPEG sets and 8,928 programme
pictures passed. The table pools only the 2,000 fully concurrent turns
per phase. Durations are in ms. Write excludes waiting and verification;
publication and verified offsets include waiting from the tick boundary.

| p95 / peak | 0 ms | 8 ms | 12 ms |
|---|---:|---:|---:|
| JPEG ready | 4.661 / 12.076 | 4.021 / 6.065 | 4.063 / 7.992 |
| HQ capture | 10.876 / 12.197 | 11.940 / 15.261 | 10.902 / 15.525 |
| Grade | 91.674 / 117.946 | 93.726 / 115.812 | 93.904 / 115.345 |
| Programme write duration | 2.102 / 3.907 | 2.858 / 4.230 | 0.495 / 3.443 |
| Programme publication offset | 2.219 / 4.005 | 11.083 / 12.410 | 12.560 / 15.510 |
| Programme verified offset | 3.586 / 12.369 | 12.186 / 15.770 | 13.570 / 17.751 |

The +12 ms phase moved the write out of the usual HQ copy window,
reducing p95 write duration by 76%. However, the worst verification
left only 2.249 ms before the next presentation boundary versus
7.631 ms unshifted. +8 ms overlapped the HQ copies and made p95 worse
on both paths. Keep the earliest start as the default.

A five-minute +12 ms follow-up passed all 120,000 HQ captures,
29,976 reads, 15,000 JPEG sets, 14,988 programme pictures and 599
changes. The programme write took 0.481 ms p95 and publication peaked
at +14.877 ms. But at release turn 11,936, source 11,436 published
at +13.164 ms and finished readback at +19.999 ms. The next stage
began at +20.000 ms relative to that boundary. On that same turn,
HQ source 11,464 finished capture at +19.875 ms; H took 10.588 ms
wall for 1.192 ms of thread CPU. These are coincident tails, not
evidence of causation. A faster median write does not justify giving
up the 12 ms of recovery time.

Append `--programme-slip-us 20000` **after** `--programme` for a
deliberately late output at every camera change. This is a synthetic
output-thread delay, distinct from `--cut-slip-us` on the incoming
HQ publisher. The requested offset (1–40,000 µs) is relative to the
original presentation boundary, after staging. Neither deadlines nor
future Grain indices move. At +20 ms the cut has expired; at +40 ms
the following picture has also expired. The loop skips elapsed ticks
instead of publishing a catch-up burst. Never count an unpublished
black substitution as a received black picture.

`grade.programme.cut_slip_us` records the requested output offset;
the top-level `cut_slip_us` still describes HQ input publication.
`grade.programme.turn_us` contains `[stage, start, verified]` for
each source. `stage` is the end of private handoff relative to the
**previous** tick, shared with the previous Grain's readback.
`start` is the decision to publish or skip relative to presentation.
`offset_us` remains the actual end of publication. `verified` is the
end of exact local MXL readback and byte comparison, also relative to
presentation. A skip leaves both end times null. `slot_busy` lists
nonblocking handoffs that staged black on result-lock contention.
Verification can consume time needed by the next handoff but does not
extend the publication deadline or measure any downstream receiver.

Ordinary immediate readbacks now compare directly against the MXL
payload in the native bridge. Check the exact index, layout, flags
and complete slices before and after comparing, just as for copies.
No payload pointer escapes. The independent monitor still takes a
full private copy for JPEG encoding and pixel verification.

In four 800-turn eight-camera trials (copy, direct, direct, copy),
median immediate verification took 1.950/2.467 ms with a copy and
1.149/1.145 ms direct; p95 fell from 5.960/6.254 to 1.586/1.490 ms.
All four passed, with 1,576 full retained reads, 788 publications
and 788 independent returns each. The three proof JPEGs and 70
replay returns were byte-identical across runs. Direct comparison
avoided 785 copies (4,340,736,000 bytes) per run and one full-sized
scratch frame. These timings include scheduling delay.

Select Programme in the inspector. **J** goes to the next cut when
there is no HQ injection; **C** goes to a missed cut. Stage is shown
as a signed offset from presentation, followed by start offset, write
duration and verification duration. **T** moves the same selection to
the release clock and **O** inspects the grade for that source.

For a visual record, append `--proof SOURCE` last (requires `bridge`
and `--programme`). Choose a source with a scheduled predecessor and
successor. Three preallocated v210 destinations (16,588,800 bytes)
receive the exact MXL Grains for byte comparison. At shutdown
encode these received pictures as 320×180 JPEGs in
`grade.programme.proof.jpeg`. A skip has a null slot, never a repeat
or a photograph of staging. The centre `grain` equals `programme.first`
plus `source`; `flow` identifies the output Flow, not the input camera.
**P** opens these pictures without a bank. The inspector checks identity,
index, slot presence and JPEG format. The JSON is not authenticated.

Five 350-turn runs retained the A → C change at source 213. At T=8
the replacement JPEG matched a predeclared one-frame alternate exactly;
214 in the one-frame case matched the base run again. A 40 ms HQ slip
produced a 2,237-byte black JPEG at 213. A 20 ms publication slip
instead produced a null slot. Both injections failed the overall check.

### Independent programme confidence return

Append `--return-us P` after any output timing option and before
`--proof`, with `0 ≤ P < 20000` and a bridge-enabled build. This
starts another local MXL Reader, not a copy of the staged programme.
At presentation + P µs it tries the original output Grain once. An
expired or unavailable Grain has no JPEG. On success it encodes the
received v210 directly to a 320×180 JPEG. Full byte verification
against the planned angle, stamped edges, correct CLF or actual black
substitution follows the timing sample. This verification still costs
time before the next turn. Neither clock waits for a cue from the other.

`grade.programme.monitor.turn_us` has one `[start, read end, JPEG end,
bytes]` per scheduled output, with times relative to presentation.
Missing means null JPEG end and zero bytes. The monitor passes only
if **every** JPEG is ready before +20 ms. A timely monitor image of
black counts as transport success but programme still fails. The
reverse is possible too. The top-level result requires both. The
inspector adds a seventh lane, aligned with programme on both clocks;
**O** compares a return with the same source's publication. This is
local encoding only, excluding network, decoding and display.

`--return-us START:UNTIL` optionally waits for the current Grain, with
an absolute cutoff in the same presentation tick. The time already
spent waking is deducted. After the cutoff but before the deadline
the reader still makes one immediate attempt. A single number never
waits. The full-resolution monitor shares the early proxy observer's
exact-index validation and one nonblocking recheck of incomplete
slices **only** after a blocking call, within budget. A changed
post-copy header never retries. `wait_until_us` records the cutoff,
`slice_rechecks` the rechecked source positions and `miss_checks`
the first 32 `[source, status]` failures (null status means no attempt
because the tick had expired). Neither the recorder's normal reads
nor the output clock wait for this monitor.

`monitor.slowest` ranks up to 32 received JPEGs by completion offset
(earliest source wins ties). `encode_cpu_us` covers downsampling and
JPEG compression together. With `REPLAY_WINDOW_RUNQUEUE=1`,
`read_wait_us` and `encode_wait_us` report time runnable but off core
inside their respective intervals. Waiting for a future Grain may also
block the reader. An absent counter is unknown. Do not add these times
to wall latency or attribute the remainder to a particular task.

`read_cpu_us` measures thread CPU during the check, including the
MXL copy on success. With `REPLAY_WINDOW_FAULTS=1`, `read_faults`
and `encode_faults` count minor and major thread faults separately.
`monitor.miss_costs` follows `miss_checks` in the same order and
includes only the check interval. An already expired tick incurs
accounting overhead but makes no MXL request. The inspector shows
nonzero faults for these checks and the ranked returns.

Two 350-turn trials starting at +2 ms without waiting missed 39 and
35 of 338 returns despite intact Programme. Starting at +2 ms with a
+12 ms cutoff received all 338 in both trials, p95 ready +8.607 and
+7.750 ms. Starting at +8 ms with the same cutoff also passed, p95
+12.970 and +12.867 ms. With +10 ms injected at each cut, the +8–12 ms
reader got all 13 changed pictures. At +20 ms, all 13 were skipped by
Programme and correctly reported pending at the reader. One separate
+8 ms immediate trial had a +23.023 ms HQ capture despite intact returns.

Initial 350-turn screen (338 outputs, 2 s delay, four HQ and eight
proxy shards, 15 ticks of grade lead, four workers, native JPEG):

| Check phase | Missing | Read p95 | Encode p95 | Ready p95 / peak |
|---:|---:|---:|---:|---:|
| +2 ms | 13 | 1.248 | 5.263 | 8.521 / 9.320 |
| +4 ms | 0 | 5.422 | 3.801 | 12.222 / 12.459 |
| +8 ms | 0 | 2.620 | 2.342 | 12.836 / 13.537 |
| +12 ms | 0 | 0.601 | 2.301 | 14.801 / 16.213 |
| +16 ms | 0 | 0.629 | 2.150 | 18.747 / 19.171 |

Times in ms for available images only. Each output run was intact.
Another +2 ms run missed 35 returns; in 28 cases the check ended
before the publish call returned. Do not infer the exact instant of
visibility from the end of that call. Complete base JPEGs added
6.241 Mbit/s of payload. At +8 ms a T=8 look change passed; injected
20 ms output slips produced 13 missing returns while 40 ms HQ slips
produced 13 received black pictures. These are short synthetic runs.

A five-minute, 10 s delay trial with +8 ms immediate return and
T=8 look revision **failed on one release turn**. 120,000 HQ captures,
29,976 reads, all 15,000 camera JPEG sets, all 14,988 graded programme
Grains and 599 cuts were intact. But on turn 7915 the HQ publisher for
source 7445 finished at +27.601 ms and the programme monitor for source
7415 at +21.364 ms. Camera G's publish took 15.691 ms including 12.321 ms
runnable wait. The monitor had already read the Grain at +10.244 ms,
then took 11.120 ms to encode. No monitor scheduler counter was taken
in that run. A longer wait for publication would not address this miss.
All 14,988 return pictures were available, p95 +12.987 ms, 6.258 Mbit/s.
The first replacement grade had 83.322 ms left before handoff.

When every camera and programme JPEG is available, `desk.with_return`
extends the same FIFO model as `desk.payload_model`. Charge each
camera shard at its actual ready time, and each monitor JPEG on its
**presentation** turn, not when the original camera was sampled. Its
`peak.source` is therefore a release turn starting at the input epoch.
Check one deadline per turn, including camera-only lead-in and
return-only tail. P95 uses this longer series. The 24 Mbit/s synthetic
competitor continues through the tail. Null images suppress this model;
actual black JPEGs count at their measured sizes. **B** on a JPEG lane
selects this model. **K** jumps to the last release on the peak turn,
preferring the return at an exact tie; the queue charges the whole tie.

In a 350-turn run at +8 ms the minimum modelled rates for all JPEGs
inside 20 ms were 62/75/74 Mbit/s for cameras only and 70/82/83 Mbit/s
including return (alone / burst / paced). At 100 Mbit/s with paced
competition, release turn 106 peaked at 17.134 ms: return source 6 ready
at +13.123, 2.591 ms queued and 1.419 ms to send. At 75 Mbit/s both
sharing patterns missed 278 of 438 turns with return. At +12 ms one
JPEG finished locally at +19.089 ms. Even without queueing it reached
+20.200 ms on the 100 Mbit/s model. This run required 122 Mbit/s in
all three cases. A local pass does not guarantee transmission margin.

### Five minutes with a bounded Programme return

Reproduce the load with eight v210 loops (`A.v210` through `H.v210`,
eight frames each), two different supported CLF ProcessLists and the
native JPEG build. The measured run used a 33³ base and 65³ alternate
look. The glibc threshold is local to this experiment.

```sh
cargo build --release --locked -p replay-app --features native-jpeg --example ram_window
REPLAY_WINDOW_RUNQUEUE=1 GLIBC_TUNABLES=glibc.cpu.x86_non_temporal_threshold=1048576 \
  target/release/examples/ram_window 4 15000 --mxl 1472 \
  --offset 1470 --paired-clips loops --hq-phase-us 4000 \
  --proxy-shards 8 --desk-us 2000:12000 \
  --grade 4 base.clf --look 2488:12488 other.clf --revise-after 8 --cancel-drafts \
  --quiet-us 5000 --grade-lead 15 --loan --programme \
  --return-us 2000:12000 --proof 2488 > seven.json
replay-desk --pipeline --window seven.json
```

For 10 s use `--mxl 472 --offset 470`. Keep the report even on a failed
timing verdict. [Inspect a cut and compare clocks](../docs/delayed-production.md#see-what-the-rehearsal-actually-published)
before changing the lead or sacrificing a monitoring lane.

The 30 s delay run starting at +2 ms and waiting until +12 ms passed
all seven local lanes. The same four HQ shards, eight proxy shards,
four grade workers, 15-tick lead and T=8 revision ran for 15,000 input
turns (13,500 fully concurrent). No gaps in 120,000 HQ captures, 29,976
rotating reads or 15,000 camera JPEG sets. All 14,988 final grades,
Programme pictures and independent returns were timely, including all
599 cuts. Source 2488 had 81.206 ms left for the first replacement.
The volatile fixture regenerates delayed HQ; this is not 30 s retention.

| Local stage | Concurrent p99 (ms) | Peak across run (ms) |
| --- | ---: | ---: |
| Camera proxy publish | 4.663 | 11.808 |
| Camera JPEG set | 6.292 | 14.424 |
| HQ publish | 11.756 | 15.133 |
| HQ capture | 11.920 | 15.803 |
| Grade (300 ms budget) | 78.868 | 218.794 |
| Programme publish | 2.553 | 3.930 |
| Programme JPEG | 9.426 | 12.841 |

1,637 successful monitor checks began before the publisher call ended;
10 header rechecks succeeded. For the slowest JPEG (1442), 4.535 ms
of the 9.050 ms read was runnable wait. Its encode took 1.631 ms.
Model minima for all turns under 20 ms were **71/82/86 Mbit/s**
(JPEGs / plus burst / plus paced), vs 63/75/77 without the return.
At 100 Mbit/s the shared peaks were 16.279 and 17.638 ms. At 75 Mbit/s
both competing profiles missed 14,988 of 16,488 turns and the backlog
reached over 18 seconds. Test 100 Mbit/s or more on a real link before
adding desks; this FIFO has no headers, packet loss or decode time.

The nearest local deadline was HQ capture of source 4421 on turn
5893 (4.197 ms spare). Across the 13,500 fully concurrent turns only
two had less than 5 ms spare on any lane. Count a turn once using the
smallest of the seven individual margins; the grade gets 300 ms and
the other six get 20 ms each. This does not add slack between stages.
The closest grade at a cut was the revision itself; outside the two
look boundaries the smallest cut grade margin was 211.092 ms.
The largest Programme and confidence offsets at cuts were +2.961 ms
and +9.799 ms respectively, on different pictures.

### Reading retained camera pictures after capture

For a shorter delay this host can retain every incoming HQ picture
between capture and selection. Replace `--mxl 1472 --offset 1470`
in the seven-lane command with `--mxl 2 --retain-extra 48`. To run
1,500 turns, also change `--look 2488:12488` to `--look 213:313`
and `--proof 2488` to `--proof 213`. Keep the paired clips, two
looks, revision, loan and both JPEG paths enabled.

`--retain-extra E` takes 1–48 ticks. HQ publication stays on the
source clock. Only the capture ring grows, from 16 to `16 + E` slots
per camera. At 48 that is **2,831,155,200 bytes** of picture storage
alone, in addition to the two fixture banks, MXL mappings, reference
pictures, grade pool and results. Check available physical memory
before running. This is a volatile rehearsal using stamped loops.
There is no disk persistence or guarantee that RAM is locked.

At lag 2, read source `s` at turn `s + 2 + 12 + E`; retain the same
camera cycle, look, proof and source indices. With 15 grade ticks,
Programme is due at `s + 30 + E`. At E=48 this gives **1.20 s in
history, 1.56 s to presentation**. Both reads check the first and
last stamps. Grade output is checked against the reference, and
every surviving ring cell is checked byte for byte after the trial.

The last E dispatch turns occur after capture ends. In the initial
350-turn E=16 test, loaning until the end exhausted all grade spares:
sources 333–337 staged black even though every input was present.
History never wrapped again to release them. The first fix copied
the selected angle during those last E turns, keeping both the final
history and the fixed grade pool intact. `replay-window-3` records `retained_extra_ticks`,
`slots_per_input` and `read_drain_us` (slowest shard per final turn).
Each dispatch has a 20 ms limit independent of the grade budget.

After that change, both 350-turn E=16 and E=48 runs passed. E=48
also passed 1,500 turns: 12,000 HQ captures, 2,976 pair-member reads,
512 surviving cells, 1,440 Programme input loans and 48 final copies.
All 1,488 graded outputs and returns arrived on time. The first
replacement had 83.427 ms left, peak dispatch during drain was
5.922 ms and peak publication was 4.614 ms.

For an integrity run, use `--retain-extra 48 --check-reads --paired-clips DIR`.
Before publication the rehearsal snapshots each of the eight frames
for each camera (353,894,400 extra bytes). At dispatch it checks both
four-byte stamps against the requested camera and source tick and
compares the entire interior with the corresponding snapshot. For
a loan it checks the ring cell; for a copy it checks the destination.
A mismatch stops that capture worker before the affected picture can
enter grading. This work is timed, including on the final dispatches.
Afterwards the rehearsal checks each camera's read count against
the entire rotation and that camera's gaps, including any gaps
whose ring cells have since been overwritten.

`verified_read_bytes` counts the checked v210 bytes across both
angles. It excludes absent reads and is null with stamp checks alone.
The inspector reconciles this total with the camera rotation and
capture gaps. A correct total can coexist with missing pictures;
check the combined verdict. The snapshots come from the same fixture
as publication, so this checks transport and retention against those
bytes, without independently authenticating the original footage.

### Choosing the first Grain

The first five-minute E=48 run exposed a startup failure. Shard G/H
began its first publish step 797.484 ms after the planned boundary.
The run captured 119,715 of 120,000 HQ pictures and delivered 29,908
of 29,976 reads. Programme substituted black 34 times, including
cuts at sources 13 and 38. All 14,988 confidence pictures arrived,
including the black substitutions. The last of 44 late HQ publication
turns was source 43. All 22 late proxy sets, eight late camera JPEG
sets, 44 late HQ publication turns and 41 late capture turns occurred
before the first scheduled Programme turn. Looking only at overlap
would have hidden all these input deadline misses.

The launcher had chosen a start 75 ticks ahead while capture workers
could still be allocating histories. Each HQ publisher now signals
readiness after its capture worker has opened the readers and allocated
the rings. Proxy publishers signal after their own setup. Only then
does the launcher choose one common future epoch with the same 75-tick
preroll. Setup failure closes the channels to release waiting workers.
`setup_us` measures from trial entry through sending that epoch, so
slow preparation is visible separately from first-picture timing.
JPEG sampling threads still start during preroll. This handshake is for
a rehearsal where we own the input clocks. A live venue cannot shift
the event to accommodate a late recorder.

Four 1,500-turn E=48 runs after the handshake passed all seven lanes.
Order was stamps, full checks, full checks, stamps. Each full run
compared 16,456,089,600 bytes across 2,976 delivered reads. During
overlap, capture p95 was 11.493 / 12.513 / 12.178 / 11.316 ms in
that order. Keep full comparison optional: it costs memory bandwidth
on the timed path. All four proof triplets, per-picture return JPEG
lengths and verified camera counts matched.

With `--mxl 1 --retain-extra 48 --check-reads --paired-clips DIR
--cut-slip-us 40000`, 350 turns, four HQ shards and the same look
interval, the deliberately late publisher missed both members of its
pair for two turns at each of 13 cuts. All 624 delivered reads passed
comparison (3,450,470,400 bytes); 504 of 512 tail cells survived.
The 26 missing Programme inputs became 26 black frames. The receiver
returned all 338 pictures, including black at sources 213 and 214.

The next five-minute rotating run (`bf7330d`, E=48, full read checks,
15,000 turns, revision at 213 after eight ticks, return at 313) passed.
Setup took 5.623 s before preroll. First HQ publication and capture
finished at +11.559 and +8.907 ms on their respective clocks. Across
the run all 120,000 HQ captures, 15,000 camera JPEG sets, 29,976
reads (165,755,289,600 bytes compared), 14,988 graded outputs and
14,988 returns passed, including all 599 cuts. All 512 final ring
cells matched. The first replacement had 82.205 ms to spare.

| Lane | Overlap p99 (ms) | Full peak (ms) |
| --- | ---: | ---: |
| Proxy | 3.908 | 13.170 |
| Camera JPEG | 5.746 | 14.439 |
| HQ publish | 12.198 | 15.722 |
| Capture including reads | 13.040 | 17.107 |
| Grade (300 ms budget) | 77.017 | 217.795 |
| Programme | 2.649 | 7.147 |
| Return JPEG | 9.492 | 16.107 |

The final 48 dispatches peaked at 6.190 ms. The tightest margin was
2.893 ms at capture source 14,050. Setup time includes reference
grading as well as allocating the rings. This run tested both the
handshake and full read checking; the timing change cannot be
attributed to one factor alone.

### Keeping both reads on one pair

Use `--retain-extra 48 --check-reads --read-pair GH --paired-clips DIR`
to keep the G/H pair active. AB, CD and EF are also supported. With
four HQ shards this keeps both reads on the same capture worker for
the entire run. All eight cameras still publish, capture and deliver
proxies. The Programme camera alternates at the existing cut times:
G for sources 0–12, H at 13, G at 38 and so on. Omitting `--read-pair`
retains the original rotating schedule.

`read_cycle` lists the eight successive Programme choices; both
members of each adjacent pair are read. Check that the reported
per-camera grade counts agree with the cycle, and that only a gap
on the selected angle affects Programme. This stresses a capture
worker and its memory traffic. A drive still needs its own concurrent
write and read qualification.

All four 350-turn trials with full read checks and the same revision
passed. Each delivered 676 reads, 338 Programme pictures (163 from
the first camera, 175 from its partner) and 338 confidence returns.
Capture peaks for AB, CD, EF and GH were 15.234, 14.314, 14.210 and
13.340 ms. These are short checks of the routing and verification
paths. With GH, lag one and 40 ms HQ cut slips, all 13 cuts failed
as intended. The proof at source 213 showed G followed by two black
frames; the inspector reported 26 black among 338 MXL readbacks.

### Holding an early mark through repeated wraps

`--retain-extra 48 --check-reads --hold-first --paired-clips DIR`
uses the recorder's `Residency` state machine for every Flow. For
fixed pairs put `--read-pair GH` before `--hold-first`. The rehearsal
completes transfers synchronously in RAM. The capture destination
and delayed read come from the allocated physical slot in each
request. The storage layer sees ticks and byte slots; fixture checks,
grading and camera selection stay in the application.

After the second capture, each camera with both pictures committed
protects sources 0 and 1. Each protected picture is copied on initial
selection to avoid pinning a grade spare indefinitely. With E=48, the
same 64 slots per input now cover two protected and 62 rolling
pictures. Reads still occur 60 ticks after capture. After the last
dispatch, re-read the protected pictures and the surviving rolling
window, compare with the expected bytes, then release the holds.
`replay-window-4` records the successfully verified cameras in
`held_camera_mask` (A is bit zero); `verified_tail_slots` excludes
the protected prefix. Missing either early picture prevents protection
of that camera. No partial span is presented as a complete mark.

Each fixed pair passed the 350-turn test with 16 protected pictures,
496 ordinary tail pictures, 676 delayed read checks and 338 on-time
Programme pictures. Each run loaned 288 inputs and copied the first
two and last 48. With GH and the same 40 ms slip injection at lag one,
all 16 protected pictures remained intact while eight rolling tail
positions were absent. The inspector must still reject that run:
26 black pictures reached Programme.

A five-minute rotating run protected all 16 early pictures through
15,000 capture turns. All 120,000 captures, 29,976 delayed reads
(165,755,289,600 bytes compared), 14,988 Programme pictures and
confidence returns passed, including 599 cuts. Peak HQ publication,
capture, Programme and return took 17.486, 16.266, 3.914 and
15.663 ms. All 496 rolling tail pictures also matched.

### Replaying captured HQ during ongoing recording

`--mxl 2 --replay-at 1500 --retain-extra 23 --check-reads --paired-clips DIR`
inserts a half-second replay at the 30-second mark. Use 500 for ten
seconds. Include grading, Programme and the independent return reader.
The start is measured from the first input Grain, in 50 Hz ticks.
Require a replay age of 500–1500 ticks inclusive, at least one subsequent turn after the
insert, and 13–23 extra ticks. This mode replaces `--hold-first`.
With 23 extra ticks each camera has 25 protected and 39 rolling
slots. The 25 protected pictures are actual MXL captures from the
stamped eight-picture fixture loop. This demonstrates the age of a
short replay; continuous 30-second retention remains untested here.

At lag two, lead 15 and E=23 the normal Programme delay is 53 ticks.
For a start at 1500, output indices 1447–1471 use captured pictures
0–24. Programme then resumes at picture 1472. The camera cycle, CLF
interval, revision and proof arguments use output indices throughout.
The original picture index selects the stored bytes and expected
stamp. The independent monitor checks the graded picture including
both transformed edge rows. Its `replay` evidence records the first
scheduled output Grain and triples of output Grain, zero-based camera
and original picture index for each verified, unsubstituted return.
The report is unauthenticated.

#### Scripted angle change

Use `--replay-at 627:127 --replay-cut B:7:F --retain-extra 23
--check-reads --shared-clips DIR` with lag 2 and lead 15. The
script takes B for seven pictures (127–133), then F for eighteen
(134–151). `--proof 581` centres the three receiver pictures on
the change. Either angle can be any camera A–H. Require distinct
angles and 1–24 pictures before the change. Fixed read pairs and
cut-slip injection are excluded. The regular rotation continues
outside the insert. During it, each turn still requests two reads:
the chosen camera and its adjacent partner.

`replay-window-7` adds `grade.replay_cut`, an array of output start
ordinal, first camera, change ordinal and second camera, with camera
indices starting at zero. The base cycles describe ordinary running
video. The override changes only camera choice, preserving the
original source timestamps, look schedule and publication time.
The rehearsal programs this choice before capture. It does not
measure live command admission.

At 10 seconds old, B:7:F, C:1:D and G:24:B passed all 715
presentations and returns, including the first and last possible
internal cut positions. Each made 1,430 full-picture reads. B:7:F
at 30 seconds also passed (1,715 outputs, 3,430 reads); all three
proof JPEGs and the 25 replay JPEG lengths matched the shorter run
(407,228 bytes for the insert). B:7:F replaced the scheduled cut at
588 with changes at 574, 581 and 599 in the shorter run.

H:14:A reproduced the existing angle schedule, including the cut at
588. All HQ and Programme checks passed, but **two camera proxy
samples failed**. G at 88 and B at 722 published at +13.496 and
+12.175 ms after spending 7.861 and 4.305 ms runnable during render.
Both missed the +12 ms sampler limit. Neither was in the replay.

To test an incomplete mark, add `--omit-hq F:127` immediately
after `--replay-cut B:7:F`. This skips publication of one production
Grain within the recorded interval while the proxy path continues.
Capture still attempts its normal exact-index read. The optional
`omit_hq` pair is `[camera_index, original_source]`; the observed
capture mask must confirm the omission. Any omitted HQ fails the
combined verdict, including a camera that never goes to Programme.

With B:7:F and the mark at 127, five isolated omissions all failed
combined acceptance as intended. Each had 727 complete camera JPEG
sets, 715 Programme returns and zero refused grades. The first F127
attempt also suffered unrelated startup faults (including six
incomplete camera sets and 16 late capture turns); the row below is
its isolated repeat.

| HQ omitted | Checked reads | Verified replay returns | Black pictures |
|---|---:|---:|---:|
| F127 | 1,412 | 7 | 18 |
| B151 | 1,423 | 18 | 7 |
| E151 | 1,411 | 25 | 0 |
| H130 | 1,430 | 25 | 0 |
| F140 | 1,411 | 7 | 19 |

F127 precedes F's edited portion but invalidates its entire mark.
E151 removes the partner for 18 F pictures and one ordinary read;
Programme uses F so all replay pictures remain. F140 also loses
one ordinary F picture. H130 affects neither selected pair. Only
black substitutions changed return JPEG lengths against the clean
run, and unaffected proof JPEGs matched byte for byte.

#### Replacing an angle decision before dispatch

`--replay-cut H:14:A --recut B:7:F:1` requests a new cut one tick
before the first read of the insert. Notice is 0–25 ticks; zero
tests rejection at the deadline. The rehearsal scripts the request,
then an independent thread actually makes the decision on the MXL
clock. A camera becomes eligible only after its capture owner has
confirmed a complete storage hold. Both requested cameras must be
eligible. A late or ineligible request preserves the old plan.
The first shard to dispatch an affected picture closes any undecided
request. The other shards, grade checks and receiver use that decision.
The look revision remains independent and can occur after dispatch.

If both edits start with the same camera, the deadline moves to
the earlier of their two angle changes. For example, with a 50-frame
insert and lead 15, `--replay-cut B:49:F --recut B:49:A:1` requests
the change 32 ticks after replay entry. Only the last picture changes.
Extending the opening angle must still be decided before the old
change is dispatched. Both requested cameras need complete holds
even when only the final picture differs.

`grade.recut` reports `first_change` (the first affected output
ordinal), previous and requested camera/change/camera
triples, notice, the held mask observed at decision, start and
finish offsets from the request tick in microseconds, and outcome.
`grade.replay_cut` is the effective schedule. A nonzero-notice
decision finishing at or after dispatch fails the timing check even
if every output picture succeeds. An intentional zero-notice refusal
is expected. No network edit latency is included.

The measured replacement of H:14:A with B:7:F left 19.943 ms
before dispatch at one tick's notice and 499.934 ms at 25 ticks'
notice. At zero notice the request was refused, keeping H:14:A.
An omitted F127 also kept H:14:A. With H130 absent instead, the
replacement was admitted with 19.932 ms spare. All five runs
delivered every Programme picture and return. The effective
schedules matched the corresponding pre-scripted proof JPEGs and
all return lengths. The two omissions still failed combined capture
acceptance. These are individual observations on the local host.

With 50 pictures, changing only the last camera from F to A was
accepted 640.063 ms after scheduled entry with 19.937 ms left to
dispatch. Moving the same B→F cut from picture 176 to 144 took
effect with 19.937 ms spare. Moving the cut later kept all 49
opening B pictures. A deliberately late request and one that needed
an unheld F mark both preserved B:49:A. All six trials returned
715 Programme pictures; F176's omission failed capture as expected.
The first 17 return lengths matched across all variants, and each
complete sequence matched the corresponding effective edit.

#### Mark selection

`--replay-at TURN:SOURCE` selects 25 consecutive pictures starting
at SOURCE. TURN remains relative to the first input. The age in
ticks is TURN minus SOURCE. For example `627:127` protects pictures
127–151 across a 64-slot ring wrap and presents them ten seconds
after capture. `1627:127` presents the same mark after 30 seconds.
Nonzero marks use `replay-window-6` with `replay_source` alongside
the output ordinal `replay_start`. The range is scripted in advance.
The recorder admits each camera's hold only after checking the
complete interval. The first implementation copied Programme inputs
before the start of the mark to protect the spare pool.

`--replay-at TURN:SOURCE:LENGTH` can protect 2–50 pictures. For
lengths other than 25, specify the camera change with `--replay-cut`.
For example `627:127:50 --replay-cut B:17:F` presents B127–143
then F144–176. At 50 Hz this is a one-second mark, ten seconds old.
The original rotation continues outside it. `replay-window-8` uses
`grade.replay_len` for the actual duration. The report keeps the
same three-picture proof size.

`--replay-at 627:127:12 --replay-speed quarter --replay-cut B:17:F`
holds 12 pictures per camera. It schedules 48 separate Programme
Grains. B131 appears on output 17, then F131 on outputs 18–20
(counting from one). The original timestamp remains the same across
that cut. `--replay-speed half` presents each timestamp twice.
Both speeds require a cut and allow up to 50 original pictures. The
10–30 s age constraint applies at entry; age grows during playback.
`replay-window-9` and `replay-window-10` report `grade.replay_len` in recorded pictures
and `grade.replay_repeats` as 2 or 4. Cut and recut offsets, look
changes and proof positions count output ticks. Sampling reuses the
original camera JPEG for each identical camera and timestamp. Each
presentation still requests both held HQ reads, grades independently by default
and verifies the return against its selected camera, timestamp and
look. This rehearsal uses frame repetition without interpolation.

For more than 50 presentations the writer uses `replay-window-10`.
Fifty originals occupy the same retained space at every speed. They
produce up to 100 half-speed or 200 quarter-speed output Grains.
Allow room for the return to the running feed after the last repeat.
In the camera and return sequences only, `=` means the immediately
preceding nonempty JPEG is repeated. A camera reference requires the
same camera and timestamp. A Programme reference requires byte
equality after independently reading and encoding both Grains. A gap
is always null and breaks the chain. The three-picture proof remains
self-contained. These references only reduce saved report size;
link calculations still include every measured JPEG.

With 50 originals at 10 seconds of age, half speed passed with
100 presentations. At quarter speed, changing B:199:A to B:197:F
with one tick of notice passed at 10 and 30 seconds. The last
original was seen once on B and three times on F. In the two
927-turn trials at 10 seconds, the 200 camera samples and 200
independent return JPEGs matched across sharing off and on. The
shared run reused 145 grades; final render and transfer CPU fell
from 8.161 to 3.626 seconds. Both delivered 1,830 checked HQ reads
and 915 outputs and returns. Moving the cut to 50 and the revised
look to 46 also passed.

Withholding F127 HQ refused the F recut and retained the B to A
edit. A one-tick proxy stall on F176 instead left three camera
positions empty. Both failed combined acceptance while delivering
all 915 Programme outputs and independent returns on time.

The five-minute 30-second-age quarter-speed trial **failed**
combined acceptance. All 120,000 HQ captures, 29,976 reads and
14,988 Programme outputs and returns were present. All 200 replay
images survived, with 145 shared grades and 594 cuts overall.
The recut was accepted 3,600.063 ms after scheduled entry. But
36 proxy samples were missing in the first eight sets, two HQ
publication turns were late and 20 complete capture turns were
late. The slowest capture finished at +36.279 ms on turn 55.
Its two steps recorded 1,663 and 789 major faults with zero
measured runnable wait. All 32 ranked capture turns recorded
faults. Even with private writer prefault enabled, publisher turn
1 reached +22.276 ms with 1,106 and 1,004 major faults on E/F.
Touching pages ahead of time does not guarantee residency.

`setup_memory` samples Linux `MemAvailable`, process `VmRSS` and
`VmSwap` in KiB after the camera workers report ready and before
choosing an MXL epoch. Missing readings are null. Set
`REPLAY_WINDOW_MIN_AVAILABLE_MIB=1024` to require, for example,
1 GiB of estimated available host memory and zero swapped private
anonymous memory at that instant. Missing admission readings also
refuse the start. This check cannot detect every swapped shared
page, reserve memory, or predict subsequent pressure. Keep the
separate preflight capacity check before allocating any rings.

The Programme Flow, private handoff and readback buffers, monitor
picture buffers and replay JPEG slots are now allocated before
this check. `REPLAY_WINDOW_PREFAULT=1` also touches all four fresh
Programme slots before opening its local reader. Each grade worker
must confirm its placement, priority and picture buffer setup.
The independent observer still opens its own reader and warms its
encoder on its own thread during preroll. The guard cannot account
for all subsequent allocations. The publisher rejects a missing or
duplicate handoff, and a skipped tick consumes its handoff.

Before / after / after / before at 900 turns with prefault enabled,
the slowest of the first four Programme publications was +4.303 /
2.460 / 2.512 / 5.115 ms. The corresponding return JPEG peaks
were +15.704 / 8.151 / 6.859 / 13.840 ms. RSS at admission rose
from 5,383 to 5,477 MiB and setup took 2.706 / 3.281 / 2.837 /
2.712 seconds. All four trials passed with matching replay images.
A fifth run with prefault off also passed (+6.536 / 14.326 ms).
An excessive minimum refused the prepared Programme run without
releasing an epoch or leaving a temporary MXL domain.

With B:17:F at half speed, the cut landed on the second presentation
of picture 135. The 727-turn trial delivered all 715 outputs and
returns but failed capture turn 157: C/D finished at +30.269 ms
with 2.819 and 9.204 ms of measured runnable delay. Moving the cut
one tick later with one tick of notice passed. A zero-notice request
kept the original cut and also passed. At quarter speed B:17:F
passed with 51 slots per camera. A one-tick F131 proxy stall removed
the three F131 input samples while the B131 sample and all 715
Programme returns survived. Omitting F138 HQ instead produced 31
black insert positions and one ordinary black picture. A 30-second
quarter-speed trial changed the edit to B:47:A and passed all 3,430
reads and 1,715 presentations. Matching angle, timestamp and look
gave identical JPEGs across repeats in these runs.

`--replay-speed quarter --share-grades` tests reuse during a slow
insert. A later final request may join a render still in progress
for the same original timestamp, camera and ProcessList. There is
one production Flow per camera and two immutable looks in the
rehearsal. Drafts never join. An earlier deadline never joins a
later one. On contention or after the batch closes the worker
renders independently. Capture, dispatch, both full-picture reads
and the grade admission reserve are unchanged.

At most three requests can join. Each keeps its input permit until
verification. The worker copies the verified result into a spare
before it offers the first result. It checks and offers each repeat
separately, swapping the spare on the last one. Four workers reserve
22,118,400 additional bytes. `grade.shared_grades` lists each
`[repeat_output,render_output]` pair. `grade.replay_work` records
`[output,cpu_us]` for each completed final render or repeat transfer;
`grade.repeat_copy_cpu_us` adds the initial copies into the spares.
These counters exclude verification, drafts and queueing. All
publication deadlines and the independent MXL return checks still
apply.

Eight 727-turn trials (off / on / on / off per speed) passed. At
half speed 24 of 50 presentations joined another render. Total
final render and transfer CPU including spare copies fell from
2.131 / 2.250 to 1.414 / 1.489 seconds. At quarter speed 32 / 31
of 48 joined and CPU fell from 1.934 / 2.057 to 1.012 / 0.970
seconds. Peak RSS grew by about 21 MiB. Within each speed, camera
and Programme proof JPEGs, replay images, verified camera counts
and the complete sequence of return sizes matched. Worst insert
completion times overlapped: 217–240 ms without sharing and
211–223 ms with it. Keep the deadline reserve.

Two five-minute quarter-speed trials each delivered 120,000 HQ
captures, 29,976 checked reads, 15,000 complete camera sets and
14,988 verified Programme outputs and returns across 600 cuts.
At 30 seconds of replay age the recut B:47:A to B:45:F changed
the camera between repeats of the last original. The shared run
accepted the change 560.065 ms after entry with 19.935 ms spare.
It reused 29 final grades; CPU for the 48 presentations including
the extra copies fell from 1.925 to 1.011 seconds. The worst
complete capture turn took 16.383 / 16.171 ms respectively.
All 48 input and return JPEGs matched between trials. Separately,
moving the angle change from 17 to 19 while changing look at 6
preserved matching evidence with 33 shared grades.

With 23 extra ticks the 50-picture trial allocates 89 slots per
camera, 1,105,920,000 more bytes total than the half-second trial.
The first 14 ordinary dispatches within the mark happen before its
last capture. These use copies: a rotating loan might need its
spare until eviction, then be pinned by the hold. Once the complete
mark is confirmed, the last 36 ordinary and all 50 replay pictures
can use immutable loans. This leaves compression and editorial
decisions outside the residency engine.

The 10 and 30 second trials of this one-second insert passed all
715 and 1,715 presentations respectively, with 1,430 and 3,430
full-picture reads. Peak RSS was 5,942 and 5,946 MiB. A timed
replacement of H:49:A with B:17:F also passed; all three runs
matched the three proof JPEGs and all 50 return JPEG lengths
(805,109 bytes per insert). Lengths 2, 36 and 37 passed, including
the transition from zero to one early copy. With B176 deliberately
omitted, all 17 B positions went black while all 33 F pictures
and all 715 confidence returns arrived. No grade was refused.

A five-minute run then held 12127–12176 for playback at turn 13627,
replacing H:49:A with B:17:F one tick before dispatch. The decision
left 19.941 ms spare. All 120,000 HQ captures, 29,976 verified reads,
15,000 camera JPEG sets, 14,988 Programme pictures and independent
returns passed, including 600 angle changes. The first revised grade
had 80.544 ms left. The last capture attempt peaked at +15.144 ms
and the full capture turn at +16.191 ms. Only camera sampling had
a wider +2 to +14 ms window; Programme sampling stayed at +2 to
+12 ms. Peak JPEG completion was +12.944 ms for cameras and
+12.933 ms for Programme. This single pass cannot attribute the
improvement to the extra sampling budget.

`--capture-first` after the HQ phase options is a separate experiment
for four two-camera shards. Each owner finishes both capture attempts
before starting either retained read. The default interleaves the
capture and read of each camera. Both modes use the same two reads,
clock, slots and deadlines. With `capture_finish_us.capture_first`
set, `through_us`, `step_cpu_us` and `step_runqueue_us` each have
four entries in order: capture left, capture right, dispatch left,
dispatch right. An unselected angle still has a dispatch check but
no `read_start_us`. Ingest is measured at the second capture and
the turn ends after the second dispatch. Publication is unchanged.

Ten 1,627-turn trials held 1027–1051 and presented B:7:F at 1527,
with camera sampling at +2 to +14 ms and independent Programme
sampling at +2 to +12 ms. Each passed 3,230 checked reads, 1,627
camera sets, 1,615 outputs and 1,615 returns. The three camera and
Programme JPEGs and all return sizes matched within each comparison.

With HQ publication at +4 ms, the capture wake order was 4, 3, 2,
2, 3, 4 ms. Each pair contributed 3,148 concurrent turns:

| Capture wake | Capture turn p95 | Camera JPEG p95 | Return JPEG p95 |
|---|---:|---:|---:|
| +4 ms | 12.315 ms | 5.132 ms | 8.606 ms |
| +3 ms | 11.976 ms | 6.422 ms | 10.228 ms |
| +2 ms | 11.805 ms | 8.433 ms | 10.933 ms |

Keep +4 ms aligned. The modest capture improvement at +2 ms cost
3.301 ms at the camera JPEG p95 and 2.327 ms on the return.
At +4 ms, interleaved / capture-first / capture-first / interleaved
reduced the median last capture check from 11.223 to 10.638 ms
with capture-first, but its peak rose from 13.967 to 15.341 ms.
Full-turn p95 was 12.232 versus 12.260 ms. Keep interleaving as the
default; this host showed no repeatable overall timing benefit.

The combined FIFO model needed 72 Mbit/s to finish within 20 ms,
82 with a 24 Mbit/s outgoing burst and 83 with paced output.
At 100 Mbit/s the respective peaks were 15.388, 16.271 and
17.123 ms, excluding network transit, decoding and display.

When `--desk-us` and `--proof` are both set, the sampler swaps out
the three corresponding camera JPEGs and the selected originals for
the replay sequence after accounting for their bytes. Sampling
precedes the recut decision, so both candidate edits are included.
Reserve one spare per unique camera and original timestamp before
the epoch: at most 100 × 256 KiB for a replay and three more for
proof positions outside it. Once the
decision is final, only the selected camera samples are included in
`grade.programme.proof.inputs`. Each label records the camera index,
original Grain index and `[Source, HQ Flow, proxy Flow]` UUIDs. The
desk checks these against the rehearsal identities, effective edit,
original timestamps and proxy gap masks. The images are unauthenticated.
A null input means no JPEG was sampled for that camera. It makes no
claim about the HQ read or the Programme receiver.

`grade.programme.proof.cameras.samples` holds
`[camera, original Grain, JPEG as base64 or null]` in effective
replay order. The desk checks the camera against the final cut,
the timestamp against the original mark and missing samples against
the camera JPEG gap masks. If the combined report exceeds the size
limit, the camera sequence is omitted before the return sequence.

With a retained insert and `--proof`, the independent monitor keeps
the actual JPEG at every replay position. After verifying the
received HQ bytes it swaps the JPEG destination for a preallocated
spare (up to 50 × 256 KiB). Missing returns leave nulls, including
when Programme readback succeeded. Received black retains its own
JPEG. After the monitor and publisher stop, the report encodes the
sequence as `grade.programme.monitor.images.jpeg_base64`. If it
would take the report over 4 MiB, `images` becomes
`{"omitted":"report_limit"}`. The desk checks sequence length,
presence, individual byte counts and 320 × 180 JPEG decoding. As
with the three-picture readback, this does not authenticate pixels.

With the monitor sequence enabled, one five-minute 30-second trial
changed only the last angle from F to A, 640.061 ms after replay
entry. It delivered 49 B pictures and the final A with 19.939 ms
decision margin and 226.229 ms render margin on A. The 50 retained
JPEGs totalled 707,483 bytes. All 120,000 captures, 29,976 checked
reads, 14,988 Programme pictures and returns and 600 cuts survived.
**Combined acceptance failed**: publishers finished late on ticks
0–4, 11 camera samples were missing across ticks 2–5, and five full
capture turns finished late between ticks 35 and 48. The worst
publisher reached +31.592 ms. Both steps used over 11 ms of thread
CPU with zero recorded run queue delay. Last capture attempts stayed
within +18.422 ms but the longest full turn reached +24.706 ms.
The early concentration alone does not establish a cause.

The repeat with page counters and selective references passed
all five minutes, including 15,000 complete camera sets. Last
capture attempt peaked at +14.864 ms, complete turn +15.754 ms,
Programme +6.952 ms and return +14.331 ms. The last cut had
19.941 ms decision margin and 222.616 ms render margin. All 50
return JPEGs totalled 707,483 bytes, and the original camera JPEGs
added 694,331 bytes. The three slowest publisher turns (4, 3, 2)
each recorded 1,350 minor faults on **each** camera of the winning
pair, with zero major faults and zero measured runnable delay.
That count matches the number of 4 KiB pages in one v210 picture.
None of the 32 slowest complete capture turns recorded a page fault.
These counters were absent from the earlier failed trial.

Preflight now computes graded fixture bodies only for reachable
camera and bank positions. Include both possible cuts until the
recut decision is settled. Include all output ticks for the base
look, since drafts can precede revisions. Continue verifying the
changing edge rows on every picture. `grade.reference_pictures`
reports the number of base and alternate reference bodies.

In a 727-turn full / selective / selective / full comparison,
the B:49:F → B:49:A request needed all 64 base pictures and ten
alternate bodies (eight B positions and one possible ending each
on F and A). Peak RSS was 5,962 / 5,677 / 5,677 / 5,962 MiB.
Setup took 5.255 / 3.458 / 3.461 / 5.331 s. All four passed.
The camera and return sequences, the three readbacks, every return
length and the verified camera counts matched. This saves rehearsal
setup work; it does not reduce the number of live grades.

`--shared-rows DIR` exercises a longer synthetic motion loop.
Each `A.rows` through `H.rows` contains 50 packed 1920×180 v210
pictures in time order (5,120 bytes per row, 46,080,000 bytes per
file). The publisher repeats each row six times to prepare the next
full picture before release. It stamps one 1920×1080 buffer and
shares it with the proxy producer. Three preallocated buffers per
angle cover the active, queued and next inputs. This adds 132,710,400
bytes of scratch across eight angles. No scaling takes place in
the recorder or storage engine.

The immutable reference snapshot uses the compact rows. Since
these CLF transforms are scanline-local, preflight can grade one
reference row per group. Read, render and independent return checks
still compare every repeated row, treating the changing stamps
separately. Live grades process all 1,080 rows. The local desk lab
accepts only its original eight-picture `--bank` format; use saved
camera and return samples to review the longer loop.

The motion test used archive JPEGs 500–549 for wide, isolation,
overhead, corner, baseline, backboard, right and tight. All 400
input pictures were distinct before stamping. The held second
started at source 100, so none of its 50 positions wrapped within
the mark. A one-tick recut from B:199:A to B:97:F switched angles
between repeats of original 124. Both 900-turn trials (sharing
off and on) passed with 7,200 captured HQ pictures, 1,776 full
reads, 900 complete camera sets and 888 Programme outputs and
returns each. Sharing reused 133 of 200 final grades and reduced
render plus transfer CPU from 8.514 to 3.379 seconds.

The 30-second entry passed all 1,900 turns, 3,776 checked reads
and 1,888 outputs and returns. All 200 camera and return positions
matched the 10-second edit byte for byte. Each sequence contained
51 distinct pictures, including both angles of source 124.

Pausing F124 proxy production for nine ticks removed 35 camera
positions from the insert. Withholding F100 HQ instead refused the
recut and kept the original B to A edit. Both deliberately failed
combined acceptance, with all 888 Programme outputs and returns.
These two cases used a byte-verified read-only fixture cache in
place of tmpfs to keep the preflight memory reserve. All capture
and replay storage remained volatile.

The five-minute motion run with a 30-second replay entry **failed**
the combined deadline. G/H turn 2,406 finished at +20.778 ms,
including 8.167 ms of runnable wait on the first transfer. The
latest ingest attempt across the run finished at +19.635 ms.
None of the 32 slowest capture turns recorded a page fault.
All 120,000 HQ pictures, 29,976 reads, 15,000 camera sets and
14,988 Programme outputs and independent returns were present.
Programme peaked at +6.529 ms; return JPEGs peaked at +14.280 ms.

Moving the mark to 12,100 preserved the 50-picture loop phase but
changed the source stamps. The encoded sequences differed in 23
camera and 17 return entries compared to the mark at 100. Decoded
differences were confined to the top-left and bottom-right 8×8
JPEG blocks. The full HQ comparisons included the actual stamps.

`REPLAY_WINDOW_VIEW_PARTNER=1` lets the second read in each pair
compare its entire picture in the retained slot. It requires
`--check-reads`. The verifier completes before returning the slot,
and no reference escapes the read callback. `partner_views` counts
actual comparisons, excluding missing pictures and incomplete marks.
The Programme reader keeps the same loan and spare rules. The
default copies the partner picture to a separate destination, which
better represents a consumer needing its own buffer. Neither mode
measures a second asynchronous playout.

In copy / view / view / copy trials of 900 turns, p99 complete
capture fell from +16.668 / 16.575 to +15.119 / 15.399 ms. Both
view trials avoided copying 4,910,284,800 bytes (888 pictures).
All four passed, with matching edited images and 1,776 full
comparisons apiece. Whole-process CPU did not consistently improve.
With E100 withheld, the other 785 partner reads still compared in
place. All 103 requests for E during F's part of the insert were
excluded. Programme and all 888 returns survived; combined
acceptance failed as required.

With `--share-grades`, `REPLAY_WINDOW_KEEP_GRADE=1` keeps one
additional 5,529,600-byte spare. When a verified batch has followers
and more repeats may arrive, the worker swaps its saved copy into
the spare after offering the leader. A later worker can borrow it
only for the same camera, original and look. Each output still has
its own permit, transfer, verification, offer and deadline. A busy
slot leaves normal grading in force. `grade.cached_grades` lists
the subset of shared outputs served from that spare.

In off / on / on / off trials, final replay render and transfer
CPU was 3.304 / 2.976 / 2.970 / 3.462 s. Seven and nine late
arrivals used the spare. All 200 replay positions matched. The
first baseline failed before the insert: output 103 was refused
with `inputs_held`, and the independent return confirmed black.
The other three passed. With a look change at output 98 just
after the cut at 97, both runs passed with matching samples;
12 reused the spare, reducing CPU from 3.209 to 2.776 s.

**Two cuts in the held second.** At quarter speed B:97:F:151:H
passed at both 10 and 30 seconds. The camera and return sequences
matched across both ages, with 52 distinct returns in 200 outputs.
B:97:F:99:B showed two views of the same timestamp in the order
B/F/F/B, with identical results with and without the retained grade.
Omitting H100 excluded the entire H mark and produced black on the
last 49 outputs. A nine-tick F124 proxy stall in the B/F/B edit
affected only the two F presentations. The independent monitor
received all 888 outputs in both fault trials.

At normal speed A:1:C:49:H delivered all 50 distinct replay
pictures, but C/D capture turn 351 took +22.523 ms with 9.476 ms
of runnable wait. This failed combined acceptance before replay.
One earlier startup refused admission with 1,382,940 KiB of
anonymous memory swapped; no epoch was issued.

**Returning loan spares before a hold.** When a mark begins at
100, ordinary dispatch switches from early loans to copies for
100–113 while waiting for the full mark. A loan that finished
during this interval could leave a spare reserved until wrap.
The capture owner now checks for completed loans on that camera
during the copy interval too. A single-spare test forces refusal
while the original is leased and verifies admission immediately
after release, preserving the original bytes.

Before / after / after / before returned 84 / 87 / 87 / 83 of
100 early spares before wrap. All four runs and a fifth with
partner views and retained grades passed 900 turns, 1,776 full
reads and 888 outputs and returns, with matching replay evidence.
The baseline refusal at 103 did not recur in these comparisons,
so these runs alone cannot establish a reduction in failure rate.

**Changing the third shot during replay.** With the first two
shots B:97:F unchanged, replacing the last A at 199 with H at
151 took effect 2,680.068 ms after scheduled entry, 19.932 ms
before the first changed dispatch. All 200 camera samples and
independent returns matched the preselected B:97:F:151:H edit.
Zero notice kept the old schedule. Omitting H100 also kept it:
the complete H mark was unavailable, even though the new shot
would have started on H137. Both preserved 888 Programme outputs
and returns. Only the omission failed aggregate acceptance.

With an H137–139 proxy stall the incoming angle lacked camera
samples at positions 151–159, but all 200 replay returns matched.
This run also had failures outside the insert: seven missing
returns at output ordinals 748–754, E/F proxy gaps, missing F804
and E/F805 HQ, nine late publisher turns and eight late capture
turns. The +35.114 ms G/H capture at 799 included 21.212 ms of
runnable wait and no recorded page faults. The later burst is
separate in time from the injected three-tick stall.

Repeating the stall with the default queue lost H140 as well:
the queue was full, extending the gap from nine to 13 replay
presentations. With `REPLAY_WINDOW_LATEST_PROXY=1` the camera
returned at H140. Both repeats failed combined acceptance on
the missing samples and preserved all 888 Programme outputs and
returns. The 200 replay returns matched the unstalled edit.

**Immutable motion references.** With `--shared-rows` the
publisher only stamps its expanded scratch frames. The full-read
checker now shares the original row bank through immutable leases,
saving 400 × 921,600 bytes. Publishers that stamp their source in
place still need separate snapshots. In before/after/after/before
trials at 900 turns, admission RSS was 5,468 / 5,116 / 5,116 /
5,468 MiB. All four passed 9,820,569,600 bytes of read comparisons
and 888 Programme outputs and returns. All 200 replay camera and
return samples matched the scheduled three-shot trial even though
the final shot was chosen during playback.

**Five minutes with three shots.** The scheduled B:97:F:151:H
quarter-speed insert entered 30 seconds after original 12,100.
The 89-slot RAM history per camera protected 50 originals and
continued rotating 39 slots. All 120,000 HQ captures, 29,976
full-picture comparisons (165,755,289,600 bytes), 15,000 camera
JPEG sets and 14,988 Programme outputs and returns passed. Half
the comparisons used synchronous partner views. The 200 insert
positions matched the 10-second trial outside the two stamp blocks
in both camera and return images. Of 144 shared renders, seven
used a saved grade. Final render and copy CPU was 3.078 s.

Ingest peaked at +18.368 ms; complete capture p99 was +14.834 ms
and maximum +18.833 ms. The slowest C/D capture included 6.396 ms
of runnable wait. No faults appeared in the 32 ranked capture or
32 ranked publication transfers. Programme peaked at +5.580 ms and
the independent return at +14.862 ms. This used the preselected
mark and the immutable row fixtures, with no disk traffic for the
recording. Only the selected second survived the 30-second wait
on all angles.

**Speed changes within a retained mark.** A 25-picture replay
used five normal-speed originals, 15 at quarter speed and five
at normal speed. The middle 60 outputs were F. A one-tick recut
replaced the final four F outputs and one A output of the previous
plan with five H outputs. The 10- and 30-second trials and an
independently rendered baseline matched all 70 camera and return
JPEGs. Sharing avoided 44 and 45 renders; final render plus copy
CPU was 1.161 and 1.234 s versus 2.783 s independently. The first
10-second shared trial failed combined acceptance: the JPEG batch
on turn 174 finished at +38.283 ms and D176 arrived at +17.522 ms
after a proxy miss at +16.905 ms. All 788 Programme
pictures and independent returns survived.

Zero notice and missing H100 both preserved the previous edit.
Delaying F119–121 removed four F119 presentations from the camera
evidence. H120 was present immediately after the cut; it cannot
establish F recovery. A B/F/F/B cut on original 105 preserved the
two different angles on that timestamp. A half-speed middle section
instead gave 40 outputs with 15 shared renders. These are volatile
rehearsals with repeating fixtures and scripted edits.

The five-minute mixed-speed repeat with a 30-second entry passed
120,000 HQ captures, 29,976 full comparisons (165,755,289,600
bytes), 15,000 complete JPEG sets, 14,988 Programme pictures and
14,988 independent returns. Peak ingest was +17.953 ms, complete
capture +17.976 ms, Programme +10.246 ms and return +15.989 ms.
There were no refusals, black pictures, skips or late publications.
The last shot changed with 19.924 ms remaining before dispatch.
All 70 original and return samples matched the short run outside
the two JPEG blocks containing new timestamps. This used 64 slots
per angle, synchronous partner checks and latest-pending proxy
handoff. A preceding start was refused with 1,095,568 KiB swapped.
The admitted process reported zero anonymous swap at startup.

**Retrospective protection.** With a 64-slot ring and originals
100–124, capture 163 was the last full-ring opportunity to hold
the entire mark. Waiting 39 ticks (780 ms) after the last original
preserved the same 70 camera and return samples as immediate
protection at 10 and 30 seconds. The last hold check finished at
+11.575 and +10.936 ms on those two capture turns. The one-tick
case also passed. A separate 89-slot trial protected originals
100–149 on capture 188 and matched all 200 quarter-speed samples.
The CLI refused 40 ticks before startup.

Omitting H100 excluded H and preserved the existing edit. Omitting
F124 made the whole F shot unavailable, even though the edit never
used F124. The 64 affected outputs were black and all 788 returns
were received. Both injected omissions failed combined acceptance
as expected. For the 25-picture mark at the last opportunity, the
first 128 Programme dispatches copied the input before protection
was known. A long wait for an operator mark would make this costly.

`REPLAY_WINDOW_ROLLING_LOANS=1` avoided all 128 prefix copies
(707,788,800 bytes) in the 25-picture case and 153 (846,028,800
bytes) with a 50-picture mark. All five ordinary repeats passed.
The two omission repeats preserved both rejection decisions and
all independent returns. A protected original can outlive its loan:
112 and 140 unused spares respectively were reclaimed during
the two last-opportunity trials. The other reservations ended at
overwrite or remained until teardown.

Moving the mark to 1,100–1,124 gave 1,128 Programme inputs before
the hold. All four copy/loan/loan/copy trials passed 1,800 turns,
3,576 full comparisons and 1,788 outputs and returns. The replay
images matched on both sides. Each loan trial avoided 6,237,388,800
bytes of copying. For the 1,128 affected capture turns the medians
were 13.924 / 13.042 / 12.918 / 13.802 ms and p95 was 14.854 /
14.142 / 14.271 / 14.664 ms. The p99 results (15.541 / 14.816 /
15.952 / 15.077 ms) do not establish a tail improvement. Whole
process CPU ranged from 254.34 to 257.64 s. Keep this optional.

**Full checks before a recut.** `REPLAY_WINDOW_AUDIT_MARK=1` adds
live, synchronous full-picture comparisons after a ring rotation.
Each capture shard reads back the protected originals through the
same residency index. Only the last successful check of an angle
confirms that angle to the recut gate. The check schedule starts
at the exclusive mark end plus the ring length. Space the checks
for a given camera by eight, four, two or one ticks, choosing the
widest spacing that fits before the request and first dispatch.
The last capture check and complete-turn timings still include
any earlier work on the same shard. This is additional load.

In an 800-turn native Take with originals 100–124, all eight
angles held at capture 163. Turns 189–388 rechecked 200 originals
(1,105,920,000 bytes) in addition to the 1,576 ordinary deliveries
(8,714,649,600 bytes). Median/p95/peak recheck time was
1.648/2.594/2.948 ms. The slowest complete turn during those
checks finished at +14.612 ms, compared with +15.521 ms overall.
The run passed. With H100 omitted the operator kept the original
edit. With A100 omitted a Take avoided black. Both fault injections
rechecked exactly 175 pictures, excluded the affected camera and
failed aggregate acceptance. All three delivered 788 Programme
pictures and returns, and the 70 replay JPEGs matched the
corresponding earlier edits. Native **H** navigation returned to
the same pixels after showing the recheck time for B100.

Changing the first angle brought the decision request forward to
capture turn 332. Two checks per turn (stride four) verified all
200 originals over turns 189–288. Both interleaved and capture-first
trials took the new edit, matched all 70 insert return pictures and
delivered 788 independent returns. Peak complete capture during
rechecks was +14.489 and +17.130 ms respectively. Capture-first
passed. Interleaved **failed** before rechecking started: at turn 165
camera E and H proxies published by +14.911 and +15.156 ms, after
the +14 ms sampling budget. Their producers recorded 12.066 and
8.420 ms of runnable wait during rendering.

**One external choice.** A separate local process received the
prepared B:5:F:69:A → B:5:F:65:H edit over a Unix datagram with
500 ms of notice. A take and a keep both passed. A stale dispatch
index, malformed message, absent reply and take without H100 all
preserved the original edit and failed combined acceptance. The
timeout receipt completed 505.081 ms after the window opened;
the capture workers had already closed admission at dispatch.
All six 800-turn trials retained 1,576 verified reads and 788
Programme outputs and returns each. The 70 replay returns matched
the respective scheduled edits. These timings concern one local
decision on prepared alternatives.

With five seconds of notice, a blocking socket receive timed out
125.043 ms after dispatch. Waiting on a nonblocking socket with
`poll` instead produced timeout receipts at +2.156 and +4.922 ms,
including a take sent 10 ms after the deadline. Both retained the
original. A take targeted 10 ms before dispatch completed with
9.339 ms spare. Closing the listener during capture returned
`unavailable` 423 µs after opening and retained the original.
All four trials matched the expected 70 replay pictures with 788
Programme outputs and independent returns each. The dispatch gate
closes independently of controller wake-up; these samples give no
upper bound on scheduler delay.

The native decision window disabled the proposed H shot with H100
missing and allowed the operator to replace an incomplete A shot
with H when A100 was omitted. In the first A100 trial a concurrent
build overlapped the run: capture peaked at +60.955 ms, 780/788
returns arrived and the replay comparison failed. The first H100
trial also missed B583 on the camera monitor. Isolated reruns
matched both edits with 788 outputs and returns each. Every
omission still failed the input check.

In a separate check the desk estimated the impact of retaining
the original B:5:F:69:A edit. With F124 missing, both edits needed
an incomplete F mark. The desk disabled Take and indicated 1,280 ms
at risk starting at +0.10 s. Keeping the edit produced exactly 64
black pictures (552–615). With A100 missing it indicated 20 ms at
+1.38 s; keeping produced one black picture at 616. Taking the
complete H alternative in a third run avoided that black picture.
All three runs returned 788 pictures each, including the black ones.

Five native decision rehearsals compared camera F and H at original
120, the first changed output. Take and Keep passed. With H120–122
proxy samples withheld by a three-tick stall, H had no still but
remained eligible for a take. With H100 absent on the HQ path,
the H120 still was present but Take was disabled. With A100 absent,
the operator could switch to H. All five produced 788 Programme
outputs and 788 independent returns each. The nine available
320×180 GPUI stills differed from a separate JPEG decode of the
camera references by under 0.011 code values per channel on average.

A five-minute native controller run with replay 30 seconds after
the mark **failed combined timing**. The independent monitor
returned output 9,996 at +20.466 ms. It first checked at +4.932,
finished the MXL read at +14.301 and recorded 5.684 ms runnable
wait during the read and 3.955 ms during encoding (2.150 ms
encoding CPU). This was the only late return. All 120,000 HQ
captures, 29,976 read comparisons, 15,000 complete camera sets and
14,988 Programme outputs arrived on time. Peak capture reached
+19.503 ms. The native Take completed with 2,343.947 ms spare;
all 70 replay camera and return pictures matched the short run
outside the stamp blocks. The desk displayed F and H at original
12,120. Shared processing reused 45 grades, including three saved
results, with 1.181358 s final render and transfer CPU.

A later five-minute repeat with direct publication, in-place immediate
verification and independent feedback to the native desk passed all
120,000 captures, 29,976 full comparisons (165,755,289,600 bytes),
15,000 complete camera JPEG sets and 14,988 Programme pictures and
returns. The observer still started at +2 ms. The Take had 2,345.918 ms
spare. GPUI showed the selected H12120 proxy beside the verified return
at +4.887 ms and confirmed all 70 insert presentations. All 70 camera
and return samples matched the short run outside the stamp blocks.
Complete capture reached +14.441 ms p99 and +16.883 ms maximum;
Programme publication +2.896 and +4.068 ms; independent JPEG return
+8.895 and +14.691 ms. This one pass cannot establish the earlier
scheduling failure has been resolved.

An otherwise matched five-minute run with early copying also passed.
All 14,988 Programme pictures were prepared; the latest copy ended
+12.171 ms after its handoff boundary. Commit p95 was +0.104 ms,
versus direct publication at +2.719 ms. The immediate readback itself
cost more after early copying (median 2.895 versus 1.088 ms), though
its p95 finish improved to +3.318 from +3.775 ms. Independent return
p95 was +7.872 versus +7.731 ms and peak +17.075 versus +14.691 ms.
Peak capture reached +17.945 ms. Take completed with 2,346.389 ms
spare. The replay return sequence and three proof JPEGs were
byte-identical across the two runs. Earlier commit leaves more
publication headroom; this pair supplies no evidence of faster JPEG
returns at the same +2 ms observer phase.

Seven subsequent 800-turn rehearsals delivered a separate receipt for
the first changed output (612) to the native desk. Take and Keep
passed, with independent JPEGs ready at +5.059 and +6.141 ms.
Three missing H camera proxies left the selected still blank but
the H return arrived at +7.060 ms. With F124 omitted, the desk
showed actual black at 612 (64 black in total). With A100 omitted,
612 verified on F but the last picture at 616 was black. With no
reply, the original edit remained and the return matched Keep.
Finally, sampling with zero wait at the boundary while Programme
published at +6 ms missed all 788 returns. The desk showed the miss
despite timely Programme and an accepted Take. All five injected
failures failed combined acceptance. Across the twelve available
camera and return stills, mean absolute RGB errors against separate
JPEG decodes were below 0.012 code values per channel. Simulated
stale and absent feedback both left the return unconfirmed.

Repeating the seven cases with whole-insert feedback, the desk
flagged the final A picture at 1.38 s even though the first affected
F picture verified at +6.511 ms. The F omission showed 64 black
starting at 0.10 s. Zero wait showed 70 missed returns from entry.
Take, Keep, the camera proxy stall and timeout each showed 70
timely verified returns. Only Take and Keep passed the whole trial.
The first startup attempt was refused before the epoch with
979,852 KiB of anonymous memory swapped.

The grade verifier now reads only the planned pictures into one
reusable buffer per look. The independent Programme monitor reads
the two stamp rows directly for every picture. Each opens its own
fixture and checks the exact file length before the clock starts.
For a 12-picture quarter-speed B:17:F replay, the two verifiers
request 77 full pictures and 128 rows: 426,434,560 bytes instead
of 796,262,400. These are application reads from tmpfs. Publisher
input and full-picture retained read verification are unchanged.

Four 727-turn trials (full / sparse / sparse / full) passed with
identical camera and return evidence and 7,907,328,000 checked
read bytes each. Setup took 3.700 / 3.274 / 3.237 / 3.355 seconds.
Peak RSS changed by only 3 MiB. Total CPU overlapped at 95.1–95.7
seconds; the measured saving is in preflight bytes.

For B143 → F144, the three sampled JPEGs matched byte for byte
across a scripted cut, accepted recut and late refusal that kept
the same cut. Withholding F144 HQ left those JPEGs unchanged.
Programme substituted black on the first ordinary F144 read and
on all 33 F positions in the insert. Stalling only the F144 proxy
instead left the middle input image absent; all three Programme
JPEGs still matched the baseline and all 715 returns arrived.

With `--loan`, a protected replay picture and the same picture on
its first ordinary read can share the retained bytes directly. The
final E dispatches can also borrow since capture has stopped. Each
job retains one pool permit, shared with any revision. These cells
need no replacement: finishing the last job releases the permit even
while the original remains in history. `grade.immutable` counts these
admissions separately from `grade.loaned`. The desk sums both for
the grade lane. The partner angle still copies and both pictures
still undergo the configured byte checks.

Rechecking `627:127` and `1627:127` avoided 73 more Programme
input copies per run (403,660,800 payload bytes). Both passed.
The 23 final dispatches had median completion 5.594 and 5.516 ms
versus 5.962 and 6.054 ms with copies. All return sizes and proof
JPEGs matched. With the GH fault injection, H was absent at 114
instead of 239. H was selected at 114, so that return alone changed
to black (80 total). All 25 replay outputs remained black. The
drain borrowed 22 present inputs; no grade requests were refused.

Before a later mark, or when a camera cannot hold the full interval,
the rolling history can outlast the available grade buffers. The
extended loan path reserves a replacement for each such delivery.
On subsequent submissions for the same camera, the capture owner
checks up to 89 reservations under the existing pool lock. If only
the ring and the matching pool entry own the original, the unused
replacement returns to the pool. Any worker, draft or revision
retaining the picture prevents that return. If capture wraps first,
it still installs the reserved spare without waiting.

`grade.early_loans` counts these admissions. `grade.reclaimed`
counts spare returns before eviction, which can be fewer when the
angle changes or the worker finishes late. The grade lane includes
early, immutable and ordinary rotating admissions in its loan total.
This optimisation applies to local volatile rehearsal bytes only.

When partner checks use the retained slot, preflight checks both
possible hold outcomes for each Programme delivery. If all possible
deliveries borrow pictures, omit the eight camera copy buffers
(44,236,800 bytes). In six 800-turn trials, admission RSS was
4,045,352/4,045,476 KiB before and 4,002,260/4,002,196 KiB after.
Turning off either rolling loans or partner views restored the
buffers. All six passed with identical proof and 70 return JPEGs,
1,576 full retained reads and 788 outputs and returns apiece.

Before early reclamation a five-minute run protected 12127–12151
and presented the insert at turn 13627. All 120,000 HQ captures,
29,976 checked reads, 15,000 camera sets and 14,988 Programme
pictures and returns arrived. **The full turn deadline failed once**:
the last capture attempt at source 10978 finished at +19.418 ms
but E/F finished the turn at +23.331 ms with 7.958 ms runnable wait.
The distinction matters: the delayed work exceeded budget while
all eight current HQ checks still finished before the next turn.

The 10 and 30 second repeats with a mark starting at 127 both
passed, avoiding another 702,259,200 bytes of input copies in each.
109 of 127 early loans returned a spare before wrap. Median capture
turn time across the first 127 dispatches fell from 12.173 to
11.735 ms and 12.118 to 11.778 ms respectively. A mark starting
at 1027 also passed: 895 early returns in 1,027 loans. In the
injected GH failure, 602 of 613 spares returned early; 81 black
outputs corresponded to unavailable HQ, with no pool refusals.

Repeating the five-minute test with the mark at 12127 avoided
67,057,459,200 bytes of Programme input copies and returned 10,615
spares early. With all 120,000 captures and 29,976 reads present,
the pre-mark dispatch turns had a 12.369 ms p95 (previously 12.786).
Peak full turn was 17.757 ms. All 14,988 Programme and return
pictures arrived on time, with identical return lengths and matching
three-picture proof. **Combined acceptance still failed**: camera
set 700 missed A and H at +12 ms. They published at +12.259 and
+12.248 ms with 6.098 and 6.051 ms of runnable wait during render.
There were 14,999 complete camera sets. A wider sampling window
needs a separate test with the same +20 ms JPEG deadline.

Shared runs at `627:127` and `1627:127` both passed. The receiver
verified source 127–140 on H and 141–151 on A. All 25 return JPEG
lengths (381,417 bytes total) and the three proof JPEGs matched.
The trials delivered 1,430 and 3,430 checked reads and 715 and 1,715
graded Programme pictures with returns. Peak complete capture turns
were 13.968 and 14.326 ms. A separate lag-one GH trial with 40 ms
incoming HQ slips lost both cameras at 138 and 139. Both holds
were rejected. All 25 replay positions were black, along with 54
ordinary positions. No grade requests were refused.

A camera missing even one of the 25 marked pictures is excluded
from the replay. The earlier fallback copied ordinary delayed reads:
without the hold, 25 more slots rotate and a loan could remain
outstanding longer than the processor's entire spare pool allows.
In an initial fixed GH test with lag one and 40 ms incoming cut
slips this caused 269 extra input refusals. A missing selected
angle during replay must give black, never a current picture.

With that copy rule the same injection produced zero refusals. Both
G and H lacked a complete mark, so 25 replay positions and 44 ordinary
positions went black. All 588 returns arrived, including those 69
black substitutions. In separate clean rotating trials at 10 and
30 seconds, the monitor verified the original indices 0–15 from E
and 16–24 from G in both inserts. The 25 JPEG sizes matched between
trials (380,145 bytes per insert). The first eight inputs were reused
after a look revision. Peak grade/Programme/return times within the
insert were 216.902/2.591/6.327 and 218.667/1.815/7.827 ms respectively,
against 300/20/20 ms budgets. All 588 and 1,588 outputs passed.

One repeat at 30 seconds failed combined acceptance despite intact
Programme and returns. At source 1015, A's proxy began rendering at
+0.878 ms and finished publication at +13.963 ms, after the sampler
returned pending at +12.150 ms. Rendering used 2.883 ms of CPU.
This is a missed camera set even though publication beat 20 ms.
In a separate rotating fault test at 13 seconds, A supplied the
first 15 replay pictures. The switch to C produced ten black
pictures because its initial mark had a gap. Capture continued.

Set `REPLAY_WINDOW_RUNQUEUE=1` to include `render_wait_us` on retained
camera proxy misses. The value is the producer thread's runnable wait
within the render interval; it is already included in elapsed time.
Unavailable accounting is null. A late wake before rendering and a
slow publication after rendering are outside this measurement.

A five-minute paired run with replay at 30 seconds passed all
120,000 HQ captures by count, 29,976 read checks, 15,000 camera sets,
14,988 graded outputs and 599 cuts. **Combined timing failed**:
two late HQ publications, one late capture and one late return. The
capture for source 4762 took 23.314 ms including 13.115 ms runnable
wait across C/D. At release turn 12608 the return for output index
12555 finished at 22.692 ms with 8.082 ms read-side and 3.281 ms
encode-side runnable wait. All 25 replay pictures were intact.
CPU scheduling remains a risk on this host.

### One stamped bank for HQ and proxies

With no publication offset or cut slip, replace `--paired-clips DIR`
with `--shared-clips DIR` to use the same stamped v210 memory for
HQ publication and independent proxy workers. `--proxy-shards 8`
can now take one camera per worker while four HQ workers each publish
two. Each worker has one bounded handoff slot. The producer stamps
the bank at the source boundary and offers an immutable reference
to each proxy worker before the HQ phase. Workers check the Grain,
camera slice and stamps before processing. They drop the reference
before checking their own published proxy. The first implementation
failed the rehearsal on a full handoff slot or a bank still borrowed
on wrap. The pressure test below exercises continued capture.

Sharing removes one pre-start duplicate of the eight-camera,
eight-picture fixture bank (353,894,400 bytes). It preserves
independent full-read references and all capture, grade and output
buffers. It does not remove the reads performed by proxy conversion
or the copy into MXL. Only the paired fixture supports scheduling HQ
publication independently of proxy availability.

The camera JPEG samplers now join the startup handshake after opening
their MXL readers and warming their encode buffers. The warm-up uses
a private zeroed proxy and contributes no sample or payload. Compare
`setup_us` only between runs with equivalent startup work.

Four 600-turn trials in paired/shared/shared/paired order all passed
the ten-second insert. Each delivered 1,176 checked reads, 588
Programme pictures and 588 returns. The three receiver proof JPEGs,
all return lengths, total camera JPEG bytes and counts per graded
angle matched. Linux peak RSS was 5,224.3 / 4,886.9 / 4,886.5 /
5,224.2 MiB. The measured reduction of about 337.5 MiB agrees with
the omitted bank. CPU time (81.6–84.0 s per process including setup)
and concurrent proxy p95 (3.414–3.746 ms) overlapped across modes.

In a five-minute shared run at 30 seconds all 120,000 captures,
29,976 delayed reads, 15,000 camera sets, 14,988 Programme pictures
and returns were present. **One capture missed its deadline**:
source 7121 on G/H finished at +21.164 ms with 10.786 ms of
runnable wait. All 599 cuts were timely. The single paired and
shared five-minute runs both failed combined acceptance.

### Isolating a stalled shared proxy

With `--shared-clips DIR --hq-phase-us 4000 --proxy-slip A:213:10
--proxy-shards 8 --desk-us 2000:12000`, pause A's proxy worker after
it borrows source 213 until the boundary ten ticks later. The test
accepts 1–25 ticks and requires one proxy worker per camera. Only
the proxy worker sleeps. HQ publication and the sampler keep their
original clocks.

For a delay within one frame, `--proxy-slip H:120:12500us` holds
the start of H's render until +12.5 ms on source 120. It still
expires at +20 ms if the worker has not begun rendering. The
`us` suffix selects an offset of 1–19,999 µs from the source
boundary. The receipt in `desk.delayed_proxy` carries that camera's
render and publication observations, sampler check and finish, even
when another camera was slower. A null production record means
the worker did not publish. Check the desk missing mask before
interpreting a finish as JPEG delivery. This lets a rehearsal
separate the configured wait cutoff from the end of the frame.

At +12.5 ms all four 800-turn runs (wait until +14, +16.5,
+16.5, +14 ms) sampled H120. Publication finished at
+13.524–13.973 ms and that worker's JPEG at +14.193–14.612 ms.
All passed. At +17 ms render start, H published by +17.798 ms,
after the sampler stopped at +16.612 ms. A one-tick stall instead
expired the offer before rendering. Both failed with just H120
missing in desk sampling. All six runs verified 200 protected HQ
pictures, received 788 Programme returns and matched all 70 replay
return JPEGs and all three proof JPEGs. An earlier attempt refused
startup with 983,632 KiB anonymous swap and produced no measurements.

Holding H120 until +14.1 ms separated the budgets. With the same
ordering, both +14 ms trials missed just that JPEG (published by
+14.913 and +14.968 ms). Both +16.5 ms trials passed, delivering
H120 by +15.425 and +15.602 ms. Every run delivered the same
verified Programme pictures and all 788 returns. This is a controlled
delay on one worker. The larger budget leaves only 3.5 ms after
the wait for JPEG work and scheduling, and does not recover a
skipped publication.

**Five-minute combined check.** Keep early Programme copying, set
`--desk-us 2000:16500 --return-us 0:12000`, and enable the retained
mark audit. The 30-second replay protected originals 12100–12124
on capture 12163. Turns 12189–12388 compared all 200 retained
pictures (1,105,920,000 bytes), with a maximum individual recheck
of 3.401 ms and peak complete turn of +16.059 ms during this sweep.
The automatic final-shot recut had 19.850 ms spare.

All 120,000 HQ pictures, 29,976 selected reads, 15,000 complete
camera JPEG sets and 14,988 Programme pictures and returns passed.
The proof and all 70 replay returns matched the earlier five-minute
early-copy run. Capture p99/peak was +14.547/+17.510 ms, camera JPEG
sets +7.306/+15.438 ms, Programme +0.131/+2.958 ms and independent
returns +7.928/+14.097 ms. Publisher turn 2970 reached +19.142 ms
with 9.482 ms runnable wait during B. Multiple settings changed;
the run demonstrates the combination only.

Each camera has a separate immutable reference. Full queues drop
new offers without blocking the producer. Expired offers are
discarded before rendering. On wrap, an occupied fixture picture
is never modified: the HQ publisher stamps two scratch rows and
passes those plus the original interior to `Writer::publish_bands`.
This relies on the rehearsal's repeating fixture. Real cameras
would supply a new buffer for every timestamp.

`proxy_drops` contains `[source, masks]` for affected turns. The
three masks (`full`, `borrowed`, `expired`) name cameras A–H from
the least significant bit. Each proxy worker handles its camera
group together. Proxy timing is the latest completion among the
workers that published. If every camera was omitted, the zero
placeholder is displayed as a skipped turn. Sampler misses retain
their own timing and omit producer measurements for skipped work.

Five 600-turn shared trials deliberately failed aggregate acceptance
only on the paused camera. Each preserved 4,800 timely HQ captures,
1,176 checked reads, 588 graded outputs and returns, the complete
25-picture insert and the same three proof JPEGs as the clean trial.
The slowest capture turn was 15.296 ms. Pausing A at 213 for ten
ticks lost two expired offers, six full-queue offers and two borrowed
wraps. A resumed at 223. E paused at 447 for 17 ticks and resumed
at 464. H at 598 and G at 599 lost the last two and one samples
respectively, then shut down normally. D paused at zero for 25
ticks and resumed at 26: waking at a boundary does not guarantee
the worker has released its queue before the next offer.

`REPLAY_WINDOW_LATEST_PROXY=1` selects a second handoff policy for
shared motion clips. It keeps one pending picture per proxy worker.
The next input can replace that picture while it is still queued.
It cannot replace an input the worker has taken. If the worker has
the slot locked, HQ drops the new proxy offer immediately. The
report records `superseded` against the old source and `busy`
against the new one. Either still fails aggregate acceptance.
The original queue remains the default.

In 16 trials of 727 turns each, off / on / on / off for each stall
length, F131 proxy stalls of 2, 9 and 25 ticks lost exactly that
many samples in all six replacement trials. The default queue
lost one extra sample in three of six trials. No other camera
lost a sample. All twelve injected trials failed aggregate checks
as expected, with all 715 Programme pictures and returns intact.
All four unstalled trials delivered every camera set and Programme
picture. One default run missed the independent return at 54.
No `busy` drops occurred. These boundary races are timing-dependent;
the small sample cannot establish a recovery guarantee.

`ingest_finish_us` measures the last capture attempt across the eight
cameras at each source index. The stamp check and residency completion
are included. Earlier cameras in each shard may already have delivered
delayed reads. `capture_finish_us` still measures the complete turn,
including final read verification and handoff. Maxima can belong to
different shards. Their difference measures time remaining after the
last attempt, not the cost of all reads. Missing HQ remains a failure,
as does any turn reaching 20 ms.

In a 1,600-turn shared trial all 3,176 reads and 1,588 graded
Programme pictures and confidence returns were present. Capture
source 264 failed: last attempt +21.771 ms, complete turn +24.260 ms.
On C/D the first step including the delayed read used 16.065 ms
of CPU with no measured runnable wait. Scheduling delay alone
cannot explain this case.

### How early should the monitor start?

After [pairing packed v210 loads](frame-cost.md#keep-packed-fields-in-place-for-three-rows),
run 1,500 input turns per trial with a 10 s delay, 12 ms wait
cutoff and T=8 decision, moving the look interval to `[213,1213)` and
the proof to 213. Test +2/+4/+8/+8/+4/+2 ms, in that order. All six
passed, including 8,928 final pictures and 354 cuts. The three proof
JPEGs matched byte for byte between trials. Camera payload totals
(187,078,911 bytes per run) and individual return sizes matched too.

Pooled **concurrent** measurements in ms, 2,000 turns per row. Each
run also checked the 500-turn lead-in and 488-turn output tail.

| Start | Camera JPEG p95 | HQ capture p95 | Programme p95 / peak | Return p95 / peak |
| --- | ---: | ---: | ---: | ---: |
| +2 | 5.200 | 11.542 | 2.490 / 9.398 | 8.222 / 13.099 |
| +4 | 4.582 | 11.736 | 2.421 / 7.739 | 12.080 / 13.290 |
| +8 | 4.563 | 11.342 | 2.415 / 3.557 | 12.723 / 16.645 |

Prefer +2 ms with a bounded wait for the next long trials. Its
programme return was faster, at the cost of about 0.6 ms on the p95
camera JPEG set. In those two trials 754 successful checks began before
writer completion and three rechecked slices. The +9.398 ms publication
was source 3. In **all six** runs the largest writer duration was
among the first four pictures (first use of a four-slot ring). At
+2 ms the peak writer durations in those two starts were 9.332 and
4.586 ms versus 3.322 and 3.029 ms in the rest of the overlap. This
correlation does not identify page faults. Keep startup in acceptance;
do not pre-publish filler or discard the first ring for a cleaner result.

### Five-minute confirmation after pairing v210 loads

Repeat the bounded +2:12 ms trial above with the paired-word build.
The **10 s run passed** all seven lanes including startup and tail.
Of 15,488 release turns, 14,500 had all seven lanes active. It delivered
120,000 HQ captures, 29,976 checked reads and 15,000 complete camera
JPEG sets. All 14,988 grades, Programme pictures and return JPEGs met
their deadlines, including 599 cuts. Fifteen slice rechecks succeeded.
The three proof JPEGs matched the earlier 30 s run exactly. All return
sizes and the total camera payload also matched; sizes are not checksums.

The **30 s repeat also passed** with the same picture counts, all
599 cuts, identical proof JPEGs and 14 successful slice rechecks.
It ran 16,488 release turns, 13,500 with all seven lanes active.

| Local stage (ms) | 10 s concurrent p99 | 10 s full peak | 30 s concurrent p99 | 30 s full peak |
| --- | ---: | ---: | ---: | ---: |
| Camera proxy publish | 3.978 | 9.813 | 3.944 | 15.910 |
| Camera JPEG set | 5.834 | 13.675 | 5.838 | 16.223 |
| HQ publish | 11.749 | 14.896 | 11.669 | 15.729 |
| HQ capture | 11.961 | 14.340 | 11.865 | 15.918 |
| Grade (300 ms budget) | 79.393 | 231.893 | 79.093 | 217.367 |
| Programme publish | 2.658 | 5.962 | 2.656 | 4.306 |
| Programme JPEG | 9.371 | 12.971 | 9.296 | 14.106 |

At 10 s the tightest deadline was HQ publication of source 3891 on turn 4361
(5.104 ms spare). Grade margin at the revised cut was 68.107 ms versus
at least 207.301 ms outside the two look boundaries at other cuts.
The slowest cut publication took +2.862 ms and the slowest cut return
+11.820 ms. The 100 Mbit/s shared FIFO peaked at 16.279 ms burst and
16.814 ms paced. Model minima were 71/82/82 Mbit/s including the
return, versus 63/75/75 for cameras alone. With 75 Mbit/s, both
competing profiles missed 14,988 turns and peaked above 19 s.

At 30 s the revised cut had 82.633 ms spare. The slowest publication
and return at cuts were +3.204 ms and +9.523 ms. Of seven turns with
less than 5 ms spare, **four were in the lead-in**. During overlap the
closest was HQ capture at turn 9301 with 4.082 ms spare. Across the
full run it was camera H's JPEG at turn 270 with 3.777 ms spare.
Encoding accounted for 7.151 ms elapsed, including 1.108 ms CPU and
6.022 ms runnable wait. The same turn limited the 100 Mbit/s joint
FIFO to 17.284 ms with no backlog ahead of its last 106,032 bits.
Joint minima were 72/82/82 Mbit/s. At 75 Mbit/s, burst missed 14,988
turns and paced missed 14,990. These are local trials plus offline
models, not remote monitoring or eight-camera recording acceptance.

### Programme decision slips at cuts

Four 500-turn runs at 2 s presentation delay (HQ +70, capture +72,
15 grade ticks, 4 HQ and 8 proxy shards) each delivered all 500 JPEG
sets and 488 timely grades. None staged black or hit a busy slot.

| Requested output offset at cuts | Timely programme | Skipped | Missed cuts | Local verdict |
|---|---:|---:|---:|---|
| No injection | 488 | 0 | 0 / 19 | Pass |
| 16 ms | 488 | 0 | 0 / 19 | Pass |
| 20 ms | 469 | 19 | 19 / 19 | Fail |
| 40 ms | 450 | 38 | 19 / 19 | Fail |

At 16 ms, the worst cut finished publication at +16.534 ms and
verification at +17.629 ms. In the 40 ms test, source 13 was staged
16.829 ms ahead of presentation but skipped at +40.067 ms. Source
14 also expired (+20.068 ms). Source 15 staged 69 µs **after**
its boundary, published at +1.934 ms and verified at +3.167 ms.
The output clock recovered without reassigning any grade. These are
injected timing tests, not a bound on natural scheduling delays.

### Trade grade time for sampling slack at a cut

Use `--paired-clips "$clips" --cut-slip-us 30000 --hq-phase-us 4000`
to delay only the HQ publisher shard carrying the incoming programme
angle at each camera change. The injected delay (1–40,000 µs) is added
to the normal publication phase. At source 13 the cut is A → C: with
four shards, C and D wait until at least +34 ms on that source's HQ
clock. Subsequent pictures stay in order and keep their original
targets. No extra wait applies to the proxy, capture or output. This
is an intentional adverse timing test, not a measured network trace.

Keep `--offset 470` and the presentation time at source + 500 ticks.
Try `--mxl 471 --grade-lead 16`, `--mxl 472 --grade-lead 15` and
`--mxl 473 --grade-lead 14` with the other arguments as above. Each
extra 20 ms before the first exact HQ sample costs 20 ms of private
render budget. A missing incoming camera cannot produce a grade.
Preserving programme continuity does not erase an over-budget
publication: **all three runs must fail combined acceptance** at
the injected +34 ms phase.

In the eight-input inspector, **J** follows the next injected cut
from the selected source to HQ publication. **O** locates that
picture's output even on the release clock. **C** still visits only
failed cuts. The slip is a requested delay on a shard; the reported
publication duration is the actual slowest shard finish from the
nominal release, not necessarily that of the incoming camera.
For these trials `cut_checks` saves both intervals for that specific
camera before reducing by shard. `publish_us` is relative to the
nominal HQ publication tick; `capture_us` is relative to the capture
tick. The inspector adds `(N − D) × 20 ms` to the latter to compare
both on the publication clock. A check ending before publication
starts cannot see the Grain. Overlap alone cannot prove availability.

The first three 800-turn trials exposed a history boundary problem.
They used **four** physical slots. All had 31 injected cuts and all
800 JPEG sets arrived. At one tick of sampling lag, the incoming
angle was unavailable on all 31 cuts. At two ticks every cut passed,
with all 788 programme pictures graded and on time. At three ticks
there were 2,649 missing HQ pictures and 352 black substitutions
including 16 cuts, even though every incoming cut check began after
publication ended.

The pinned SDK's `PosixDiscreteFlowReader` hides the tail because
it aliases the next writer slot. A head three indices ahead of the
requested picture already excludes it with four slots. This is
phase-sensitive when publication and sampling run concurrently.
Recorder and processor admission now leave two slots for the head
and writer. The rehearsal uses five physical slots to test up to
three ticks of slack. Old reports without `mxl_history` used four.

With five slots the matched 30 ms fault injection still lost all
31 cuts at one tick. At **both two and three ticks**, each trial
captured 6,400/6,400 HQ pictures and delivered 788/788 timely grades
including every cut, with no black. The smallest observed gap from
the end of publication to the start of the incoming camera check was
9.448 and 29.466 ms respectively. The third tick cost another 20 ms
of private processing time without recovering any more cuts here.
All three runs failed the combined test because the 31 deliberately
late publisher turns count even when programme recovers.

With the **eight-angle rotation**, a 1,000-turn baseline at two ticks
passed all checks, including 39 cuts and 988 programme pictures
(113 A, 125 each B–H). It had 500 fully concurrent turns. Then a
40 ms slip on 31 cuts in each of two 800-turn tests produced:

| Sampling slack | Grade budget | HQ missing | Timely graded output | Cuts on time | Complete JPEG sets |
| --- | --- | ---: | ---: | ---: | ---: |
| 40 ms | 300 ms | 62 | 757/788 | 0/31 | 800/800 |
| 60 ms | 280 ms | 0 | 788/788 | 31/31 | 797/800 |

At 40 ms slack, the 15 first-member checks overlapped publication.
The other 16 checks ended before the second member's publication
started. At 60 ms slack every check began at least 14.687 ms after
publication ended. Both tests had 62 late HQ publisher turns: the
deliberate slip also delayed the next picture. The second test still
failed three JPEG sets. Moving the HQ sample did not change the proxy
deadline or extend the 10 s presentation delay.

### Inspect an eight-input trial

For an uninterrupted five-minute rehearsal set the turn count to
`15000` (50 Hz). For example, with eight eight-frame v210 fixtures
in `$clips`, the LUT33 ProcessList in `$lut` and the native JPEG build:

```sh
target/release/examples/ram_window 4 15000 --mxl 1 \
  --shared-clips "$clips" --hq-phase-us 4000 --desk-us 2000:15000 \
  --grade 6 "$lut" --quiet-us 5000 --programme > window.json
```

The expected totals are 120,000 HQ and 120,000 proxy pictures,
29,976 selected private reads and 14,988 scheduled outputs. Each
camera still has sixteen volatile slots. Only timing and incident
records scale with the requested duration. The desk caps report
input at 4 MiB. A longer fixture loop does not exercise longer media
retention, a real WAN, or sustained writes to disk.

The final ring scan reads up to 128 surviving pictures (707,788,800
bytes of media plus the reference reads). It now runs **after** the
last grade and programme publication. Earlier runs could start that
scan as soon as an individual shard stopped capture, while the last
outputs were still due. This change removes a source of measurement
interference at the tail only. The selected reads, per-picture grade
verification and MXL readback remain in the measured path.

`verified_tail_slots` counts the cells checked byte for byte. A miss
in the last 16 turns excludes only that camera's corresponding cell,
not the rest of its ring. The expected count is 128 minus the number
of missing HQ pictures in those turns. The desk checks this against
the camera masks when the field is present.

**Final inventory after protected replay.** With indexed eviction
an angle refused for an incomplete mark can still use its entire
ring for recent pictures. A failed replacement can also leave older
pictures resident. Reconstruct the expected set from the capture
masks, the mark and the slot limit. Read every expected original
through the index, check the complete bytes and compare the count
with occupancy before releasing protection. For plain modulo rings,
only successes from the last ring rotation can survive. Tests compare
both policies against physical slot owners for all 1,024 success and
failure patterns over ten writes into six slots, including immediate
and retrospective holds.

In three 800-turn mixed-speed rehearsals the final check covered
512 occupied slots (2,831,155,200 bytes) each. The clean Take had
200 protected and 312 rolling originals. Omitting H100 or A100 left
175 protected and 337 rolling originals, so each final check covered
138,240,000 additional bytes beyond the protected and common rolling
intervals. Both injections failed capture acceptance. Keeping the
original edit for missing H and accepting the repair for missing A
preserved all 788 Programme pictures and independent returns in each
run. The replay proof and all 70 return images matched their respective
pre-change runs.

Four further 800-turn trials withheld one HQ Grain in the final
39 ticks. All four had 311 common tail cells, all 200 held pictures,
800 complete proxy sets and 788 independent returns. H799 (`H:end-1`)
left 511 occupied slots. H798 (`H:end-2`) left 512 after reusing
the vacancy. Both were beyond the last dispatch. H787 and G787
each left 512 slots and reduced actual deliveries from 1,576 to
1,575. Only H787, the selected Programme input, produced black at
output 787. The partner loss kept Programme intact. All four failed
aggregate acceptance, as required.

**Rolling proxy history.** With `REPLAY_WINDOW_ROLLING_PROXIES=1`,
the JPEG workers rotate every successfully sampled angle. In four
800-turn tests, each sampler moved its marked pictures out at turn
165, concurrent with scheduled HQ capture 163. Source 100 was the
oldest addressable original in the 66-slot JPEG ring. All samplers
then ran through the remaining 634 turns. Selecting 25 pictures per
angle requires 91 preallocated JPEG destinations per angle including
the ring. At the 256 KiB limit that is 182 MiB in total. Admission
RSS rose from 3,918.4 to 4,093.1 MiB compared with retaining only
the predetermined proof samples and candidate camera pictures.

Take retained all 200 JPEGs and passed. With H100 HQ missing, Keep
retained all 200 JPEGs but excluded H from HQ selection. With A100
HQ missing, Take repaired the edit with the same JPEG count. A
three-tick H120 proxy stall left H120–122 absent and 197 JPEGs held;
the original H pictures were available for HQ and Take succeeded.
The three injected faults all failed combined acceptance. Camera
JPEG completion on the selection turn was +3.888–4.835 ms. All four
runs matched the corresponding earlier camera sequences after
accounting for the epoch, all three proof pictures and all 70
independent replay images. Each returned 788 Programme pictures.

**Immediate proxy verification.** Each publisher now compares all
161,280 bytes of its just-published proxy Grain against the source
buffer directly in the SDK mapping. The shared MXL bridge checks
metadata before and after comparison. The separate JPEG sampler
still owns a full copy. This removes one temporary destination per
publisher shard and 1,032,192,000 bytes of copying across 800 turns.

In copy / compare / compare / copy order, median completion of the
slowest proxy publisher was +3.463 / 3.209 / 3.240 / 3.438 ms.
The p95 for all eight JPEGs was +5.679 / 5.270 / 5.278 / 5.456 ms.
All four runs passed with 1,576 complete HQ comparisons, 512
resident slots verified after drain and 788 independent returns.
The 70 selected camera and return positions, five alternative
originals and proof triplets matched across runs. This includes
rotating JPEG history and early Programme copying. Peak capture
time still varied from +15.825 to +17.444 ms.

**Recut between repeats.** In another three 800-turn runs the
original edit chose B/F/F/B for the four presentations of source
105. A one-tick decision changed these to B/B/H/H. Zero notice
preserved the original. Both runs passed. For each, the two distinct
alternative JPEGs matched the corresponding selected camera Grains
of the opposite run, including B shared between both edits.

With F105 deliberately stalled, the alternate F preview was absent
while all 70 independent replay pictures matched the accepted edit.
This run also missed an unrelated H63: the sampler returned pending
at +16.651 ms, ahead of publication at +17.812 ms. The H worker
recorded 2.247 ms render CPU and 11.766 ms runnable delay. Combined
acceptance failed. All three runs returned 788 Programme pictures.

**One JPEG pool for held and rolling samples.** Set aside the
original buffers at selection and rotate the remaining descriptors
from the first cell after the mark. This reduced the lag-two pool
from 91 to 66 buffers per camera (182 to 132 MiB overall). Setup
RSS was 4,043 MiB, down about 50 MiB. The last 41 rolling positions
per camera were checked against source indices and sampler gaps
after drain. This checks identity and presence, not JPEG contents.

Five 800-turn trials retained identical selected and alternate
camera samples and independent return pictures to their respective
references. Selecting at turns 165 and 127 with lag two and turn
128 with lag three passed. A three-tick H120 stall left 197 marked
JPEGs. A separate two-tick F797 stall left all 200 marked JPEGs
and exactly two gaps in the final rolling interval. Both injections
failed combined acceptance as expected. All five runs verified
512 HQ slots and delivered 788 returns. JPEG completion on the
selection turn was +4.168 to +4.505 ms.

The native local controller subsequently exercised both edits
of original 105 with a five-second decision window. Both displayed
the second quarter-speed presentation and passed with 788 returns.
Stalling F105 removed exactly the Keep still while Take retained
the same independent replay JPEGs. A normal-speed handle and an
H100 HQ omission tested the same display with a different cut.
All available comparison and return stills checked in these five
runs had mean absolute RGB error under 0.012 levels against the
decoded evidence. An earlier start was refused before selecting
an epoch with 738,764 KiB of anonymous memory swapped.

**Checking the sampled JPEGs against retained HQ.** After drain,
regenerate each available marked camera JPEG directly from its
verified resident HQ slot. Compare encoded bytes, including for the
angles the operator never chose. The same resampler and encoder
produce both sides, so this cannot detect a shared conversion bug.

Four 800-turn native controller runs returned all 788 Programme
pictures apiece. The clean Take matched 200/200 camera JPEGs. An
H120–122 proxy stall matched 197/197 available samples. Omitting
H100 or A100 preserved all 200 camera JPEGs but allowed only 175
matches because the entire incomplete HQ angle was excluded.
Both edits avoided black. Omitting A100 reduced 1,576 deliveries
to 1,570: one ordinary read and five partner reads for B. All three
injections failed aggregate acceptance. Selected, alternate and
return images matched the preceding trials.

One five-minute run with these checks and 16-bit proxy totals
**failed**. The G/H publisher finished turn 7,088 at +21.591 ms.
Its two steps recorded 9.010 and 2.419 ms runnable wait, with
no measured page faults. Capture still finished every turn before
20 ms (peak +18.838 ms). All 120,000 HQ inputs, 29,976 delayed
reads, 15,000 camera JPEG sets and 14,988 Programme outputs and
returns arrived. The accepted recut had 2,817.326 ms spare.
The final inventory matched 200 camera JPEGs against held HQ
and checked 512 resident HQ slots. The longest live recheck took
3.251 ms. All 70 replay comparisons and five alternative originals
matched the short references outside the stamp blocks.

### Ten minutes of rolling capture with one protected replay

One 30,000-turn run **passed** with the same 64 physical HQ slots
per camera, 66 camera JPEG slots, +4 ms publisher and capture phase,
+2 to +16.5 ms camera sampling, early Programme copies and a 0 to
+12 ms independent reader. The native controller accepted B → F → H
with 2,403.410 ms left. The insert started at turn 13,600, 30 seconds
after the first protected original. Recording continued through
turn 29,999. The camera inputs still repeat every second.

| Completion from its own release | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: |
| HQ publication | 12.333 ms | 12.758 ms | 18.717 ms |
| Last capture attempt | 13.036 ms | 13.584 ms | 17.191 ms |
| Capture including reads | 13.805 ms | 14.422 ms | 18.320 ms |
| Camera JPEG set | 5.414 ms | 6.323 ms | 17.017 ms |
| Programme publication | 0.107 ms | 0.125 ms | 2.359 ms |
| Independent return JPEG | 6.621 ms | 7.566 ms | 15.225 ms |

All 240,000 HQ captures, 59,976 full reads (331,643,289,600 bytes),
30,000 JPEG sets, 29,988 outputs and independent returns passed,
including 1,200 cuts. At the closest deadline, E/F publication on
turn 9,733 recorded 10.150 ms of runnable wait on E and had 1.283 ms
left. Capture p95 was 13.815 and 13.789 ms in the two halves.
The live audit rechecked 200 originals (peak 3.533 ms). After drain,
all 512 resident HQ pictures passed and all 200 held JPEGs matched
regeneration. The 4,117,375-byte report retained the three-picture
proof, both 70-picture sequences and five alternative originals.
Camera and return pictures matched the short run outside the stamps.
This single pass leaves the preceding deadline failure unresolved.

The desk builds the incident runs, peaks, overview and overlap margins
in one pass per clock. In the Linux debug build, median time to index
**both** clocks over 13 iterations dropped from 199.002 to 51.534 ms
for this report and from 101.084 to 25.930 ms for the preceding
five-minute failure. This excludes JSON loading, JPEG decoding and
drawing. Both implementations agreed on every overview jump, affected
count, lane peak, incident interval, closest position and overlap
summary across six saved reports, including missing HQ and proxy cases.

### Triggering a prepared hold during capture

With rolling loans and rotating JPEG histories, a local datagram
worker advanced the hold on originals 100–124. The capture and
sampler owners check one shared atomic value at the same release.
Once any owner passes a turn the worker can no longer choose it.
The preselected 39-tick fallback remains in effect if no command
is accepted. No capture owner waits for controller traffic.

In three 800-turn runs a scripted peer replied immediately, then
after 303 and 725 ms. All three passed. The worker finished receiving
and parsing the replies at +0.787, +303.899 and +726.504 ms from
the request boundary. HQ selected at capture 126, 141 and 162,
respectively; the JPEG histories selected two source ticks later
on the same release. Each run matched 200 protected JPEGs to HQ,
1,576 delayed reads and 788 Programme pictures and returns.

A stale Grain and silence both failed the command check and kept
the original fallback at capture 163. The silent wait finished
0.810 ms past the request deadline. An A100 omission with a valid
command selected at 131, excluded A and matched 175 held JPEGs.
All three negative trials retained 788 independent returns with
the expected replay images. These measurements include scripted
waiting time and exclude physical controller input and display.

Four further runs used the native Linux desk with automated keys
and clicks. **M** scheduled capture 137 and **T** accepted the
recut. A click scheduled capture 155 with H100 missing; Take was
blocked, and Keep retained the original. With no mark input the
automatic hold at 163 left the subsequent Keep available. With
A100 missing, **M** scheduled 160 and Take repaired the edit.
All four delivered 800 camera sets and 788 Programme pictures
and returns. Only the first passed all checks. All eight displayed
camera and return stills agreed with the JPEG evidence to within
0.012 mean absolute RGB codes per channel averaged over the image.

The desk can also show the first and last originals before the mark.
One startup refused 602,716 KiB of anonymous swap before the epoch.
In a separate four-run series, two full previews were ready to send
at +0.670 and +0.720 ms from the request boundary. The clean Take
and the H100 omission with Keep scheduled holds 23 and 28 ticks
after the action. A one-tick A124 proxy stall removed only the
last preview; letting the mark expire preserved the automatic hold.
A B100 proxy stall removed only the first preview while A100 was
absent from HQ. The operator could still request the hold and repair
the edit with Take. The six available endpoint images matched the
original edit reference within 0.013 mean absolute RGB codes, and
all four runs returned all 788 Programme pictures. Only the clean
Take passed the combined check. Timing excludes desk decode and paint.

### Match rolling camera previews against the retained originals

After the live trial, the verifier now walks the 39 most recent
turns per camera in reverse order as well as the 25 held originals
in forward order. It uses each physical HQ slot to reproduce the
corresponding sampled JPEG. The two sets have independent counts;
the inspector derives the expected rolling count from both gap lists.

| 800-turn case | Held matches | Rolling matches | Resident HQ |
|---|---:|---:|---:|
| All inputs present | 200 | 312 | 512 |
| F797–798 proxy stall | 200 | 310 | 512 |
| H799 HQ absent | 200 | 311 | 511 |
| F797–798 proxy stall and F798 HQ absent | 200 | 310 | 512 |
| A100 HQ absent, recut accepted | 175 | 312 | 512 |
| F797–798 proxy stall and H799 HQ absent | 200 | 309 | 511 |

All six returned 788 independent Programme pictures. Their replay
return sequences matched the clean reference byte for byte. Only
the first passed the combined check. F799 reused the F798 vacancy,
whereas H799 had no subsequent capture. The A100 gap excluded that
angle from the entire mark while leaving its rolling pictures intact.
The native 860×660 proof view showed both counts and highlighted
incomplete checks even when the edited Programme was intact.

### Inspect one original across all eight cameras

The comparison at output 612 used original 120 from all eight
rolling histories. The complete set took 126,948 JPEG bytes before
Base64. A stall on H120–122 left seven pictures (113,261 bytes) at
that instant. The inspector showed a proxy gap on H while its HQ
mark remained complete. With H100 missing from HQ, H120 was still
visible but the angle was ineligible. With A100 missing, the recut
avoided A while A120 remained available for review.

The available stills matched the clean run byte for byte across
all four trials, including overlaps with the selected and alternate
edit evidence. All returned 788 Programme pictures and matched their
respective earlier sequences. Only the clean Take passed all checks.
The eight-angle pictures are review evidence from a single original;
they do not establish continuous eight-angle video at the desk.

### Confirm the initial hold before the proposed edit

Each camera owner now reports once when it has either held or
rejected the requested interval. One atomic word keeps answers
separate from successes. The command worker reads it after the
selected capture period and sends the HQ mask only if all eight
owners answered. The later full-picture audit remains independent.

In four native desk trials the worker observed the hold 20.068–20.109 ms
after the selected boundary. From receiving a valid command to
observing the result took 23.163 ms for the clean mark, 29.821 ms
with H100 absent and 28.391 ms with A100 absent. The desk showed
8/8, 7/8 missing H and 7/8 missing A respectively. A timed-out
request stayed amber even though all eight automatic holds succeeded.
These offsets exclude transport back to the desk and display.

Six scripted peers also checked the second datagram against the
original Grain, selected age and final resident mask. Immediate,
mid-window and last-safe-turn requests passed. Stale and silent
requests produced automatic holds; A100 missing produced mask 254.
All ten trials returned all 788 Programme pictures.

### Retaining pictures near the inspector size limit

Offline encoding checks used the earlier 30,000-turn report. Its
4,117,375 bytes fit unchanged. Adding 320,000 inert characters and
the JSON field around them produced 4,437,402 bytes. With Base64
picture triples and eight complete timing arrays packed as
little-endian words, this took 3,077,294 bytes. The native desk
opened the padded example, traced B12100 and reached the last page.
An independent Python decoder recovered every field including the
original JPEG bytes. Repeating with a single oversize value or
missing sample left the affected lane in JSON in all seven cases.

For a size estimate, substituting the 200-position camera and
return sequences from another run and adding eight centre stills
yielded 5,317,616 bytes before packing and 3,957,508 afterwards.
This combines unrelated clocks for sizing only. A run with many
missing samples can still exceed the limit and lose optional images.

### Ten minutes with a triggered mark and local Take

The second 30,000-turn RAM rehearsal passed with the native Linux
desk driving the mark and Take through scripted keys. All 240,000
HQ pictures arrived, 59,976 deliveries passed full comparison
(331,643,289,600 bytes), and all 30,000 camera JPEG sets and 29,988
Programme pictures and independent returns were on time. No black
or skipped presentations. Peak publisher, capture, camera JPEG,
Programme and return offsets were 16.428, 18.403, 15.293, 2.869
and 13.403 ms respectively.

The command selected capture 12136, twelve ticks after original
12124. All eight holds were confirmed at +20.069 ms from that
capture boundary. The B→F→H edit was accepted with 2,740.928 ms
to spare. All 70 camera and return positions, five alternatives and
eight centre stills matched the reference outside the stamp blocks.
The 4,088,799-byte report retained normal timing arrays. This
exercised the repeating archive-derived fixture and protected RAM
mark; no mixed SSD workload or continuous 30-second ring was tested.

The first uninterrupted 15,000-turn run (before moving that scan)
captured all 120,000 HQ pictures, completed 29,976 selected reads
and encoded all 15,000 desk sets. **It failed.** One desk set finished
at 20.144 ms, four HQ publication turns and eight capture turns were
late. All 14,988 programme Grains were read back on time, but 12 were
black in minute three: eleven late grades (peak 256.195 ms) and one
missing grade. Two consecutive black pictures interrupted output for
40 ms. The last minute alone would have passed. None of these failures
coincided with the final ring scan. A 250-turn check after moving it
verified all 128 tail slots and 238 graded outputs.

With `--grade-lead 16` the next five-minute run delivered **14,988
on-time graded programme pictures**, no skips or black. Twenty measured
grades took at least 240 ms, with a peak of 260.110 ms, inside the new
320 ms budget. That is direct evidence of using the extra time, not an
estimate of the outcomes of a different run. All 120,000 HQ pictures,
29,976 delayed reads and 128 surviving tail cells checked out. Combined
acceptance still failed: camera B was missing from JPEG set 4784, two
JPEG sets finished late, five HQ publish turns and thirteen capture
turns were late. The worst capture took 28.409 ms. With two workers in
the 150-turn overload check, even a full second of private lead left
108 black pictures out of 138. More lead covered occasional grade
latency, not insufficient throughput or the 20 ms camera deadlines.

Save `ram_window` stdout, including on a failed run. Open a complete
`replay-window-2` or older `replay-window-1` report with
`replay-desk --pipeline --window trial.json`. On ordinary runs **J**
visits the next cut on programme, even if it passed. On injected runs
it visits the incoming angle's publication instead. **C** is limited to
failed cuts. In release view, grade and output name their own camera
and source; the same turn can contain two different shots.
Use shared sources, `--desk-us`, `--grade` and `--programme` together.
The six strips align by **source frame**. For each source the desk shows
the worst shard's elapsed time for proxy verification, JPEG completion,
HQ publication and capture, then the private grade and clocked output.
Each lane uses its own release boundary. Do not sum the heights.
Amber marks misses or late work. Grey at the end is the last twelve
inputs, for which the trial ended before the scheduled reads.

Select **HQ publish** or **HQ capture** on one of its 32 slowest turns
to see the shard, its actual start offset and its longest camera step.
`slowest_shards` retains the winning shard's `start_us` and cumulative
`through_us` after each camera, sorted by descending finish then source
index. `first_camera` is zero-based. Start is measured immediately before
the first camera operation, after any phase wait and publisher preparation.
The capture step includes the selected history read and processor handoff
when applicable. `read_start_us` gives the two selected cameras' offsets
before their history copies (even camera then odd); null means no such
read on this shard. A turn `i` reads **source `i−12`**, so use that
source's missing mask, not the mask for the new capture. The desk checks
this and shows the read portion when it falls in the longest step.
`step_cpu_us` measures each camera operation separately with Linux
`CLOCK_THREAD_CPUTIME_ID`. Unlike `through_us`, these are durations,
not cumulative offsets. The desk pairs the longest wall step with that
same step's CPU time. A large difference points to time off CPU, which
can include blocking and preemption. A close match still includes
memory stalls and work inside the SDK. Neither isolates memory-copy
cost. Older reports omit CPU time. A different shard can win on every turn.

For a Linux scheduler diagnostic prefix `ram_window` with
`REPLAY_WINDOW_RUNQUEUE=1`. Each HQ and JPEG worker opens its own
`/proc/thread-self/schedstat` and samples the second field, nanoseconds
spent runnable on a CPU queue. The delta is converted to microseconds
after subtraction. The 32 ranked HQ transfers include `step_runqueue_us`
in camera order. The 32 JPEG groups have `sample_runqueue_us` covering
the group's reads and `encode_runqueue_us` covering encoding. Each queue
duration is **inside** the corresponding wall interval. Don't add it to
end-to-end latency. The reads add instrumentation overhead; use matched
unobserved runs for comparison. Missing or unusable readings are null,
and zero means no measured delay at this resolution. A sleeping MXL
reader can spend milliseconds off CPU without being runnable. Neither
the residual nor this counter identifies a competing task. See the
[kernel scheduler statistics](https://docs.kernel.org/scheduler/sched-stats.html).

`REPLAY_WINDOW_FAULTS=1` independently samples each HQ worker's
`/proc/thread-self/stat` around its transfer steps. The 32 ranked
transfers carry `step_faults` in the same order as `through_us`.
Each available pair is the increase in minor and major page faults
(fields 10 and 12); a null entry means no usable pair. The desk
reports the pair for the longest step. These counts include any
faults in the diagnostic code and say nothing about faults incurred
by another thread. A major fault alone does not establish physical
SSD traffic, especially with compressed RAM swap.

For an isolated first-write comparison, set `REPLAY_WINDOW_PREFAULT=1`
in `ram_window`. Before selecting the epoch, each HQ writer checks
every header in the newly created private domain. The pinned POSIX SDK
initialises discrete headers with index zero and no valid slices.
The writer opens each slot for mutation, touches its payload pages
and cancels the mutation. No Grain is committed. Opening can change
the header even if cancelled, so this experiment requires a fresh
domain, a single writer and no other users during setup. Discard
the domain on error. The report includes `prefault_hq`; setup time
includes this work. Pages can still be reclaimed later.

In four 727-turn runs (off / on / on / off), the worst HQ
publication within the first five ticks finished at +13.670 /
9.096 / 10.031 / 14.349 ms. The two prepared runs passed and
showed zero faults in all 32 ranked publisher transfers each.
Both unprepared runs showed 1,350 minor faults per camera in the
ranked startup transfers. The first run failed on tick 224 at
+20.366 ms, with zero faults and 9.960 ms of runnable delay across
A and B. All four delivered the same verified camera counts, proof
JPEGs, retained camera and return images and return length vectors.
Preparation targets startup only. Keep it opt-in while qualifying
the private rehearsal domain.

Two observed 1,500-turn, 10 s delay trials with four grade workers
passed locally. The inherited 16 logical CPUs allowed one F publish
step (source 1,014) to take 11.306 ms, of which 0.632 ms was thread
CPU and **10.649 ms runnable wait**. That shard finished at +19.472 ms.
In the 32 worst-finishing two-camera publishing shards, runnable wait
accounted for 44.867 of 48.720 ms outside thread CPU in aggregate.
For capture the corresponding sum was 30.796 of 34.414 ms. These
are selected tails, not averages or an explanation of earlier runs.

Restricting the **whole process** to CPUs 0–7 (one thread per physical
core here) raised those wait sums to 82.732 and 130.966 ms. JPEG E
at source 766 spent 4.123 of 4.883 ms of its encode step waiting
runnable. Conversely H at 646 spent 5.192 ms sampling with zero
measured runnable wait. Do not count the entire sampling interval
as scheduler delay or treat this as evidence for pinning.

In a 3,000-turn loan trial (same timing as the five-minute run), the
late capture at source 423 finished at 20.691 ms. Its C/D shard started
at 4.068 ms and used 6.449 ms of thread CPU over 16.623 ms elapsed.
D alone used 2.669 ms CPU over 12.387 ms. Late publication at source
1,342 took 3.996 ms CPU over 17.032 ms on G/H. Both missed deadlines
with more than 10 ms outside measured thread CPU. Two JPEG sets were
late and another lacked G/H, despite 2,988 timely programme outputs.
This motivates testing scheduling separately from copy throughput.

For a Linux experiment, put `--grade-cpus 1:2:3:5:6:7` immediately
after the CLF file to restrict six private grade workers to one logical
CPU each. Check `lscpu -e=CPU,CORE,CACHE` first: those indices refer to
different physical cores on this test machine only. The IDs must be
distinct, inside the inherited affinity mask and in worker order.
Each worker checks its effective mask. `grade.worker_cpus` records the
list or null for the default inherited mask. This does not reserve cores,
change other threads' masks or give media work real-time priority.

After [batching CLF cell coordinates](frame-cost.md#selecting-the-clf-tetrahedron)
we repeated the 10 s paired test with **6, 5, 4, 4, 5, 6** independent
whole-picture grade workers, inherited affinity, 5 ms quiet, 15 ticks of
lead, loans, +470/+472, four HQ and eight proxy shards, +4 ms HQ and
unshifted programme. All six 1,500-turn runs passed (72,000 HQ, 9,000
JPEG sets and 8,928 programme pictures). Across the 2,000 concurrent
release turns per setting:

| Workers | Grade p95 / peak ms | JPEG p95 / peak ms | HQ capture p95 / peak ms | Programme p95 / peak ms |
|---:|---:|---:|---:|---:|
| 4 | 70.826 / 90.785 | 4.700 / 11.028 | 10.788 / 12.361 | 2.088 / 3.949 |
| 5 | 88.108 / 110.984 | 4.803 / 7.726 | 10.835 / 14.015 | 2.158 / 4.700 |
| 6 | 95.725 / 117.650 | 4.942 / 9.281 | 10.908 / 12.486 | 2.289 / 4.734 |

Four had the lowest p95 on each lane, despite occasionally starting
grades later. Among the 32 slowest grades per run, maximum queue wait
was 3.287 ms with four workers and 0.426 ms with six. These are ranked
subsets, not maxima over every submission. Six did not buy more
throughput at the fixed 50 fps; this does not measure burst capacity.

With scheduler observations enabled, a 4/3/3/4 repeat also passed.
Three workers reduced concurrent grade p95 from 70.917 to 59.160 ms,
but the peak remained about 90 ms and the worst queue wait among
ranked jobs grew from 3.703 to 28.247 ms. JPEG p95 was within 10 µs
and programme publication peaked at +5.002 ms versus +4.012 ms.
Keep four as the comparison point for further scheduled look changes.

Four 60-second loan runs in inherited/pinned/pinned/inherited order
used the same 320 ms grade budget and 5 ms quiet interval. Pinning to
`1:2:3:5:6:7` (six distinct physical cores, three per L3 group) lowered
pooled grade p99 from 200.493 to 179.614 ms. Both configurations
delivered 5,976/5,976 on-time graded pictures. Neither passed the
combined test in either run:

| Grade workers | Late HQ publish / capture | JPEG incomplete / late |
| --- | ---: | ---: |
| Inherited | 4 / 4 | 1 / 0 |
| Pinned | 3 / 10 | 0 / 1 |

The slowest pinned capture finished at 31.986 ms; 16.476 ms of the
25.280 ms shard interval was outside its thread CPU time. A shorter
grade tail did not buy a better capture tail. Keep inherited affinity
as the default. This test did not isolate the capture threads.

After [batching CLF colour conversion](frame-cost.md#batch-colour-conversion-within-a-scanline),
three 30-second loan runs used the same grade budget, quiet interval,
4 ms HQ phase and 2–15 ms desk sampling. Five and six workers each
passed the combined check with 1,488 graded programme outputs and
1,500 complete JPEG sets. Grade peaks were 158.028 and 138.782 ms.
Four workers still overloaded: 166 missing grades and 959 late,
1,125 staged black and 44 missed cuts despite 1,488 successful MXL
readbacks. A short pass is not a sustained operating margin.

With `--paired-clips`, place `--proxy-shards 8` after the HQ phase
and before any CPU lists to give each proxy camera its own producer
and JPEG sampler. HQ capture, publication, programme selection and
grading keep their original grouping. The default uses as many proxy
shards as HQ shards. Supported counts are 1, 2, 4 and 8, at least
the HQ count. The existing duplicate fixture bank is split by camera,
not duplicated again. Each shard still contributes one JPEG batch to
the FIFO model, so changing the count also changes batch granularity.
The inspector shows both counts when they differ.

Four runs in 4/8/8/4 proxy-shard order held HQ at four shards,
10 s presentation, 40 ms sampling slack, 300 ms grade budget, six
workers, 5 ms quiet, loans, 4 ms HQ phase, 2–12 ms desk sampling and
the 1 MiB copy experiment. All passed: 6,000 complete JPEG sets,
48,000 HQ captures and 5,952 timely programme pictures. Each run
encoded exactly 187,078,911 bytes. The table pools the 1,000 fully
concurrent turns per run by layout (2,000 observations per column).

| Lane, p95 / peak in ms | Four proxy shards | Eight proxy shards |
|---|---:|---:|
| Last proxy readback check | 3.766 / 9.106 | 3.313 / 5.053 |
| Last JPEG ready | 7.680 / 10.873 | 4.993 / 6.700 |
| HQ publication | 10.773 / 14.824 | 10.783 / 12.016 |
| HQ capture | 10.834 / 11.409 | 10.856 / 12.267 |
| Grade | 92.707 / 113.482 | 91.854 / 111.447 |
| Programme publication | 1.283 / 3.809 | 2.178 / 4.053 |

Eight independent producers removed the wait behind the other camera
in each pair. Programme publication p95 increased by 0.895 ms. The
minimum modelled FIFO rate for all sets within 20 ms fell from 72 in
both four-shard runs to 62 and 63 Mbit/s. At 100 Mbit/s the worst
modelled finish fell from 15.979 to 14.010 ms. This includes the
change to smaller JPEG batches, excludes transport overhead, and
does not establish sustained reliability.

### Five-minute paired rehearsal with 30-second presentation delay

With the same eight proxy shards and four HQ shards, move publication
to source +1,470 and sampling to +1,472. A 15,000-turn run passed
all local checks, including lead-in and tail. Six lanes overlapped
for 13,500 turns (270 s). All 120,000 HQ captures, 29,976 delayed
reads and 128 tail cells verified. All 15,000 JPEG sets completed,
including one successful partial-header recheck within the original
wait budget. All 14,988 programme pictures were graded and on time,
including the first pictures of all 599 cuts. A supplied 1,863
pictures and B–H supplied 1,875 each.

| Lane | Concurrent p95 (ms) | Whole-run peak (ms) |
|---|---:|---:|
| Proxy readback check | 3.464 | 13.339 |
| JPEG complete | 5.176 | 12.321 |
| HQ publication | 11.024 | 15.718 |
| HQ capture | 11.117 | 13.978 |
| Private grade | 92.509 | 139.220 |
| Programme publication | 2.333 | 3.887 |

The 1,870,794,581 JPEG bytes averaged 49.888 Mbit/s. The FIFO
model needed 64 Mbit/s for every set within 20 ms, or 50 Mbit/s
within 40 ms. At 50 Mbit/s **all 15,000** missed 20 ms despite the
mean fitting. At 100 Mbit/s source 5,387 was worst: 8.676 ms ready,
4.47596 ms queued and 1.10848 ms for the final batch, rounded up to
14.261 ms. The local JPEG peak was a different source, 4,510.
This used the pre-row-quantisation binary at `a6f2dd5`. It is one
successful volatile trial, with synthetic clocked releases and
looped fixtures, not a disk recording or a measured network path.

A repeat at `b822a53` after row quantisation, HQ block packing and
JPEG buffer reuse also passed all counts, with one successful header
recheck and identical JPEG payload bytes. Peaks in table order were
11.202, 14.434, 17.038, 15.066, 153.124 and 7.308 ms. Both the HQ
publication and programme publication maxima occurred in the tail.
At D source 1,605 the last JPEG sampler started at +2.908 ms, spent
8.682 ms sampling and 2.844 ms encoding (0.744 ms CPU). The minimum
modelled 20 ms rates were 62 Mbit/s alone and 75 Mbit/s with either
competing profile. At 75 Mbit/s paced traffic left just 60 µs; at
100 Mbit/s it left 4.065 ms. Two successful runs with different
binaries do not establish a production failure rate.

`--proxy-cpus 0:8:4:12` after the HQ phase and before `--hq-cpus`
assigns one distinct Linux logical CPU to each proxy shard, in camera
order. The JPEG sampler shares its shard's CPU. The launcher removes
these CPUs from its inherited mask before starting HQ, programme and
grading. Explicit HQ or grade mappings must fit the remainder. This
only partitions work within this process; other software, interrupts,
SMT siblings and memory traffic can still compete. Inspect processor
topology before choosing IDs. Without this option all threads retain
their usual placement rules.

An initial comparison used 2,000 paired input turns per run, four
physical history slots, 10 s presentation delay and one tick of
sampling lag. The 1,500 concurrent turns had the following p95s:

| Proxy CPU list | Proxy MXL | JPEG | Capture | Grade | Whole run |
|---|---:|---:|---:|---:|---|
| Inherited | 5.226 ms | 8.920 ms | 11.004 ms | 91.249 ms | HQ publish late once |
| 0:8:4:12 | 8.169 ms | 8.759 ms | 11.078 ms | 95.034 ms | H unavailable once |
| 0:1:4:5 | 7.627 ms | 9.023 ms | 11.032 ms | 91.827 ms | Pass |
| 8:9:12:13 | 7.587 ms | 8.942 ms | 11.047 ms | 91.679 ms | Pass |

All 7,952 programme pictures passed. H at source 1,567 spent
10.156 ms rendering with 1.461 ms of thread CPU; the read ended
at 12.084 ms before publication started at 13.920 ms. Spreading
the four proxy threads across different physical cores passed once
per layout but increased typical proxy finish time. Keep inherited
placement as the default pending sustained comparisons.

To test HQ placement separately, put `--hq-cpus 0:1:2:3:4:5:6:7`
after `--hq-phase-us 4000` and before `--desk-us`. Each consecutive
pair lists the publisher then capture CPU for the next shard in
camera order. IDs must be distinct within this list and allowed by
the inherited mask. `hq_cpus` records the requested, checked placement.
Proxy and JPEG workers still inherit their normal affinity.

One 30-second screen per placement on the Ryzen 3700X with six grade
workers and the batched transform gave the following results. A missing
set means at least one camera absent; a late turn is counted separately.

| HQ placement | Grade placement | Absent HQ / JPEG sets | Late HQ publish / capture | Grade peak (ms) |
|---|---|---:|---:|---:|
| Logical 0–7 | Inherited | 0 / 1 | 6 / 12 | 158.923 |
| Logical 0–7 | `9:10:11:13:14:15` | 3 / 2 | 6 / 3 | 176.215 |
| Inherited | Inherited | 0 / 0 | 1 / 0 | 157.887 |
| `0:8:1:9:4:12:5:13` | Inherited | 0 / 0 | 0 / 0 | 115.219 |

Only the last passed, sharing one physical core per publisher/capture
pair via SMT. All four delivered every scheduled graded picture. In the
second run five individual HQ pictures were absent over three sources;
none happened to be selected for a delayed read. Its slowest publisher
finished at 41.170 ms with 30.235 ms outside thread CPU after starting
at 4.067 ms. These are short runs with no exclusive CPU reservation.

### Large-copy policy on Linux

On this host, glibc 2.43 reports a 12 MiB non-temporal threshold,
larger than the 5,529,600-byte HQ picture. Test a 1 MiB threshold by
prefixing **only the rehearsal command** with
`GLIBC_TUNABLES=glibc.cpu.x86_non_temporal_threshold=1048576`.
Verify the setting with the same prefix on
`/lib64/ld-linux-x86-64.so.2 --list-tunables`. The reported
`x86_rep_movsb_threshold` remained 12 MiB. This is a process-wide libc
experiment, not a guarantee about individual instructions, a portable
MXL option or a change to the recorder.

Four 30-second motion runs, default/lower/lower/default, inherited CPU
placement, six grade workers, loans, 320 ms lead, 5 ms quiet, 4 ms HQ
phase and 2–15 ms local JPEG sampling. Pooled p95 / peak offsets in ms
from each lane's scheduled boundary:

| Lane | Default | 1 MiB |
|---|---:|---:|
| Proxy MXL | 4.032 / 15.377 | 5.724 / 9.957 |
| Desk JPEG | 9.094 / 16.655 | 9.672 / 13.040 |
| HQ publish | 15.119 / 19.608 | 10.716 / 13.913 |
| HQ capture | 15.711 / 30.083 | 10.796 / 17.243 |
| Grade | 116.293 / 155.186 | 90.868 / 129.305 |
| Programme | 2.363 / 4.169 | 1.219 / 3.729 |

Both lower-threshold runs and one default run passed. The other default
run missed one JPEG set and two capture deadlines. All 5,952 scheduled
programme pictures were timely with verified grades. Proxy and JPEG p95
**worsened** while HQ improved; keep both in the combined test.

Repeat with 60 seconds per run, same order and grade timing probes
enabled. All four passed individually: 96,000 HQ captures, 12,000
JPEG sets, 23,904 delayed reads and 11,952 on-time graded outputs.
At the lower threshold the worst HQ publication and capture offsets
were 14.431 and 13.895 ms versus 19.577 and 19.524 ms at default.
Grade p99 fell from 119.274 to 94.673 ms. The proxy trade-off repeated:
proxy MXL p95 4.082 → 5.822 ms, JPEG p95 9.062 → 9.888 ms. All
four reports retained the same 20 ms acceptance threshold.

The first uninterrupted five-minute trial at 1 MiB **failed** the
combined check on two turns. All 120,000 HQ pictures, 29,976 delayed
reads and 128 surviving cells verified. All 14,988 graded outputs
were timely (grade peak 115.532 ms, programme peak 3.296 ms).

* Turn 945: F was unavailable to the JPEG sampler. The final proxy
  verification finished at 15.596 ms and the incomplete JPEG set at
  16.119 ms. Neither aggregate identifies F's publication time.
* Turn 5,538: capture of source 5,537 finished at 21.785 ms. The
  G/H shard started at 4.059 ms and spent 4.962 ms on CPU over
  17.726 ms elapsed. Neither camera made a delayed read on that turn.

The last three minutes passed in isolation. They are not a five-minute pass.

The next uninterrupted repeat, with per-camera miss timing enabled,
**passed all local checks for five minutes**. All 120,000 HQ captures,
29,976 delayed reads, 128 surviving cells, 15,000 eight-camera JPEG
sets and 14,988 graded programme pictures passed. Peak offsets in ms:

| Proxy verified | JPEG ready | HQ published | HQ captured | Grade (320 ms budget) | Programme |
|---:|---:|---:|---:|---:|---:|
| 18.997 | 19.794 | 16.320 | 16.550 | 130.988 | 3.044 |

That leaves just **206 µs** at the tightest JPEG deadline. The
49.888 Mbit/s JPEG payload would miss two 20 ms deadlines even at
250 Mbit/s in the FIFO model. No whole rate up to 1,000 Mbit/s
passed every 20 ms check; 50 Mbit/s passed every 40 ms check.
This is one pass in two at this copy setting, with a 15 ms sampler
cutoff, short volatile history and local loopback. It does not
establish repeatability, a 12 ms bridge cutoff or network delivery.

Repeat at the bridge's +12 ms cutoff (desk starts at +2 ms), with
four 60-second trials in 4/6/6/4 ms HQ phase order. Both HQ lanes
move together. Each phase passed once and missed one JPEG set once.
All 11,952 graded programme pictures were timely. Pooled p95 offsets:

| HQ phase | Proxy verified | JPEG | HQ publish | HQ capture | Grade |
|---|---:|---:|---:|---:|---:|
| 4 ms | 5.735 | 9.688 | 10.767 | 10.834 | 91.186 |
| 6 ms | 4.578 | 8.278 | 12.869 | 12.960 | 93.993 |

At 4 ms, H source 502 returned unavailable at +12.097 ms, before
publication began at +14.750 ms. At 6 ms, G source 606 returned
unavailable at +2.113 ms despite almost 10 ms left. Its read interval
(2.082–2.113 ms) overlapped publication (2.027–2.098 ms). These
timestamps alone do not identify the SDK status. The later phase
improved typical proxy times but left only 1.012 ms of capture margin
at the worst turn. Keep 4 ms for comparison.

One uninterrupted five-minute run at 4 ms with the +12 ms cutoff and
the whole-row finite check **failed on one camera**. B at source
13,780 returned `pending` at 12.122 ms. Downsampling began at 2.206 ms
and the publish call ran from 12.397 to 12.427 ms. In that turn D's
HQ publication took 7.656 ms elapsed and 0.675 ms on CPU. That is a
different thread; it does not establish why B was late. All 120,000
HQ pictures, 29,976 reads, 128 surviving cells and 14,988 graded
outputs passed. The other 14,999 JPEG sets were complete.

### All eight angles, five minutes with the bridge cutoff

With the partial-header check below, one uninterrupted 10 s delay
rehearsal passed at the +12 ms cutoff. This used four two-camera
shards, five physical slots, paired moving fixtures, HQ offset 470,
lag 472, a 4 ms HQ phase, grade lead 15, six workers with 5 ms quiet
time, loans and the process-local 1 MiB copy threshold. Affinity
was inherited. All 15,000 input turns and the programme tail passed;
14,500 turns (290 s) had all six lanes scheduled together.

| Lane | Concurrent p95 (ms) | Whole-run maximum (ms) |
|---|---:|---:|
| Proxy MXL | 3.901 | 11.382 |
| Eight JPEGs | 7.977 | 14.929 |
| HQ publication | 10.766 | 14.979 |
| HQ capture | 10.842 | 15.374 |
| Grade (300 ms budget) | 92.967 | 131.158 |
| Programme | 1.304 | 3.681 |

Verified 120,000 HQ captures, 29,976 reads, 128 surviving cells and
14,988 timely graded programme pictures, including 599 cuts. A supplied
1,863 pictures and each other camera 1,875. All 15,000 JPEG sets
completed; one partial header required the extra check. The payload
was 1,870,794,581 bytes. The FIFO model needed 75 Mbit/s for every
20 ms deadline, with just 86 µs to spare, or 50 Mbit/s for 40 ms.
At 100 Mbit/s the peak was 17.476 ms. This is one local pass with
synthetic publication timing, no disk and no actual network link.

The same binary with 30 s delay (HQ offset 1,470, lag 1,472) failed
one JPEG set in 15,000. All 14,988 programme pictures, 120,000 HQ
captures, 29,976 reads and 128 surviving cells passed. F at source
7,091 returned `pending` at +12.148 ms. Publication began at +12.756
and finished at +12.779 ms. Rendering took 8.821 ms elapsed but
2.122 ms thread CPU. No partial-header rechecks were needed. This is
a separate failure mode: a second header check cannot recover a picture
not yet published. Peak HQ capture was 19.703 ms, only 0.297 ms clear.
All six lanes were scheduled together for 13,500 turns (270 s).

### Following a picture in the inspector

Use **T** or click the time-axis label to align by **scheduled release
tick**. The blue lane name identifies the observation that stays selected.
Click a lane's bar first to follow a particular measurement. Each row
shows its own original source frame in release mode. Grade work is
aligned to its scheduled read, not completion; programme is aligned
to its publication boundary. The display includes the output tail
after input stops. Press **T** again to follow the selected observation
back to its source picture. Coinciding release ticks are a clue to
resource contention, not evidence that jobs ran simultaneously.

Press **O** from an input or grade to inspect the scheduled output for
that source. From programme, **O** returns to the corresponding grade.
On a timely graded output, the two margins compare that source's
grade with its private deadline and its publication with the end of
its scheduled 20 ms turn. They are separate budgets. In release view
the grade visible directly above programme is for a different picture.
**C** advances from the selected lane's source to the next missed cut
and wraps. The shortcut names the incoming angle and source before
the jump, including when programme is several seconds behind proxies.
In release mode the cursor changes turns to preserve the picture.
There is no output link for the final twelve unselected source frames.

For the slowest 32 completed grades, select **Private grade** and use
**W** for the peak. `grade.slowest_jobs` preserves one row per picture
in descending finish order, earliest source first on ties. Offsets
start at the scheduled delayed read. The inspector shows durations:

* **Input** ends just before the nonblocking submit. It includes wake-up,
  other cameras ahead in the shard, capture and delayed read.
* **Queue** ends when the worker takes the job. It includes channel and
  scheduling time, not just time waiting behind other grades.
* **Render** includes cooperative sleeps. Thread CPU and elapsed sleep
  are observations inside this interval, not extra costs to add to it.
* **Check + offer** covers byte verification and reaching the private
  result slot, not the later clocked MXL publication.

The JSON worker index starts at zero, the screen at one. Missing or
declined grades have no render observation. These rows describe the
slow tail, not a sample of typical throughput.

In a 250-turn four-worker overload with 320 ms budget, the slowest
grade (source 210) took 453.823 ms: 8.507 to submit, 326.422 in
queue, 112.568 rendering and 6.326 to verify and offer. Its deadline
had already passed at dequeue. On the release clock **O** links grade
turn 223 to black output turn 240. Of the 238 outputs, 87 were black
(16 grades missing and 71 late). The six-worker control delivered
238 timely grades. For the slowest 32 completed jobs in each run,
median queue time fell from 295.703 to 0.132 ms while median render
time was similar (103.094 vs 105.792 ms). A longer grade budget alone
does not remove a sustained queue. The black-output diagnosis names
the interval that crossed the deadline only when that job was retained.

For runs longer than one minute the overview has one segment per
three-second page. Amber height shows the fraction of affected positions
on that page, with a 3 px minimum so a single incident stays visible.
Hover for the exact count and target lane and position. Click it to reach
the first affected position, or a clean page to find its least spare
time. The counter counts distinct frames or release turns on the
selected axis. A grade miss and the resulting black picture affect
one source frame, but their deadlines occur on different turns.

Click a frame or step with ←/→. Use ↑/↓ to select a scheduled lane.
Stepping holds that lane while it has a scheduled observation. **W**
finds its largest measured duration even if its badge shows a fault
count. Missing durations are excluded. **M** advances to the next affected
source across pages or the least spare time in a passing run.
Click a lane's fault count or press **N** on the selected lane to jump
to its next run of faults. A single run shows its inclusive endpoints;
multiple runs show their count. The range follows the active clock,
including across page boundaries. Hover a bar for its lane, timing
or fault, source and Grain or release turn. Grey unscheduled cells
cannot select a different lane. Page Up/Down move 150 pictures. Check the input
letter and original Grain before diagnosing the grade. Black staged
and skipped are distinct: a skipped output never reached the receiver.
The report checks local deadlines, not a physical desk link.
The inspector opens on the first missed cut, otherwise the longest
programme gap, otherwise the first local fault or least remaining margin.
**C** or the missed-cut count cycles through failed camera changes.
The output detail follows that programme picture to its original grade,
including in release mode where the adjacent grade is a different source.
Press **G** or click **Longest gap** to inspect the first picture in the longest run
without an on-time graded programme picture. Black, late and skipped
outcomes count once per source. A missed cut is a failed first picture
after a scheduled camera change, not a claim about switcher tally.

### How much time remains to send those JPEGs?

Select **Desk JPEG** in the eight-input inspector. **L** or a click
on the model line cycles through 100, 150, 250, 50 and 75 Mbit/s.
The p95 and late counts cover the whole run, not the selected picture.
Hover for the minimum whole rates. A missing set suppresses the model;
**N** then visits JPEG incidents. The local verdict and the measured
lane timings do not change when the model rate changes.

On reports with peak evidence, **K** or the model's peak time selects
the source whose last bit would finish furthest from its own boundary.
**W** still goes to the slowest local JPEG set. The two can differ.
`desk.slowest_batches` retains the last finishing shard on the 32
slowest local sets (earliest source and lowest camera break ties).
Select JPEG at one of those sources to see its camera group, start
offset, sampling interval including any wait, and RGB/JPEG elapsed
and thread CPU times. The shard completing last need not contain a
missing camera. An incomplete set encodes only the pictures available;
the batch breakdown never upgrades its status. These are local
measurements before the modelled link.

Two further 1,500-turn local runs with the contiguous RGB conversion
and block HQ packing passed. With eight proxy shards, the last group
at the worst local set was B at source 1,204: start +2.073, read
1.821, encode 4.013 (0.789 CPU), finish +7.907 ms. With four it was
C–D at 576: start +2.136, read 3.972, encode 6.270 (3.221 CPU),
finish +12.378 ms. On the same four-shard run E–F at 538 spent
7.945 ms sampling but only 1.527 ms encoding. Slow completion alone
does not identify a slow codec. CPU time does not explain the full
elapsed interval in either peak.
At the model peak the desk shows the measured ready time of the last
shard, the modelled queue ahead of it and the service time for the
last batch. Replies from that set released in the same final µs count
as one batch. Queue includes any unfinished earlier replies, including
from prior sets. These three numbers round independently; the amber
peak uses the exact 20 ms comparison. Move one frame to see totals.

In a 500-set run the slowest local JPEG set was 494 (12.497 ms).
At 100 Mbit/s the worst modelled set was 297: ready at 9.156 ms,
5.489 ms queued and 2.414 ms to send the last batch, finishing
at 17.059 ms. At 50 Mbit/s that same set finished at 27.072 ms.
All 500 local sets passed, but at 50 Mbit/s every set missed the
20 ms model deadline. None missed 40 ms.

`desk.miss_checks` retains the first 32 failed **camera** checks in
source then camera order. For these, the inspector shows that camera's
exact read and publication intervals in ms from the source boundary.
Use **L** to cycle retained cameras at the same source. `render_start_us`
in JSON marks the start of downsampling. Where `render_cpu_us` is
present, compare that thread's CPU time with the elapsed render
interval ending at `publish_start_us`. The gap can include time off
CPU but does not identify the cause. A late render start is separate
from a long render. These are times around API
calls. If the read returned before publication began, that check could
not have seen the new picture. Overlapping calls do not locate the
instant of commitment. This instrumentation does not retry a miss.

Where `sampler` is present, `previous_finish_us` belongs to the
same JPEG worker on the preceding turn, measured from that turn's
boundary. Subtract 20,000 µs and the scheduled sample phase to see
how far prior work ran into this sampling window. A slow batch on
another worker cannot establish that overlap. `first_check_us`
is the worker's first camera check this turn. The difference to
`check_us` includes any earlier camera reads in that group.
`between_runqueue_us` measures runnable wait between the preceding
finish and this first check when scheduler accounting is available.
It excludes sleep and cannot explain all wake delays. Both previous
finish and intervening wait are absent on the first turn. The 20 ms
JPEG deadline remains separate from the configured proxy wait limit.

Newer observations include the final exact-index bridge `status`:
`empty` means no head yet, `pending` means too early or timed out,
and `rejected` originally covered an expired, invalid, incomplete or
changed picture. Detailed reports separate `expired` (outside readable
history), `wrong_index`, `bad_layout` (including missing payload),
`incomplete` (slice count), and `post_copy` (failed second check).
With those distinctions `rejected` means the SDK header carried the
invalid flag. These describe the read itself, not subsequent availability.

One 15,000-turn run with five physical slots, the three-row accumulator,
10 s output delay, 40 ms sampling slack and the original A/C/E/G
rotation passed all HQ and programme checks. Two of the 15,000 JPEG
sets failed despite a proxy publication/readback peak of 10.660 ms.
The two exact checks returned the original `rejected` status: H at
source 50 checked at 2.099–2.104 ms against publication at 2.051–2.103 ms;
D at 3,083 checked at 2.179–2.198 ms against 2.130–2.185 ms. Both
overlapped the writer with time left before the 12 ms cutoff. One
was before the 14,500-turn concurrent interval, the other inside.
The coarse code cannot identify the failing check retrospectively.

To isolate the read path, two threads exchanged 100,000 successive
proxy indices on a single five-slot MXL Flow. One published complete
pictures and waited for acknowledgement before advancing. The other
varied the sampling phase over 20 µs and requested the exact index
with a 10 ms budget. This was an unpaced overlap test, not 50 Hz
production. The bridge rejected 64 incomplete headers before copying.
The first eight diagnostic checks immediately afterwards all succeeded.
The SDK had returned success with a matching index and layout, no
invalid flag and fewer valid slices than required. This establishes
the failed condition, not its cause inside the SDK.

For a partial header only, a waiting proxy reader now makes one
nonblocking check of the original index if time remains. It validates
the complete header before and after the copy. The next run delivered
100,000 exact pictures, including 2,439 second checks. The first and
last eight bytes carried the expected sequence number on every accepted
picture. Overlap frequency varies with scheduling; compare correctness,
not the count of collisions. No change to immediate sampling, HQ reads,
the common cutoff or the handling of failed post-copy validation.
`desk.slice_rechecks` counts camera checks, `desk.slice_recovered`
counts those that passed the second check. A failed check still costs
the set and a late JPEG still fails the run.

A deliberately short 2–3 ms sampling window over 250 turns produced
373 missing cameras across 210 sets. Of the first 32 missing cameras,
31 checks ended before publication began. At source 5, B's check ran
from 2.155 to 3.092 ms and publication from 3.644 to 3.666 ms. All
238 programme outputs passed but this run failed the combined check.
The short cutoff is for testing the diagnostics only.

`desk.payload_model` uses the measured release time and bytes of each
shard's complete JPEG reply. It orders replies by release across turns
and retains FIFO backlog. The last bit of the last reply for a source
tick must leave **before** the selected boundary. The two minimum-rate
fields search whole Mbit/s through 1,000 and return null if none pass.
An incomplete input set suppresses the entire estimate. `clean` still
describes local work only. This estimate excludes network and protocol
overhead, propagation, competing traffic, client decoding and display.

On newer reports, select JPEG and press **Y** or click **JPEG only**
to compare two additional FIFO models at the same link speed and
source. **Burst +24** adds 60,000 bytes at each 20 ms boundary.
**Paced +24** adds 1,200 bytes every 400 µs. Both inject a synthetic
24 Mbit/s outbound stream starting at the first proxy tick, as if
already running during the entire rehearsal. They use the same actual
JPEG bytes and release times. **L** changes speed, **K** finds that
scenario's peak; **W** still selects the measured local peak.

`desk.payload_model.outbound_24mbps.{burst,paced}` measures the
effect on JPEG delivery only. The competing stream enters first on
ties. A long backlog can outlive the test; a finite passing trace
is not a steady-state capacity guarantee. This is a payload-only
model, with neither packet headers nor an actual programme encoder.
An early burst can finish before the JPEGs arrive, while pacing can
place a packet immediately ahead of a reply. Neither pattern is
uniformly better. The local verdict is independent of all three models.

### Shared link at ten seconds of output delay

With the block HQ packer, contiguous RGB conversion, eight proxy shards
and four HQ shards, a five-minute 10 s delay run (+470 publication,
+472 capture, 15 ticks for grading) passed all local checks. It had
14,500 fully concurrent turns. All 120,000 HQ inputs, 29,976 reads,
128 tail slots, 15,000 JPEG sets, 14,988 programme pictures and 599
cuts passed. No slice rechecks. Whole-run peaks were 8.993 ms proxy
readback, 10.871 JPEG, 13.936 HQ publication, 14.568 capture, 136.021
grade and 3.866 programme. At source 8,248 H began at +2.535 ms and
spent 7.492 sampling and 0.844 encoding (0.833 thread CPU). Select
JPEG and use W to inspect this group; hover it for run configuration.

The 1,870,794,581 bytes of JPEG payload averaged 49.888 Mbit/s.
Replaying the same measured batches through three FIFO models:

| Traffic | Minimum Mbit/s at 20 / 40 ms | 75 Mbit/s p95 / peak ms | 100 Mbit/s p95 / peak ms |
|---|---:|---:|---:|
| JPEG only | 63 / 50 | 16.517 / 17.270 | 13.189 / 13.945 |
| Plus 24 burst | 75 / 74 | 19.771 / 19.772 | 14.828 / 14.829 |
| Plus 24 paced | 74 / 74 | 16.879 / 19.091 | 13.438 / 15.108 |

With competing traffic at 50 Mbit/s, **14,998 of 15,000** missed
even 40 ms in both models; the last JPEG set took over 143 seconds
to drain from its boundary. At 75 Mbit/s burst left just 228 µs
before 20 ms. At 100 Mbit/s pacing improved p95 but lost the peak
comparison by 279 µs. Treat 100 Mbit/s as a starting point for a
real shared-path test, not a promise of 20 ms glass-to-glass.

For the shared motion fixture with 4 ms HQ phase and 2–12 ms proxy
sampling, a further 1,500-turn local run passed every check. The last
JPEG finished by 13.823 ms. Here is what the FIFO model predicts for
the same run, measured from each original source boundary:

| Payload Mbit/s | Last bit p95 / peak | ≥20 ms | ≥40 ms |
| ---: | ---: | ---: | ---: |
| 50 | 27.583 / 28.471 ms | 1,500 | 0 |
| 75 | 20.287 / 21.796 ms | 133 | 0 |
| 100 | 17.029 / 18.458 ms | 0 | 0 |
| 150 | 14.038 / 15.846 ms | 0 | 0 |
| 250 | 12.167 / 14.829 ms | 0 | 0 |

The minimum whole rates for this trace were 87 Mbit/s for 20 ms and
50 Mbit/s for 40 ms. At the latter rate the average payload alone uses
99.8% of the link. Even at 100 Mbit/s just **1.542 ms** remains at the
peak for everything after serialization to meet a 20 ms target. This
is why the $/hour calculation uses bytes transferred but a link should
not be provisioned at that average.

With 3 ms HQ phase and the simulated sampler allowed to wait from 2
to 15 ms, the next run delivered 1,500 complete sets. Verification
peaked at only 10.583 ms, so it does not establish that the longer wait
was needed. JPEG finish peaked at 17.514 ms. The same **187,078,911
bytes** now required **147 Mbit/s** for all modelled sets to clear in
20 ms. Three sets exceeded the budget even at 100 Mbit/s. The minimum
for 40 ms remained 50 Mbit/s. Don't use the 87 Mbit/s result as a
service guarantee, or the 40 ms case as permission to block edits.
