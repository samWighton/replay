use anyhow::{Context, Result, ensure};
use replay_live::*;
use replay_media::session::*;
use std::{fs, thread, time::Instant};

fn proxy(frame: &[u8]) -> Result<Vec<u8>> {
    let mut rgb = Vec::with_capacity((WIDTH * HEIGHT * 3) as usize);
    // Sample one pixel per 4x4 block. v210 stores 12 components in four
    // little-endian words per six pixels, ordered Cb Y Cr Y.
    for row in frame.as_chunks::<5120>().0.iter().step_by(4) {
        for x in (0..1920).step_by(4) {
            let pair = x % 6 * 2;
            let component = |i: usize| {
                let pos = x / 6 * 16 + i / 3 * 4;
                ((u32::from_le_bytes(row[pos..pos + 4].try_into().unwrap()) >> (10 * (i % 3)))
                    & 1023) as i32
            };
            let y = (component(pair + 1) - 64) * 298 + 512;
            let u = component(pair) - 512;
            let v = component(pair + 2) - 512;
            for c in [459 * v, -55 * u - 136 * v, 541 * u] {
                rgb.push(((y + c) >> 10).clamp(0, 255) as u8);
            }
        }
    }
    let mut jpeg = vec![];
    jpeg_encoder::Encoder::new(&mut jpeg, 72).encode(
        &rgb,
        WIDTH as u16,
        HEIGHT as u16,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(jpeg)
}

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
