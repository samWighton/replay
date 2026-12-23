//! Stream two synchronised local practice proxies into an isolated MXL domain.
#[path = "practice/cues.rs"]
mod cues;
#[path = "practice/verify.rs"]
mod verify;
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, ProxyPair, ProxyWriter, Writer, now, until};
use replay_processing::v210::{SMALL_BYTES, small_frame};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const A: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400001";
const B: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400002";
const PA: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400003";
const PB: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400004";
// Deliberately different from Replay's local A/B editorial aliases.
const SA: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400005";
const SB: &str = "ff095c88-1938-4caa-b9c3-0e8e4a400006";
static STOP: AtomicBool = AtomicBool::new(false);

struct Timing {
    count: u64,
    step: u64,
}

fn timing(stream: &Value) -> Result<Timing> {
    ensure!(
        stream["start_pts"] == 0
            && stream["r_frame_rate"] == "50/1"
            && stream["avg_frame_rate"] == "50/1",
        "expected a zero-based 50 fps proxy"
    );
    let scale: u64 = stream["time_base"]
        .as_str()
        .and_then(|s| s.strip_prefix("1/"))
        .context("expected reciprocal time base")?
        .parse()?;
    let duration = stream["duration_ts"].as_u64().context("missing duration")?;
    let ticks = duration.checked_mul(50).context("duration overflow")?;
    ensure!(
        scale > 0 && scale.is_multiple_of(50) && ticks > 0 && ticks.is_multiple_of(scale),
        "invalid frame count"
    );
    let count = ticks / scale;
    ensure!(count <= 50 * 3600, "practice proxy exceeds one hour");
    Ok(Timing {
        count,
        step: scale / 50,
    })
}

// Packets may be in decode order. Require every presentation slot exactly
// once, without assuming adjacent packets have consecutive timestamps.
fn check_pts(mut input: impl BufRead, timing: Timing) -> Result<()> {
    let mut seen = vec![false; usize::try_from(timing.count)?];
    let mut line = String::with_capacity(32);
    for _ in 0..timing.count {
        line.clear();
        let n = input.by_ref().take(32).read_line(&mut line)?;
        ensure!(n > 0 && n < 32, "missing or oversized packet timestamp");
        let pts = line
            .trim()
            .parse::<u64>()
            .context("invalid presentation timestamp")?;
        ensure!(pts.is_multiple_of(timing.step), "off-grid timestamp {pts}");
        let index = usize::try_from(pts / timing.step)?;
        let slot = seen.get_mut(index).context("timestamp outside loop")?;
        ensure!(!*slot, "duplicate presentation index {index}");
        *slot = true;
    }
    ensure!(
        input.fill_buf()?.is_empty(),
        "extra packets after expected frame count"
    );
    Ok(())
}

fn verify_packets(path: &Path, timing: Timing) -> Result<()> {
    let mut probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts",
        ])
        .args(["-of", "csv=p=0", "-protocol_whitelist", "file", "-i"])
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()?;
    let pipe = probe.stdout.take().expect("piped ffprobe output");
    let result = check_pts(BufReader::new(pipe), timing);
    if result.is_err() {
        let _ = probe.kill();
    }
    let status = probe.wait()?;
    result.with_context(|| format!("invalid proxy timing in {}", path.display()))?;
    ensure!(
        status.success(),
        "packet probe failed for {}",
        path.display()
    );
    Ok(())
}

fn probe(path: &Path) -> Result<u64> {
    ensure!(path.is_file(), "expected a local proxy file");
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=start_pts,r_frame_rate,avg_frame_rate,time_base,duration_ts"])
        .args(["-of", "json", "-protocol_whitelist", "file", "-i"])
        .arg(path)
        .output()?;
    ensure!(output.status.success(), "cannot probe {}", path.display());
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let timing = timing(&metadata["streams"][0])?;
    let count = timing.count;
    verify_packets(path, timing)?;
    Ok(count)
}

struct Camera {
    current: Decoder,
    delayed: Option<Decoder>,
    writer: Writer,
}

struct Decoder {
    decoder: Child,
    free: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    ready: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    worker: Option<thread::JoinHandle<()>>,
    picture: Vec<u8>,
}

