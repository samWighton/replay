//! Independent paced MXL publishers and capture shards. Each endpoint
//! stays on its creating thread. A miss invalidates that slot immediately.
use super::{BYTES, CAMERAS, Camera, DELAY, SLOTS};
use anyhow::{Result, ensure};
use replay_mxl::{Reader, Writer, now, publication_offset_us, until};
use std::{
    fs::File,
    path::Path,
    sync::mpsc::{Receiver, sync_channel},
    thread,
};

fn id(i: usize) -> String {
    format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7b{i}")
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

fn shard(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    lag: u64,
    go: Receiver<u64>,
) -> Result<Shard> {
    let mut outputs = Vec::new();
    for i in first..first + width {
        outputs.push((i, Camera::pattern(i), Writer::new(domain, &id(i))?));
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
                thread::sleep(until(index + lag)?);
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
            thread::sleep(until(index)?);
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

pub(super) fn trial(workers: usize, count: usize, lag: u64) -> Result<()> {
    let tmp = tempfile::tempdir_in("/dev/shm")?;
    let domain = tmp.path();
    replay_app::shm::Budget::practice(&File::open(domain)?)?.check()?;
    std::fs::write(
        domain.join("options.json"),
        r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
    )?;
    let width = CAMERAS / workers;
    let mut published = vec![0; count];
    let mut captured = vec![0; count];
    let mut gaps = vec![0u8; count];
    let mut reads = 0;
    thread::scope(|scope| -> Result<()> {
        let mut tasks = Vec::new();
        for i in 0..workers {
            let (tx, rx) = sync_channel(1);
            tasks.push((
                tx,
                scope.spawn(move || shard(domain, i * width, width, count, lag, rx)),
            ));
        }
        // Include all startup delays beyond this allowance in the report.
        let clock = now();
        ensure!(
            (1..=replay_mxl::MAX_CLOCK_INDEX - 4096).contains(&clock),
            "invalid MXL clock"
        );
        let base = clock + 75;
        for (tx, _) in &tasks {
            tx.send(base)?;
        }
        for (_, task) in tasks {
            let s = task
                .join()
                .map_err(|_| anyhow::anyhow!("publisher panicked"))??;
            reads += s.reads;
            for i in 0..count {
                published[i] = published[i].max(s.published[i]);
                captured[i] = captured[i].max(s.captured[i]);
                gaps[i] |= s.gaps[i];
            }
        }
        Ok(())
    })?;
    let missing = gaps
        .iter()
        .enumerate()
        .filter(|(_, g)| **g != 0)
        .collect::<Vec<_>>();
    let clean = missing.is_empty()
        && reads == 2 * (count - DELAY)
        && published.iter().chain(&captured).all(|&t| t < 20_000);
    println!(
        "{}",
        serde_json::json!({"synthetic":true,"mxl_lag":lag,"shards":workers,"frames":count,"missing_masks":missing,
        "delayed_reads":reads,"publisher_finish_us":timing(published),"capture_finish_us":timing(captured),"clean":clean})
    );
    ensure!(clean, "MXL window missed media or timing");
    Ok(())
}
