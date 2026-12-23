//! Independent paced MXL publishers and capture shards. Each endpoint
//! stays on its creating thread. A miss invalidates that slot immediately.
use super::{BYTES, CAMERAS, Camera, DELAY, SLOTS};
use anyhow::{Result, ensure};
use replay_mxl::{ProxyPair, Reader, now, publication_offset_us, until};
#[path = "proxies.rs"]
mod proxies;
use std::{
    fs::File,
    path::Path,
    sync::mpsc::{Receiver, sync_channel},
    thread,
};

fn id(i: usize) -> String {
    format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7b{i}")
}

fn pair(i: usize) -> Result<ProxyPair> {
    ProxyPair::new(
        &format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7a{i}"),
        &id(i),
        &format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7c{i}"),
    )
}

struct Input {
    camera: Camera,
    reader: Reader,
    valid: [bool; SLOTS],
}

impl Input {
    fn receive(&mut self, tick: usize, index: u64) -> Result<bool> {
        let c = &mut self.camera;
        let slot = tick % SLOTS;
        let start = slot * BYTES;
        let frame = &mut c.ring[start..start + BYTES];
        let ok = self.reader.try_read(index, frame)?;
        self.valid[slot] = ok;
        if ok {
            let stamp = Camera::tag(tick, c.id);
            let n = stamp.len();
            ensure!(
                frame[..n] == stamp && frame[BYTES - n..] == stamp,
                "wrong MXL input stamp"
            );
        }
        if tick >= DELAY && self.valid[(tick - DELAY) % SLOTS] {
            c.select(tick);
        }
        Ok(ok)
    }
}

struct Shard {
    published: Vec<u64>,
    captured: Vec<u64>,
    gaps: Vec<u8>,
    reads: usize,
}

fn wake(tick: u64, phase: u64) -> Result<()> {
    // Measure against the next boundary so a late worker never incurs
    // another full phase delay. The finish deadline does not move.
    let remaining = std::time::Duration::from_micros(20_000 - phase);
    thread::sleep(until(tick + 1)?.saturating_sub(remaining));
    Ok(())
}

fn shard(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    lag: u64,
    phase: u64,
    go: Receiver<u64>,
) -> Result<Shard> {
    let mut outputs = Vec::new();
    for i in first..first + width {
        outputs.push((i, Camera::pattern(i), pair(i)?.production_writer(domain)?));
    }
    thread::scope(|scope| -> Result<Shard> {
        let (ready, wait) = sync_channel(1);
        let (start, epoch) = sync_channel(1);
        let consumer = scope.spawn(move || -> Result<_> {
            let mut inputs = Vec::new();
            for i in first..first + width {
                let reader = Reader::new(domain, &id(i))?;
                ensure!(reader.history() == 4, "expected four-Grain history");
                inputs.push(Input {
                    camera: Camera::new(i),
                    reader,
                    valid: [false; SLOTS],
                });
            }
            let mut captured = vec![0; count];
            let mut gaps = vec![0; count];
            ready.send(())?;
            let base: u64 = epoch.recv()?;
            for tick in 0..count {
                let index = base + tick as u64;
                wake(index + lag, phase)?;
                for input in &mut inputs {
                    if !input.receive(tick, index)? {
                        gaps[tick] |= 1 << input.camera.id;
                    }
                }
                captured[tick] = publication_offset_us(index + lag)?;
            }
            let mut reads = 0;
            for input in inputs {
                ensure!(input.camera.invalid == 0, "bad delayed stamp");
                reads += input.camera.reads;
                if input.valid.iter().all(|&v| v) {
                    input.camera.verify(count);
                }
            }
            Ok((captured, gaps, reads))
        });
        let mut published = vec![0; count];
        wait.recv()?;
        let base = go.recv()?;
        start.send(base)?;
        for (tick, finish) in published.iter_mut().enumerate() {
            let index = base + tick as u64;
            wake(index, phase)?;
            for (i, frame, writer) in &mut outputs {
                Camera::stamp(frame, tick, *i);
                writer.publish(index, frame)?;
            }
            *finish = publication_offset_us(index)?;
        }
        let (captured, gaps, reads) = consumer
            .join()
            .map_err(|_| anyhow::anyhow!("capture shard panicked"))??;
        Ok(Shard {
            published,
            captured,
            gaps,
            reads,
        })
    })
}

fn timing(mut values: Vec<u64>) -> serde_json::Value {
    let late = values
        .iter()
        .enumerate()
        .filter_map(|(i, &t)| (t >= 20_000).then_some(i))
        .collect::<Vec<_>>();
    values.sort_unstable();
    let n = values.len();
    serde_json::json!({"late":late,"median":values[n/2],"p95":values[(95*n).div_ceil(100)-1],"max":values[n-1]})
}

fn start_clock() -> Result<u64> {
    // Include all startup delays beyond this allowance in the report.
    let clock = now();
    ensure!(
        (1..=replay_mxl::MAX_CLOCK_INDEX - 4096).contains(&clock),
        "invalid MXL clock"
    );
    Ok(clock + 75)
}

