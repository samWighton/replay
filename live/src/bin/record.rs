use anyhow::{Context, Result, ensure};
use replay_live::*;
use replay_media::session::*;
use std::{fs, thread, time::Instant};

fn main() -> Result<()> {
    let track = std::env::args()
        .nth(1)
        .context("usage: record archive|proxy")?;
    let (width, height, codec) = match track.as_str() {
        "archive" => (1920, 1080, "v210-zstd"),
        "proxy" => (WIDTH, HEIGHT, "jpeg"),
        _ => anyhow::bail!("expected archive or proxy"),
    };
    let mut store = Store::new(&track)?;
    ensure!(store.manifest()?.is_none(), "recording already exists");
    let dir = domain();
    while !dir.join("camera.ready").exists() {
        thread::sleep(TICK)
    }
    let mut flow = Flow::open(CAMERA, false)?;
    fs::File::create_new(dir.join(format!("{track}.ready")))?;
    while !dir.join("start").exists() && !dir.join("end").exists() {
        thread::sleep(TICK)
    }
    let epoch = fs::read_to_string(dir.join("start"))?.parse()?;
    let mut meta = Manifest {
        frames: 0,
        complete: false,
        width,
        height,
        fps: FPS,
        codec: codec.into(),
        epoch,
    };
    let mut frame = vec![0; BYTES];
    let mut last = Instant::now();
    loop {
        if dir.join("end").exists()
            && fs::read_to_string(dir.join("end"))?.parse::<u32>()? == meta.frames
        {
            break;
        }
        if !flow.read(epoch + u64::from(meta.frames), &mut frame)? {
            ensure!(last.elapsed().as_secs() < 3, "camera timed out");
            continue;
        }
        last = Instant::now();
        let payload = if track == "archive" {
            zstd::bulk::compress(&frame, 1)?
        } else {
            proxy(&frame)?
        };
        store.put(&meta.frames.to_string(), &payload)?;
        meta.frames += 1;
        if meta.frames == 1 || meta.frames.is_multiple_of(5) {
            store.put("manifest", &serde_json::to_vec(&meta)?)?;
        }
    }
    meta.complete = true;
    store.put("manifest", &serde_json::to_vec(&meta)?)?;
    fs::write(dir.join(format!("{track}.done")), "")?;
    eprintln!("{track}: {} frames stored", meta.frames);
    Ok(())
}
