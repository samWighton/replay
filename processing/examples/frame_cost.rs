//! Bounded in-memory measurement. No capture, publication or file writes.
use anyhow::{Context, Result, ensure};
use replay_processing::{
    clf::{self, Transform},
    v210::{self, FRAME_BYTES, PROXY_BYTES, ROW_BYTES},
};
use std::{
    hint::black_box,
    io::{self, Read},
    path::Path,
    sync::mpsc::sync_channel,
    thread,
    time::Instant,
};

const SAMPLES: usize = 40;

fn measure(label: &str, mut operation: impl FnMut() -> Result<()>) -> Result<()> {
    for _ in 0..3 {
        operation()?;
    }
    let mut samples = [0.; SAMPLES];
    for sample in &mut samples {
        let start = Instant::now();
        operation()?;
        *sample = start.elapsed().as_secs_f64() * 1000.;
    }
    samples.sort_unstable_by(f64::total_cmp);
    let mean = samples.iter().sum::<f64>() / SAMPLES as f64;
    let over = samples.iter().filter(|&&ms| ms > 20.).count();
    println!(
        "{label} n={SAMPLES} ms mean={mean:.3} p50={:.3} p95={:.3} max={:.3} over20={over} fps={:.2}",
        samples[SAMPLES / 2 - 1],
        samples[(95 * SAMPLES).div_ceil(100) - 1],
        samples[SAMPLES - 1],
        1000. / mean
    );
    Ok(())
}

fn parallel(transform: &Transform, src: &[u8], reference: &[u8], workers: usize) -> Result<()> {
    let mut dst = vec![0; FRAME_BYTES];
    let chunk = ROW_BYTES * 1080usize.div_ceil(workers);
    thread::scope(|scope| -> Result<()> {
        let mut channels = Vec::with_capacity(workers);
        for (input, output) in src.chunks(chunk).zip(dst.chunks_mut(chunk)) {
            let (send, start) = sync_channel::<()>(1);
            let (finish, wait) = sync_channel(1);
            channels.push((send, wait));
            scope.spawn(move || {
                while start.recv().is_ok() {
                    let result = input
                        .as_chunks::<ROW_BYTES>()
                        .0
                        .iter()
                        .zip(output.as_chunks_mut::<ROW_BYTES>().0)
                        .try_for_each(|(a, b)| transform.row(a, b));
                    if finish.send(result).is_err() {
                        break;
                    }
                }
            });
        }
        measure(&format!("grade/{workers}"), || {
            for (send, _) in &channels {
                send.send(())?;
            }
            for (_, wait) in &channels {
                wait.recv()??;
            }
            Ok(())
        })
    })?;
    ensure!(
        dst == reference,
        "parallel output differs from serial grade"
    );
    Ok(())
}

fn main() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .context("usage: frame_cost FILE.clf | --proxy < input.v210")?;
    let mut src = vec![0; FRAME_BYTES];
    io::stdin().lock().read_exact(&mut src)?;
    let mut proxy = vec![0; PROXY_BYTES];
    measure("thumbnail", || {
        v210::thumbnail(black_box(&src), black_box(&mut proxy))
    })?;
    if path == "--proxy" {
        return Ok(());
    }
    let transform = clf::load(Path::new(&path))?;
    let mut reference = vec![0; FRAME_BYTES];
    println!("ProcessList {} edge={}", transform.id, transform.edge());
    measure("grade/1", || {
        transform.frame(black_box(&src), black_box(&mut reference))
    })?;
    for workers in [4, 8] {
        parallel(&transform, &src, &reference, workers)?;
    }
    Ok(())
}
