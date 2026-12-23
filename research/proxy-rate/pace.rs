//! Persistent FFmpeg loopback or separate NUT encoder/decoder processes
//! per camera. Completion is receipt of a full decoded picture report.
use super::{FRAME, codec};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_millis(20);
const WARM: usize = 50;

struct Wire {
    mbps: u64,
    state: Mutex<Queue>,
}

// Model a separate 24 Mbit/s output sharing the FIFO. Insert releases
// at their exact nominal times, even while all forwarders are asleep.
struct Background {
    start: Instant,
    turns: usize,
    phase: Duration,
    parts: usize,
    sent: usize,
    peak: Duration,
    late: usize,
}

struct Queue {
    end: Instant,
    bytes: u64,
    bulk: Option<Background>,
}

fn service(bytes: u64, mbps: u64) -> Duration {
    Duration::from_nanos((8000 * bytes).div_ceil(mbps))
}

impl Queue {
    fn advance(&mut self, now: Instant, mbps: u64) {
        let Some(b) = &mut self.bulk else { return };
        while b.sent < b.turns * b.parts {
            let tick = b.start + PERIOD * (b.sent / b.parts) as u32;
            let release = tick + b.phase + (PERIOD / b.parts as u32) * (b.sent % b.parts) as u32;
            if release > now {
                break;
            }
            self.end = self.end.max(release) + service(60_000 / b.parts as u64, mbps);
            b.sent += 1;
            if b.sent.is_multiple_of(b.parts) {
                let elapsed = self.end.duration_since(tick);
                b.peak = b.peak.max(elapsed);
                b.late += usize::from(elapsed >= PERIOD);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_respects_release_phase_and_carries_proxy_backlog_across_ticks() {
        let start = Instant::now();
        let mut q = Queue {
            end: start + Duration::from_millis(11),
            bytes: 0,
            bulk: Some(Background {
                start,
                turns: 3,
                phase: Duration::from_millis(8),
                parts: 1,
                sent: 0,
                peak: Duration::ZERO,
                late: 0,
            }),
        };
        q.advance(start + Duration::from_millis(7), 40);
        assert_eq!(q.bulk.as_ref().unwrap().sent, 0);
        q.advance(start + Duration::from_millis(8), 40);
        assert_eq!(q.end - start, Duration::from_millis(23));
        q.end += service(40_000, 40);
        q.advance(start + Duration::from_millis(100), 40);
        let b = q.bulk.unwrap();
        assert_eq!(b.sent, 3);
        // First two are blocked for 3 ms; the last ends exactly at 20 ms.
        assert_eq!(b.peak, Duration::from_millis(23));
        assert_eq!(b.late, 3);
        assert_eq!(q.end - start, Duration::from_millis(60));
    }
}

impl Wire {
    // Share a serialization clock. Never hold the lock while waiting
    // for the wire or for a particular receiver's pipe to drain.
    fn forward(&self, mut source: impl Read, mut sink: impl Write) {
        let mut chunk = [0; 1400];
        loop {
            let n = source.read(&mut chunk).unwrap();
            if n == 0 {
                return;
            }
            let end = {
                let mut state = self.state.lock().unwrap();
                let now = Instant::now();
                state.advance(now, self.mbps);
                state.end = state.end.max(now) + service(n as u64, self.mbps);
                state.bytes += n as u64;
                state.end
            };
            thread::sleep(end.saturating_duration_since(Instant::now()));
            sink.write_all(&chunk[..n]).unwrap();
        }
    }
}

fn angle(
    raw: &[u8],
    phase: usize,
    turns: usize,
    start: Instant,
    wire: Option<&Wire>,
) -> Vec<Instant> {
    let mut encoder = Command::new("ffmpeg");
    encoder.args([
        "-v",
        "error",
        "-filter_complex_threads",
        "1",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuvj420p",
        "-s",
        "320x180",
        "-r",
        "50",
        "-i",
        "pipe:0",
        "-map",
        "0:v",
        "-threads",
        "1",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-tune",
        "zerolatency",
        "-crf",
        "23",
        "-x264-params",
        &codec(10),
        "-force_key_frames",
        &format!("expr:eq(mod(n,10),{phase})"),
    ]);
    if wire.is_some() {
        encoder.args(["-flush_packets", "1", "-f", "nut", "pipe:1"]);
    } else {
        encoder.args([
            "-f",
            "null",
            "-",
            "-threads",
            "1",
            "-dec",
            "0:0",
            "-filter_complex",
            "[dec:0]null[out]",
            "-map",
            "[out]",
            "-threads",
            "1",
            "-flush_packets",
            "1",
            "-f",
            "framecrc",
            "pipe:1",
        ]);
    }
    let mut child = encoder
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let encoded = child.stdout.take().unwrap();
    let count = turns + WARM + 5;
    let times = thread::scope(|scope| {
        let mut decoder = wire.map(|_| {
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-xerror",
                    "-threads",
                    "1",
                    "-probesize",
                    "32",
                    "-analyzeduration",
                    "1",
                    "-f",
                    "nut",
                    "-i",
                    "pipe:0",
                    "-map",
                    "0:v",
                    "-threads",
                    "1",
                    "-fps_mode",
                    "passthrough",
                    "-enc_time_base",
                    "1:50",
                    "-flush_packets",
                    "1",
                    "-f",
                    "framecrc",
                    "pipe:1",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        });
        let output = if let Some((wire, decoder)) = wire.zip(decoder.as_mut()) {
            let sink = decoder.stdin.take().unwrap();
            scope.spawn(move || wire.forward(encoded, sink));
            decoder.stdout.take().unwrap()
        } else {
            encoded
        };
        let receive = scope.spawn(move || {
            let mut times = Vec::with_capacity(count);
            let mut clock = false;
            for line in BufReader::new(output).lines() {
                let line = line.unwrap();
                if let Some(timebase) = line.strip_prefix("#tb 0:") {
                    assert_eq!(timebase.trim(), "1/50");
                    clock = true;
                }
                if line.starts_with('#') {
                    continue;
                }
                assert!(clock);
                let at = Instant::now();
                let mut fields = line.split(',').map(str::trim);
                assert_eq!(fields.next(), Some("0"));
                for _ in 0..2 {
                    assert_eq!(
                        fields.next().unwrap().parse::<usize>().unwrap(),
                        times.len()
                    );
                }
                assert_eq!(fields.next(), Some("1"));
                assert_eq!(fields.next().unwrap().parse::<usize>().unwrap(), FRAME);
                let crc = fields.next().unwrap().strip_prefix("0x").unwrap();
                u32::from_str_radix(crc, 16).unwrap();
                times.push(at);
            }
            assert_eq!(times.len(), count);
            times
        });
        for (i, picture) in raw.chunks_exact(FRAME).cycle().take(count).enumerate() {
            let due = start + PERIOD * i as u32;
            thread::sleep(due.saturating_duration_since(Instant::now()));
            input.write_all(picture).unwrap();
        }
        drop(input);
        let times = receive.join().unwrap();
        if let Some(mut decoder) = decoder {
            assert!(decoder.wait().unwrap().success());
        }
        times
    });
    assert!(child.wait().unwrap().success());
    times
}

pub(super) fn trial(references: &[Vec<u8>], turns: usize, rate: Option<u64>, share: bool) {
    let cases: &[(bool, u64, usize)] = if share {
        &[(true, 0, 1), (true, 0, 20), (true, 8, 1)]
    } else {
        &[(false, 0, 0), (true, 0, 0)]
    };
    for &(spread, phase_ms, parts) in cases {
        let start = Instant::now() + Duration::from_millis(500);
        let wire = rate.map(|mbps| Wire {
            mbps,
            state: Mutex::new(Queue {
                end: Instant::now(),
                bytes: 0,
                bulk: share.then_some(Background {
                    start,
                    turns: turns + WARM + 5,
                    phase: Duration::from_millis(phase_ms),
                    parts,
                    sent: 0,
                    peak: Duration::ZERO,
                    late: 0,
                }),
            }),
        });
        let wire = wire.as_ref();
        let times = thread::scope(|scope| {
            let tasks = references
                .iter()
                .enumerate()
                .map(|(i, raw)| {
                    scope.spawn(move || {
                        angle(raw, if spread { i * 10 / 8 } else { 0 }, turns, start, wire)
                    })
                })
                .collect::<Vec<_>>();
            tasks
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut durations = Vec::new();
        if let Some(wire) = wire {
            let first = times
                .iter()
                .map(|v| v[0])
                .max()
                .unwrap()
                .duration_since(start);
            let mut queue = wire.state.lock().unwrap();
            queue.advance(start + PERIOD * times[0].len() as u32, wire.mbps);
            if let Some(b) = &queue.bulk {
                assert_eq!(b.sent, b.turns * b.parts);
                println!(
                    "other_mbps=24 phase_ms={phase_ms} parts={parts} other_turns={} other_peak_us={} other_ge20ms={}",
                    b.turns,
                    b.peak.as_micros(),
                    b.late
                );
            }
            let bytes = queue.bytes;
            let mbit = bytes as f64 * 400. / times[0].len() as f64 / 1e6;
            println!(
                "wire_mbps={} nut_bytes={} stream_mbps={mbit:.3} first_set_us={}",
                wire.mbps,
                bytes,
                first.as_micros()
            );
        }
        let mut late = Vec::new();
        let mut by_phase = [0; 10];
        let mut by_angle = [0; 8];
        for i in WARM..WARM + turns {
            let due = start + PERIOD * i as u32;
            for (t, n) in times.iter().zip(&mut by_angle) {
                assert!(t[i] >= due);
                *n += usize::from(t[i] >= due + PERIOD);
            }
            let end = times.iter().map(|v| v[i]).max().unwrap();
            let elapsed = end.duration_since(due);
            durations.push(elapsed.as_micros());
            if elapsed >= PERIOD {
                late.push(i - WARM);
                by_phase[i % 10] += 1;
            }
        }
        durations.sort_unstable();
        println!(
            "spread={spread} sets={turns} median_us={} p95_us={} peak_us={} late={} first_late={:?}",
            durations[turns / 2],
            durations[(95 * turns).div_ceil(100) - 1],
            durations.last().unwrap(),
            late.len(),
            late.first()
        );
        if !late.is_empty() {
            println!("late_sets_by_phase={by_phase:?} late_pictures_by_angle={by_angle:?}");
        }
    }
}