impl Decoder {
    fn open(path: &Path) -> Result<Self> {
        let mut decoder = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-stream_loop", "-1"])
            .args(["-threads", "2", "-protocol_whitelist", "file", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-filter_threads", "2", "-vf"])
            .arg("scale=1920:1080:flags=bilinear:out_color_matrix=bt709:out_range=tv,format=yuv422p10le")
            .args(["-fps_mode", "passthrough", "-threads", "2", "-c:v", "v210"])
            .args(["-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .spawn()?;
        // One buffer on the clock thread and three available for decoding.
        // Never let pipe backpressure accumulate a queue of stale images.
        let (free, buffers) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let (send, ready) = std::sync::mpsc::sync_channel(4);
        for _ in 0..3 {
            free.send(vec![0; BYTES]).unwrap();
        }
        let mut pipe = decoder.stdout.take().expect("piped decoder stdout");
        let mut stream = Self {
            decoder,
            free: Some(free),
            ready,
            worker: None,
            picture: vec![0; BYTES],
        };
        stream.worker = Some(
            thread::Builder::new()
                .name("practice-decode".into())
                .spawn(move || {
                    while let Ok(mut picture) = buffers.recv() {
                        if let Err(error) = pipe.read_exact(&mut picture) {
                            let _ = send.send(Err(error));
                            break;
                        }
                        if send.send(Ok(picture)).is_err() {
                            break;
                        }
                    }
                })?,
        );
        Ok(stream)
    }

    fn decode(&mut self) -> Result<()> {
        let next = self
            .ready
            .recv()
            .context("decoder stopped")?
            .context("incomplete v210 picture")?;
        let old = std::mem::replace(&mut self.picture, next);
        let _ = self.free.as_ref().unwrap().send(old);
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.free.take();
        let _ = self.decoder.kill();
        let _ = self.decoder.wait();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Camera {
    // Rehearse ordered transport bursts on one angle only. Swap decoder
    // buffers instead of copying full pictures into a second queue.
    fn release(
        &mut self,
        index: u64,
        source: u64,
        held: &mut [Vec<u8>],
        on_time: bool,
    ) -> Result<()> {
        let picture = &mut self.delayed.as_mut().unwrap_or(&mut self.current).picture;
        let position = usize::try_from(source % (held.len() as u64 + 1))?;
        if position < held.len() {
            std::mem::swap(picture, &mut held[position]);
        } else if on_time {
            let first = index - held.len() as u64;
            for (n, bytes) in held.iter().enumerate() {
                self.writer.publish(first + n as u64, bytes)?;
            }
            self.writer.publish(index, picture)?;
        }
        Ok(())
    }

    fn open(path: &Path, writer: Writer, lag: u64) -> Result<Self> {
        // Predecode the first delayed frame. The other decoder is free
        // to run ahead without retaining seconds of uncompressed media.
        let delayed = if lag > 0 {
            let mut d = Decoder::open(path)?;
            d.decode()?;
            Some(d)
        } else {
            None
        };
        Ok(Self {
            current: Decoder::open(path)?,
            delayed,
            writer,
        })
    }

    fn decode(&mut self, elapsed: u64, lag: u64) -> Result<()> {
        self.current.decode()?;
        if elapsed > lag
            && let Some(d) = &mut self.delayed
        {
            d.decode()?;
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).take(8).collect();
    if let [op, domain, lag, count] = args.as_slice()
        && op == "verify-pairs"
    {
        let parse = |arg: &std::ffi::OsStr| -> Result<usize> {
            Ok(arg.to_str().context("invalid number")?.parse()?)
        };
        return verify::run(Path::new(domain), parse(lag)?, parse(count)?);
    }
    if let Some(op) = args
        .first()
        .filter(|arg| *arg == "cues" || *arg == "upcoming")
    {
        return cues::run(&args[1..], op == "upcoming");
    }
    let (args, burst) = match args.as_slice() {
        [prefix @ .., flag, n]
            if flag == "--burst-b" && prefix.first().is_some_and(|v| v == "paired") =>
        {
            let size = n.to_str().context("invalid burst")?.parse::<usize>()?;
            ensure!((2..=6).contains(&size), "expected --burst-b 2..6");
            (prefix, size)
        }
        rest => (rest, 1),
    };
    let (left, right, check, paired) = match args {
        [left, right] => (left, right, false, None),
        [op, left, right] if op == "check" => (left, right, true, None),
        [op, left, right] if op == "paired" => (left, right, false, Some(0)),
        [op, left, right, flag, ticks] if op == "paired" && flag == "--hq-lag" => {
            let lag = ticks.to_str().context("invalid HQ lag")?.parse::<u64>()?;
            ensure!(lag <= 1450, "HQ lag must be 0–1450 ticks");
            (left, right, false, Some(lag))
        }
        _ => {
            anyhow::bail!(
                "usage: practice [check|paired] ANGLE_A.mp4 ANGLE_B.mp4 [--hq-lag 0..1450] [--burst-b 2..6]"
            )
        }
    };
    let (left, right) = (Path::new(left), Path::new(right));
    let count = probe(left)?;
    ensure!(count == probe(right)?, "proxy durations differ");
    if check {
        println!("verified 50 fps packet timestamps on both angles: loop_frames={count}");
        return Ok(());
    }
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    play(left, right, count, paired, burst)
}

fn play(left: &Path, right: &Path, count: u64, paired: Option<u64>, burst: usize) -> Result<()> {
    let lag = paired.unwrap_or_default();
    let mut held = vec![vec![0; BYTES]; burst - 1];
    let domain = tempfile::Builder::new()
        .prefix("practice-")
        .tempdir_in("/dev/shm")?;
    replay_app::shm::Budget::practice(&std::fs::File::open(domain.path())?)?.check()?;
    let pairs = pairs()?;
    let mut cameras = [
        Camera::open(left, pairs[0].delayed_writer(domain.path(), lag)?, lag)?,
        Camera::open(right, pairs[1].delayed_writer(domain.path(), lag)?, lag)?,
    ];
    let mut proxies = Vec::new();
    if paired.is_some() {
        for pair in pairs {
            proxies.push((ProxyWriter::new(domain.path(), pair)?, vec![0; SMALL_BYTES]));
        }
    }
    let mut next = None;
    let mut elapsed = 0;
    while !STOP.load(Ordering::Relaxed) {
        for camera in &mut cameras {
            camera.decode(elapsed, lag)?;
        }
        for (camera, (_, small)) in cameras.iter().zip(&mut proxies) {
            small_frame(&camera.current.picture, small)?;
        }
        let index = *next.get_or_insert_with(|| {
            let first = now() + 2;
            println!("first={first} loop_frames={count}");
            let offset = if lag == 0 {
                String::new()
            } else {
                format!(" --offset {lag}")
            };
            println!(
                "--input {} {A} {B}{offset} --lag {}",
                domain.path().display(),
                (lag + burst as u64).max(3)
            );
            if !proxies.is_empty() {
                println!("--proxies {PA} {PB}");
            }
            first
        });
        next = Some(index.checked_add(1).context("clock exhausted")?);
        thread::sleep(until(index)?);
        // Never relabel a late picture as a later instant of the match.
        let on_time = now() == index;
        if on_time {
            for (writer, small) in &mut proxies {
                writer.publish(index, small)?;
            }
        }
        if let Some(source) = elapsed.checked_sub(lag) {
            cameras[0].release(index - lag, source, &mut [], on_time)?;
            cameras[1].release(index - lag, source, &mut held, on_time)?;
        }
        elapsed += 1;
    }
    Ok(())
}

fn pairs() -> Result<[ProxyPair; 2]> {
    Ok([ProxyPair::new(SA, A, PA)?, ProxyPair::new(SB, B, PB)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn require_aligned_whole_frame_loops() -> Result<()> {
        let mut video = json!({"start_pts":0,"r_frame_rate":"50/1","avg_frame_rate":"50/1",
            "time_base":"1/12800","duration_ts":614400});
        assert_eq!(timing(&video)?.count, 2400);
        for (field, invalid) in [
            ("start_pts", json!(256)),
            ("duration_ts", json!(614399)),
            ("duration_ts", json!(u64::MAX)),
            ("avg_frame_rate", json!("25/1")),
            ("time_base", json!("1/0")),
        ] {
            let original = video[field].take();
            video[field] = invalid;
            assert!(timing(&video).is_err());
            video[field] = original;
        }
        Ok(())
    }

    #[test]
    fn packet_grid_accepts_reordering_but_rejects_hidden_gaps_and_drift() {
        let check = |data: &str| {
            check_pts(
                data.as_bytes(),
                Timing {
                    count: 3,
                    step: 256,
                },
            )
        };
        check("0\n512\n256\n").unwrap();
        for data in [
            "0\n256\n256\n",
            "0\n257\n512\n",
            "0\n512\n",
            "0\n256\n768\n",
            "0\n256\n512\n768\n",
            "0\nN/A\n512\n",
            "-256\n0\n256\n",
        ] {
            assert!(check(data).is_err(), "{data}");
        }
    }
}