fn combine(times: &mut [u64], desk: &mut [proxies::Desk], result: (Vec<u64>, Vec<proxies::Desk>)) {
    for (t, offset) in times.iter_mut().zip(result.0) {
        *t = (*t).max(offset);
    }
    for (t, row) in desk.iter_mut().zip(result.1) {
        t.finish = t.finish.max(row.finish);
        t.gaps |= row.gaps;
        t.bytes += row.bytes;
    }
}

pub(super) fn trial(
    workers: usize,
    count: usize,
    lag: u64,
    paired: bool,
    phase: u64,
    desk: Option<(u64, u64)>,
) -> Result<()> {
    let tmp = tempfile::tempdir_in("/dev/shm")?;
    let domain = tmp.path();
    replay_app::shm::Budget::practice(&File::open(domain)?)?.check()?;
    std::fs::write(
        domain.join("options.json"),
        r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
    )?;
    let width = CAMERAS / workers;
    let mut all = Shard {
        published: vec![0; count],
        captured: vec![0; count],
        gaps: vec![0; count],
        reads: 0,
    };
    let mut proxy_finish = paired.then(|| vec![0; count]);
    let mut desk_rows = vec![proxies::Desk::default(); if desk.is_some() { count } else { 0 }];
    thread::scope(|scope| -> Result<()> {
        let mut tasks = Vec::new();
        let mut proxy_tasks = Vec::new();
        for i in 0..workers {
            if paired {
                let (tx, rx) = sync_channel(1);
                proxy_tasks.push((
                    tx,
                    scope.spawn(move || proxies::run(domain, i * width, width, count, rx, desk)),
                ));
            }
            let (tx, rx) = sync_channel(1);
            tasks.push((
                tx,
                scope.spawn(move || shard(domain, i * width, width, count, lag, phase, rx)),
            ));
        }
        let base = start_clock()?;
        for (tx, _) in &proxy_tasks {
            tx.send(base)?;
        }
        for (tx, _) in &tasks {
            tx.send(base)?;
        }
        if let Some(times) = &mut proxy_finish {
            for (_, task) in proxy_tasks {
                let result = task
                    .join()
                    .map_err(|_| anyhow::anyhow!("proxy worker panicked"))??;
                combine(times, &mut desk_rows, result);
            }
        }
        for (_, task) in tasks {
            let s = task
                .join()
                .map_err(|_| anyhow::anyhow!("publisher panicked"))??;
            all.reads += s.reads;
            for i in 0..count {
                all.published[i] = all.published[i].max(s.published[i]);
                all.captured[i] = all.captured[i].max(s.captured[i]);
                all.gaps[i] |= s.gaps[i];
            }
        }
        Ok(())
    })?;
    report(
        workers,
        lag,
        phase,
        all,
        proxy_finish,
        desk.map(|us| (us, desk_rows)),
    )
}

fn report(
    workers: usize,
    lag: u64,
    phase: u64,
    combined: Shard,
    proxy_finish: Option<Vec<u64>>,
    desk: Option<((u64, u64), Vec<proxies::Desk>)>,
) -> Result<()> {
    let Shard {
        published,
        captured,
        gaps,
        reads,
    } = combined;
    let count = gaps.len();
    let missing = gaps
        .iter()
        .enumerate()
        .filter(|(_, g)| **g != 0)
        .collect::<Vec<_>>();
    let clean = missing.is_empty()
        && desk
            .as_ref()
            .is_none_or(|(_, rows)| rows.iter().all(|r| r.gaps == 0 && r.finish < 20_000))
        && reads == 2 * (count - DELAY)
        && proxy_finish.iter().flatten().all(|&t| t < 20_000)
        && published.iter().chain(&captured).all(|&t| t < 20_000);
    let delivery = desk.map(|((us, end), rows)| {
        let gaps = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.gaps != 0)
            .map(|(i, r)| (i, r.gaps))
            .collect::<Vec<_>>();
        serde_json::json!({
            "phase_us": us,
            "wait_until_us":end,
            "native_jpeg": cfg!(feature="native-jpeg"),
            "missing_masks": gaps,
            "complete_sets": count - gaps.len(),
            "jpeg_bytes": rows.iter().map(|r| r.bytes).sum::<usize>(),
            "finish_us": timing(rows.iter().map(|r| r.finish).collect())
        })
    });
    println!(
        "{}",
        serde_json::json!({"synthetic":true,"mxl_lag":lag,"hq_phase_us":phase,"shards":workers,"frames":count,"missing_masks":missing,
        "delayed_reads":reads,"publisher_finish_us":timing(published),"capture_finish_us":timing(captured),"proxy_finish_us":proxy_finish.map(timing),"desk":delivery,"clean":clean})
    );
    ensure!(clean, "MXL window missed media or timing");
    Ok(())
}
