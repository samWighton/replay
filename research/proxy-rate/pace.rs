//! One persistent FFmpeg loopback decoder per camera. Completion means
//! the receiver got a report for a full decoded picture.
use super::{FRAME, codec};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_millis(20);
const WARM: usize = 50;

fn angle(raw: &[u8], phase: usize, turns: usize, start: Instant) -> Vec<Instant> {
    let mut child = Command::new("ffmpeg")
        .args([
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
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let count = turns + WARM + 5;
    let times = thread::scope(|scope| {
        let receive = scope.spawn(move || {
            let mut times = Vec::with_capacity(count);
            for line in BufReader::new(output).lines() {
                let line = line.unwrap();
                if line.starts_with('#') {
                    continue;
                }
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
        receive.join().unwrap()
    });
    assert!(child.wait().unwrap().success());
    times
}

pub(super) fn trial(references: &[Vec<u8>], turns: usize) {
    for spread in [false, true] {
        let start = Instant::now() + Duration::from_millis(500);
        let times = thread::scope(|scope| {
            let tasks = references
                .iter()
                .enumerate()
                .map(|(i, raw)| {
                    scope.spawn(move || {
                        angle(raw, if spread { i * 10 / 8 } else { 0 }, turns, start)
                    })
                })
                .collect::<Vec<_>>();
            tasks
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut durations = Vec::new();
        let mut late = Vec::new();
        for i in WARM..WARM + turns {
            let end = times.iter().map(|v| v[i]).max().unwrap();
            let elapsed = end.duration_since(start + PERIOD * i as u32);
            durations.push(elapsed.as_micros());
            if elapsed >= PERIOD {
                late.push(i - WARM);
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
    }
}
