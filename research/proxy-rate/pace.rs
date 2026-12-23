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
    state: Mutex<(Instant, u64)>,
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
                state.0 = state.0.max(Instant::now())
                    + Duration::from_nanos((8000 * n as u64).div_ceil(self.mbps));
                state.1 += n as u64;
                state.0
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

pub(super) fn trial(references: &[Vec<u8>], turns: usize, rate: Option<u64>) {
    for spread in [false, true] {
        let wire = rate.map(|mbps| Wire {
            mbps,
            state: Mutex::new((Instant::now(), 0)),
        });
        let wire = wire.as_ref();
        let start = Instant::now() + Duration::from_millis(500);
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
            let bytes = wire.state.lock().unwrap().1;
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
