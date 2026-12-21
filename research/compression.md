# JPEG XL for 1080p50 replay

On an AMD Ryzen 7 3700X, lossless JPEG XL at effort 1 reduced v210 bandwidth
from **276 to 114 MB/s** per stream (2.43×). Decoding restored every sample
exactly. Higher lossless efforts saved relatively little space for the CPU cost.

| Mode | MB/s at 50 fps | Encode ms/frame | Decode ms/frame | Cores to encode / decode |
|---|---:|---:|---:|---:|
| Lossless, effort 1 | 113.92 | 28.98 | 35.52 | 1.45 / 1.78 |
| Lossless, effort 3 | 98.42 | 214.82 | 164.73 | 10.74 / 8.24 |
| Lossy, distance 0.5, effort 1 | 33.90 | 113.52 | 46.94 | 5.68 / 2.35 |

The Rust benchmark used libjxl 0.11.2 to encode the 10-bit Y, Cb and Cr
planes as three independent grayscale codestreams, preserving 4:2:2 sampling.
Timings are single-threaded medians of 11 in-memory runs after two warm-ups,
excluding format conversion and disk I/O.

Core estimates divide frame time by the 20 ms frame budget and assume ideal
parallelism across frames. The input was one [8-bit photograph](https://images.unsplash.com/photo-1470770841072-f978cf4d019e)
converted to 1920×1080 BT.709. Verify sustained multicore throughput and
compression on native 10-bit camera footage before sizing a system.
