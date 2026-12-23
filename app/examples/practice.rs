//! Stream two synchronised local practice proxies into an isolated MXL domain.
#[path = "practice/cues.rs"]
mod cues;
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
    decoder: Child,
    picture: Vec<u8>,
    writer: Writer,
}

impl Camera {
    fn open(path: &Path, writer: Writer) -> Result<Self> {
        let decoder = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-stream_loop", "-1"])
            .args(["-threads", "2", "-protocol_whitelist", "file", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-filter_threads", "2", "-vf"])
            .arg("scale=1920:1080:flags=bilinear:out_color_matrix=bt709:out_range=tv,format=yuv422p10le")
            .args(["-fps_mode", "passthrough", "-threads", "2", "-c:v", "v210"])
            .args(["-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            decoder,
            picture: vec![0; BYTES],
            writer,
        })
    }

    fn decode(&mut self) -> Result<()> {
        self.decoder
            .stdout
            .as_mut()
            .context("missing pipe")?
            .read_exact(&mut self.picture)
            .context("incomplete v210 picture")
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.decoder.kill();
        let _ = self.decoder.wait();
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).take(7).collect();
    if let Some(op) = args
        .first()
        .filter(|arg| *arg == "cues" || *arg == "upcoming")
    {
        return cues::run(&args[1..], op == "upcoming");
    }
    let (left, right, check) = match args.as_slice() {
        [left, right] => (left, right, false),
        [op, left, right] if op == "check" => (left, right, true),
        [op, left, right] if op == "paired" => (left, right, false),
        _ => anyhow::bail!("usage: practice [check|paired] ANGLE_A.mp4 ANGLE_B.mp4"),
    };
    let (left, right) = (Path::new(left), Path::new(right));
    let count = probe(left)?;
    ensure!(count == probe(right)?, "proxy durations differ");
    if check {
        println!("verified 50 fps packet timestamps on both angles: loop_frames={count}");
        return Ok(());
    }
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let domain = tempfile::Builder::new()
        .prefix("practice-")
        .tempdir_in("/dev/shm")?;
    replay_app::shm::Budget::practice(&std::fs::File::open(domain.path())?)?.check()?;
    let pairs = [
        ProxyPair::new(replay_app::SOURCE, A, PA)?,
        ProxyPair::new(replay_app::SOURCE_B, B, PB)?,
    ];
    let mut cameras = [
        Camera::open(left, pairs[0].production_writer(domain.path())?)?,
        Camera::open(right, pairs[1].production_writer(domain.path())?)?,
    ];
    let mut proxies = Vec::new();
    if args.len() == 3 {
        for pair in pairs {
            proxies.push((ProxyWriter::new(domain.path(), pair)?, vec![0; SMALL_BYTES]));
        }
    }
    let mut next = None;
    while !STOP.load(Ordering::Relaxed) {
        for camera in &mut cameras {
            camera.decode()?;
        }
        for (camera, (_, small)) in cameras.iter().zip(&mut proxies) {
            small_frame(&camera.picture, small)?;
        }
        let index = *next.get_or_insert_with(|| {
            let first = now() + 2;
            println!("first={first} loop_frames={count}");
            println!("--input {} {A} {B} --lag 3", domain.path().display());
            if !proxies.is_empty() {
                println!("--proxies {PA} {PB}");
            }
            first
        });
        next = Some(index.checked_add(1).context("clock exhausted")?);
        thread::sleep(until(index)?);
        // Never relabel a late picture as a later instant of the match.
        if now() == index {
            for (writer, small) in &mut proxies {
                writer.publish(index, small)?;
            }
            for camera in &mut cameras {
                camera.writer.publish(index, &camera.picture)?;
            }
        }
    }
    Ok(())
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
