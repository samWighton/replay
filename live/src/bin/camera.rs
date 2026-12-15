use anyhow::{Result, ensure};
use replay_live::*;
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

// Six pixels per v210 group. A moving white ball crosses ten-bit colour bars.
fn group(y: u32, u: u32, v: u32) -> [u8; 16] {
    let mut data = [0; 16];
    for (out, [a, b, c]) in
        data.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([[u, y, v], [y, u, y], [v, y, u], [y, v, y]])
    {
        out.copy_from_slice(&(a | b << 10 | c << 20).to_le_bytes());
    }
    data
}
fn bounce(n: u64, span: u64) -> i32 {
    (n % (span * 2)).abs_diff(span) as i32 + 60
}
static STOP: AtomicBool = AtomicBool::new(false);
fn main() -> Result<()> {
    let limit = std::env::args()
        .nth(1)
        .map(|x| x.parse())
        .transpose()?
        .unwrap_or(u64::MAX);
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let dir = domain();
    ensure!(!dir.join("start").exists(), "use a fresh domain");
    let mut flow = Flow::open(CAMERA, true)?;
    let mut background = vec![0; BYTES];
    for (i, p) in background.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let bar = (i % 320 / 40) as u32;
        let (x, y) = (i % 320, i / 320);
        let grid = if x % 20 == 0 || y % 120 == 0 { 80 } else { 0 };
        p.copy_from_slice(&group(
            220 + bar * 74 + grid + ((x * 13 + y * 3) % 47) as u32,
            320 + bar % 4 * 105,
            680 - bar % 3 * 150,
        ));
    }
    fs::write(dir.join("camera.ready"), "")?;
    if std::env::var_os("REPLAY_WAIT").is_some() {
        while !["archive.ready", "proxy.ready"]
            .iter()
            .all(|n| dir.join(n).exists())
        {
            if STOP.load(Ordering::Relaxed) {
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }
    let mut frame = background.clone();
    let mut clock = Instant::now();
    let first = Flow::now();
    let mut n = 0;
    while n < limit && !STOP.load(Ordering::Relaxed) {
        frame.copy_from_slice(&background);
        let (x, y) = (bounce(n * 11, 1800), bounce(n * 7, 960));
        for dy in -48i32..=48 {
            let dx = (48 * 48 - dy * dy).isqrt();
            for col in (x - dx) / 6..=(x + dx) / 6 {
                let pos = (((y + dy) * 320 + col) * 16) as usize;
                frame[pos..pos + 16].copy_from_slice(&group(940, 512, 512));
            }
        }
        flow.publish(first + n, &frame)?;
        if n == 0 {
            fs::write(dir.join("epoch"), first.to_string())?;
            fs::rename(dir.join("epoch"), dir.join("start"))?;
        }
        n += 1;
        pace(&mut clock);
    }
    fs::write(dir.join("count"), n.to_string())?;
    fs::rename(dir.join("count"), dir.join("end"))?;
    // Keep the MXL writer alive until consumers have copied the final grain.
    let drain = Instant::now();
    while ["archive", "proxy"].iter().any(|name| {
        dir.join(format!("{name}.ready")).exists() && !dir.join(format!("{name}.done")).exists()
    }) {
        ensure!(drain.elapsed().as_secs() < 5, "recorder drain timeout");
        std::thread::sleep(TICK);
    }
    eprintln!("Camera stopped after {n} frames");
    Ok(())
}
