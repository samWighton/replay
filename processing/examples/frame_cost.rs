//! Bounded in-memory measurement. No capture, publication or file writes.
use anyhow::{Context, Result, ensure};
use replay_processing::{
    bands::Bands,
    clf::{self, Transform},
    v210::{self, FRAME_BYTES, PROXY_BYTES, ROW_BYTES},
};
use std::{
    hint::black_box,
    io::{self, Read},
    path::Path,
    sync::{Arc, mpsc::sync_channel},
    thread,
    time::Instant,
};
#[path = "frame_cost/mixed.rs"]
mod mixed;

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

fn parallel(
    transform: &Transform,
    src: &[u8],
    reference: &[u8],
    workers: usize,
    proxies: Option<(usize, bool)>,
) -> Result<()> {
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
        let grade = || -> Result<()> {
            for (send, _) in &channels {
                send.send(())?;
            }
            for (_, wait) in &channels {
                wait.recv()??;
            }
            Ok(())
        };
        if let Some((lanes, latest)) = proxies {
            mixed::run(src, workers, lanes, latest, grade)
        } else {
            measure(&format!("grade/{workers}"), grade)
        }
    })?;
    ensure!(
        dst == reference,
        "parallel output differs from serial grade"
    );
    Ok(())
}

// Exercise the actual live dispatcher, rotating eight pictures. Verify
// every partition against serial pixels outside the measured intervals.
fn bands(transform: Transform, first: Vec<u8>, workers: usize) -> Result<()> {
    ensure!((2..=16).contains(&workers), "expected 2–16 workers");
    let transform = Arc::new(transform);
    let mut inputs = vec![Arc::new(first)];
    let mut stdin = io::stdin().lock();
    for _ in 1..8 {
        let mut frame = vec![0; FRAME_BYTES];
        stdin
            .read_exact(&mut frame)
            .context("expected eight v210 pictures")?;
        inputs.push(Arc::new(frame));
    }
    let mut references = Vec::new();
    for input in &inputs {
        let mut output = vec![0; FRAME_BYTES];
        transform.frame(input, &mut output)?;
        references.push(output);
    }
    for parts in [workers, 32, 64, 128, workers] {
        let mut pool = Bands::partitioned(&transform, workers, parts)?;
        for (input, reference) in inputs.iter().zip(&references) {
            ensure!(
                pool.render(input)?.flatten().eq(reference.iter()),
                "incorrect {parts}-band grade"
            );
        }
        let mut i = 0;
        measure(&format!("bands/{workers}:{parts}"), || {
            let _ = pool.render(&inputs[i])?;
            i = (i + 1) % inputs.len();
            Ok(())
        })?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .context("usage: frame_cost FILE.clf [--mixed|--bands WORKERS] | --proxy < input.v210")?;
    let mut src = vec![0; FRAME_BYTES];
    io::stdin().lock().read_exact(&mut src)?;
    if let Some(mode) = args.next() {
        if mode == "--bands" {
            let count = args
                .next()
                .and_then(|n| n.to_str()?.parse().ok())
                .context("expected worker count")?;
            ensure!(args.next().is_none(), "unexpected arguments");
            return bands(clf::load(Path::new(&path))?, src, count);
        }
        ensure!(
            mode == "--mixed" && args.next().is_none(),
            "expected --mixed or --bands WORKERS"
        );
        let transform = clf::load(Path::new(&path))?;
        let mut reference = vec![0; FRAME_BYTES];
        transform.frame(&src, &mut reference)?;
        for (workers, lanes) in [(8, 0), (8, 2), (8, 4), (8, 8), (6, 4), (4, 4)] {
            parallel(&transform, &src, &reference, workers, Some((lanes, false)))?;
            if lanes == 2 {
                parallel(&transform, &src, &reference, workers, Some((lanes, true)))?;
            }
        }
        return Ok(());
    }
    let mut proxy = vec![0; PROXY_BYTES];
    measure("thumbnail", || {
        v210::thumbnail(black_box(&src), black_box(&mut proxy))
    })?;
    if path == "--proxy" {
        let mut rgb = vec![0; v210::PROXY_RGB_BYTES];
        measure("thumbnail_rgb", || {
            v210::thumbnail_rgb(black_box(&src), black_box(&mut rgb))
        })?;
        let mut small = vec![0; v210::SMALL_BYTES];
        measure("small_frame", || {
            v210::small_frame(black_box(&src), black_box(&mut small))
        })?;
        measure("small_rgb", || {
            v210::small_rgb(black_box(&small), black_box(&mut rgb))
        })?;
        return Ok(());
    }
    let transform = clf::load(Path::new(&path))?;
    let mut reference = vec![0; FRAME_BYTES];
    println!("ProcessList {} edge={}", transform.id, transform.edge());
    measure("grade/1", || {
        transform.frame(black_box(&src), black_box(&mut reference))
    })?;
    for workers in [4, 8] {
        parallel(&transform, &src, &reference, workers, None)?;
    }
    Ok(())
}
