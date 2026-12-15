# R2 replay latency experiment

From the repository root, with the bearer token in `.r2-api-token`:

```sh
cargo run --release -p r2-bench -- --account-id <ACCOUNT_ID> --rounds 3 > samples.jsonl
```

The Rust client uses the **Cloudflare REST [Upload Object](https://developers.cloudflare.com/api/resources/r2/subresources/buckets/subresources/objects/methods/upload/) and [Get Object](https://developers.cloudflare.com/api/resources/r2/subresources/buckets/subresources/objects/methods/get/) endpoints**. The documented REST upload limit is 300 MB. These measurements include the API gateway. A Worker serving an R2 binding would need its own measurements.

By default it looks up `replay-mxl-bench-oc`, requesting the Oceania location hint if creating the bucket. It reports the bucket's returned location; Sydney cannot be selected. For an already provisioned bucket use `--bucket NAME --existing-bucket`. The bucket is retained; the client deletes only this run's randomly prefixed objects, including on ordinary errors. If interrupted, the prefix is printed on stderr.

`--existing-bucket` skips bucket management only. Cloudflare's [R2 token guide](https://developers.cloudflare.com/r2/api/tokens/#permissions) documents the bucket-scoped **Object Read & Write** token as S3-compatible API only. For this REST benchmark, use a token with **Workers R2 Storage Write** on the target account.

Each round PUTs one new object of each size (1, 4, 16, 64 and 256 **decimal MB**), in shuffled order, and immediately GETs each object after its PUT succeeds. After all rounds it shuffles the entire corpus and GETs each object once more. These are whole-object, recently written reads; they don't simulate a cold archive. Budget **341 MB uploaded and 682 MB downloaded per round**, plus protocol overhead. The client uses one persistent HTTP/1.1 connection where possible, one request in flight, no application retries, and an in-memory payload prepared before timing.

## Reading a sample

All times are measured on one client using a monotonic clock. “First/last byte” means the first/last non-empty body callback, not header arrival or a packet timestamp. Socket buffering can inflate apparent upload bandwidth on small objects.

| Field | Interval |
|---|---|
| `upload_ms`, `upload_mbps` | First to last outgoing PUT body callback; decimal megabits per second. |
| `confirm_ms` | Last outgoing body callback to completed successful PUT response. Includes network and API overhead. |
| `put_total_ms` | Start of PUT request through confirmation. Use this for effective ingest throughput. |
| `write_to_first_ms`, `write_to_last_ms` | First outgoing PUT body callback to first/last GET body callback, including the wait for confirmation. |
| `get_first_ms`, `get_last_ms` | GET request start to first/last body callback. Available for both immediate and shuffled reads. |
| `put_new_connections`, `get_new_connections` | Number of new connections opened by that request; zero means a reused connection. |

Compare distributions **by size and phase**. Three rounds are a smoke test. For a latency budget, collect more rounds on the studio link, including during busy periods.

## Translating this to replay

At essence rate `R` Mb/s a `C` MB chunk represents `8 × C / R` seconds of media. For example, at 100 Mb/s a 4 MB chunk fills in **320 ms**, while a 64 MB chunk takes **5.12 s**. If capture fills a chunk before PUT, add this fill time to `write_to_first_ms` for a live-edge first-byte estimate, or to `write_to_last_ms` if the player waits for a complete chunk. Add notification, decode, and playout buffering separately. For an already archived seek, start with the random-phase GET times instead.

For one sequential writer, compare `put_total_ms` with the chunk's media duration; likewise compare `get_last_ms` with that duration for a sequential reader. A studio can receive its first byte quickly and still fall behind in sustained playback. Use the sum of simultaneous essence rates when estimating link capacity; this serial benchmark doesn't measure concurrent multi-flow performance.

## Cold random seek to video playout

```sh
cargo run --release -p r2-bench -- --seek --trials 20 --account-id <ACCOUNT_ID> --bucket dmf-replay-test --existing-bucket > seeks.jsonl
python3 r2-bench/summarize-seeks.py seeks.jsonl
```

This measures the storage-to-raw-frame path for an already known recording. It archives identical synthetic 640×360, 25 fps, packed 10-bit 4:2:2 video (115.2 Mb/s) in two layouts: **8 frames / 4.608 MB** and **64 frames / 36.864 MB** per object. Within the 192-frame recording it picks distinct random seek targets with at least two seconds remaining. The seed is fixed so that runs can be compared. Each target is tested in both layouts and both read modes; layout order is shuffled and whole/range order alternates by trial. Archive creation and authentication are outside the stopwatch.

Both read modes use the same libcurl HTTP/1.1 connection pool against R2's signed S3-compatible endpoint. The REST endpoint returned `200` and ignored `Range` in a live probe. Each seek starts with **no retained local frame data**; this does not force cold DNS, TLS, or Cloudflare storage caches. Whole GETs stream frames before the response finishes; range GETs request exactly the portion of each touched object required for the 50-frame window. Ranges must return `206`, the expected `Content-Range` and byte count. There is one GET in flight; the next object's request starts as soon as the current one finishes.

- `first_frame_ms`: seek to arrival and assembly of the complete target frame.
- `playout_ms`: seek to release of the first frame by a headless 25 fps consumer, after buffering five frames including the target. All 50 frames are checked for the expected frame-specific pixel values at their start and end. No GPU, MXL ring, ST 2110 output or monitor latency is included.
- `late_frames`, `stall_ms`: frames unavailable at their scheduled output deadline, and accumulated delay during the first two seconds of media. A late frame shifts subsequent deadlines; one stall isn't counted repeatedly. `bytes` and `requests` cover the entire seek.

Twenty samples per layout and strategy give an exploratory nearest-rank p95, not a production tail bound. Fixture objects live under a unique run prefix and are deleted after the test; only the JSON Lines measurements are retained locally.
