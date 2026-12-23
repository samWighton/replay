//! Offline payload screen, not a codec or transport used by the recorder.
//! rustc --edition 2024 -O research/proxy-rate.rs -o /tmp/opencode/proxy-rate
//! proxy-rate FIRST COUNT angle1-%d.jpg ... angle8-%d.jpg
use std::{
    io::Write,
    process::{Command, Stdio},
    thread,
};

const Y: usize = 320 * 180;
const FRAME: usize = Y * 3 / 2;
#[path = "proxy-rate/pace.rs"]
mod pace;

fn codec(gop: usize) -> String {
    format!(
        "keyint={gop}:min-keyint=1:scenecut=0:bframes=0:open-gop=0:repeat-headers=1:rc-lookahead=0:ref=1"
    )
}

fn pipe(tool: &str, args: &[&str], data: &[u8]) -> Vec<u8> {
    let mut child = Command::new(tool)
        .args(["-v", "error"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    thread::scope(|scope| {
        scope.spawn(move || input.write_all(data).unwrap());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{tool} failed");
        output.stdout
    })
}

struct Totals {
    bytes: Vec<usize>,
    squared: u64,
    worst: u64,
}

impl Totals {
    fn new(count: usize) -> Self {
        Self {
            bytes: vec![0; count],
            squared: 0,
            worst: 0,
        }
    }
    fn add(
        &mut self,
        reference: &[u8],
        crf: usize,
        gop: usize,
        phase: usize,
        rejoin: bool,
    ) -> usize {
        let count = self.bytes.len();
        let config = codec(gop);
        let stream = pipe(
            "ffmpeg",
            &[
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
                "-threads",
                "1",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-crf",
                &crf.to_string(),
                "-x264-params",
                &config,
                "-force_key_frames",
                &format!("expr:eq(mod(n,{gop}),{phase})"),
                "-f",
                "h264",
                "pipe:1",
            ],
            reference,
        );
        let packets = pipe(
            "ffprobe",
            &[
                "-f",
                "h264",
                "-show_entries",
                "packet=size,flags",
                "-of",
                "csv=p=0",
                "pipe:0",
            ],
            &stream,
        );
        let packets = std::str::from_utf8(&packets).unwrap();
        assert_eq!(packets.lines().count(), count);
        let mut total = 0;
        let mut keys = Vec::new();
        for (i, line) in packets.lines().enumerate() {
            let (size, flags) = line.split_once(',').unwrap();
            let bytes = size.parse::<usize>().unwrap();
            assert_eq!(
                flags.contains('K'),
                i == 0 || i % gop == phase,
                "unexpected keyframe {i}"
            );
            self.bytes[i] += bytes;
            if flags.contains('K') {
                keys.push((i, total));
            }
            total += bytes;
        }
        assert_eq!(total, stream.len());
        let decode = |data: &[u8]| {
            pipe(
                "ffmpeg",
                &[
                    "-xerror", "-threads", "1", "-f", "h264", "-i", "pipe:0", "-pix_fmt",
                    "yuvj420p", "-f", "rawvideo", "pipe:1",
                ],
                data,
            )
        };
        let decoded = decode(&stream);
        assert_eq!(decoded.len(), reference.len());
        if rejoin {
            keys.push((count, total));
            for span in keys.windows(2) {
                let (i, from) = span[0];
                let (j, to) = span[1];
                let fresh = decode(&stream[from..to]);
                assert!(
                    fresh == decoded[i * FRAME..j * FRAME],
                    "fresh decoder disagrees at frames {i}..{j}"
                );
            }
            return keys.len() - 1;
        }
        for (src, dst) in reference
            .chunks_exact(FRAME)
            .zip(decoded.chunks_exact(FRAME))
        {
            let error = src[..Y]
                .iter()
                .zip(dst)
                .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
                .sum::<u64>();
            self.squared += error;
            self.worst = self.worst.max(error);
        }
        0
    }
    // A FIFO shared by eight simultaneous releases. Retain backlog
    // (including startup), with no packet overhead or other traffic.
    fn link(&self, mbps: usize) -> (usize, usize) {
        let mut pending = 0usize;
        let mut peak = 0;
        let mut late = 0;
        for &bytes in &self.bytes {
            pending += bytes * 8;
            peak = peak.max(pending.div_ceil(mbps));
            late += usize::from(pending >= 20_000 * mbps);
            pending = pending.saturating_sub(20_000 * mbps);
        }
        (late, peak)
    }
    fn print(&self, label: &str) {
        let n = self.bytes.len();
        let mut sorted = self.bytes[1..].to_vec();
        sorted.sort_unstable();
        let rate = self.bytes.iter().sum::<usize>() as f64 * 400. / n as f64 / 1e6;
        let db = |mse: f64| 10. * (255. * 255. / mse).log10();
        let pooled = db(self.squared as f64 / (8 * n * Y) as f64);
        let worst = db(self.worst as f64 / Y as f64);
        let (late25, peak25) = self.link(25);
        let (late50, peak50) = self.link(50);
        println!(
            "{label},{rate:.3},{},{},{},{pooled:.2},{worst:.2},{late25},{peak25},{late50},{peak50}",
            self.bytes[0],
            sorted[(95 * (n - 1)).div_ceil(100) - 1],
            sorted.last().unwrap()
        );
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let rejoin = args.first().is_some_and(|s| s == "--rejoin");
    let args = &args[usize::from(rejoin)..];
    let (args, pace) = match args {
        [flag, turns, mbps, rest @ ..] if flag == "--share" => {
            let rate = mbps.parse::<u64>().unwrap();
            assert!((32..=1000).contains(&rate));
            (
                rest,
                Some((turns.parse::<usize>().unwrap(), Some(rate), true)),
            )
        }
        [flag, turns, mbps, rest @ ..] if flag == "--wire" => {
            let rate = mbps.parse::<u64>().unwrap();
            assert!((5..=1000).contains(&rate));
            (
                rest,
                Some((turns.parse::<usize>().unwrap(), Some(rate), false)),
            )
        }
        [flag, turns, rest @ ..] if flag == "--pace" => {
            (rest, Some((turns.parse::<usize>().unwrap(), None, false)))
        }
        args => (args, None),
    };
    assert_eq!(
        args.len(),
        10,
        "expected FIRST COUNT and eight local JPEG sequences"
    );
    let first = args[0].parse::<usize>().unwrap();
    let n = args[1].parse::<usize>().unwrap();
    assert!((25..=500).contains(&n));
    let mut source = Totals::new(n);
    let mut references = Vec::new();
    for pattern in &args[2..] {
        assert!(pattern.contains("%d"));
        let mut input = Vec::new();
        for (i, size) in source.bytes.iter_mut().enumerate() {
            let frame = std::fs::read(pattern.replace("%d", &(first + i).to_string())).unwrap();
            assert!(frame.starts_with(&[0xff, 0xd8]) && frame.len() <= 256 * 1024);
            *size += frame.len();
            input.extend(frame);
        }
        let raw = pipe(
            "ffmpeg",
            &[
                "-threads", "1", "-f", "mjpeg", "-r", "50", "-i", "pipe:0", "-pix_fmt", "yuvj420p",
                "-f", "rawvideo", "pipe:1",
            ],
            &input,
        );
        assert_eq!(raw.len(), n * FRAME);
        references.push(raw);
    }
    if let Some((turns, rate, share)) = pace {
        assert!(!rejoin);
        assert!((100..=3000).contains(&turns));
        return pace::trial(&references, turns, rate, share);
    }
    if rejoin {
        for gop in [10, 25] {
            let mut totals = Totals::new(n);
            let groups = references
                .iter()
                .enumerate()
                .map(|(i, raw)| totals.add(raw, 23, gop, i * gop / 8, true))
                .sum::<usize>();
            println!(
                "gop={gop} fresh_decoders={groups} matching_pictures={}",
                8 * n
            );
        }
        return;
    }
    println!(
        "profile,Mbit_s,first_bytes,p95_rest_bytes,max_rest_bytes,pooled_Y_dB,worst_Y_dB,late25,peak25_us,late50,peak50_us"
    );
    source.print("input");
    for crf in [18, 23, 28] {
        for (gop, offset) in [
            (1, false),
            (5, false),
            (10, false),
            (10, true),
            (25, false),
            (25, true),
        ] {
            let mut totals = Totals::new(n);
            for (i, raw) in references.iter().enumerate() {
                totals.add(raw, crf, gop, if offset { i * gop / 8 } else { 0 }, false);
            }
            totals.print(&format!(
                "crf{crf}-g{gop}-{}",
                if offset { "spread" } else { "sync" }
            ));
        }
    }
}
