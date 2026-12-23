//! Independent, read-only check of the practice producer's paired paths.
use super::{A, B, BYTES, SMALL_BYTES, now, pairs, small_frame, until};
use anyhow::{Result, ensure};
use replay_mxl::{ProxyReader, Reader, publication_offset_us};
use std::path::Path;

struct Pending {
    bytes: Vec<u8>,
    index: Option<u64>,
}

struct Check {
    hq: Reader,
    offset: u64,
    proxy: ProxyReader,
    queue: Vec<Pending>,
    verified: usize,
    early: usize,
    missing_proxy: Vec<usize>,
    missing_hq: Vec<usize>,
    different: Vec<usize>,
}

impl Check {
    fn sample(&mut self, i: usize, index: u64, frame: &mut [u8]) -> Result<()> {
        let len = self.queue.len();
        let slot = &mut self.queue[i % len];
        if self.proxy.try_read(index, &mut slot.bytes)? {
            slot.index = Some(index);
        } else {
            self.missing_proxy.push(i);
            slot.index = None;
        }
        if self.offset >= 2 && self.hq.try_read(index, frame)? {
            self.early += 1;
        }
        Ok(())
    }

    fn compare(
        &mut self,
        i: usize,
        index: u64,
        frame: &mut [u8],
        reference: &mut [u8],
    ) -> Result<()> {
        let slot = &self.queue[i % self.queue.len()];
        if !self.hq.try_read(index, frame)? {
            self.missing_hq.push(i);
        } else if slot.index == Some(index) {
            small_frame(frame, reference)?;
            if reference == slot.bytes {
                self.verified += 1;
            } else {
                self.different.push(i);
            }
        }
        Ok(())
    }
}

pub(super) fn run(domain: &Path, lag: usize, count: usize) -> Result<()> {
    ensure!(
        lag <= 1455 && (1..=1500).contains(&count),
        "expected HQ probe delay 0–1455 and 1–1500 comparisons"
    );
    let path = replay_app::shm::external_domain(domain)?;
    let mut checks = Vec::new();
    for ((id, source), pair) in [(A, replay_app::SOURCE), (B, replay_app::SOURCE_B)]
        .into_iter()
        .zip(pairs()?)
    {
        let hq = Reader::new(&path, id)?;
        ensure!(
            hq.definition()["source_id"] == source,
            "production Source mismatch"
        );
        checks.push(Check {
            offset: replay_mxl::publication_offset(hq.definition())?,
            hq,
            proxy: ProxyReader::new(&path, pair)?,
            queue: (0..count.min(lag + 1))
                .map(|_| Pending {
                    bytes: vec![0; SMALL_BYTES],
                    index: None,
                })
                .collect(),
            verified: 0,
            early: 0,
            missing_proxy: Vec::new(),
            missing_hq: Vec::new(),
            different: Vec::new(),
        });
    }
    let (first, timing) = measure(&mut checks, count, lag)?;
    let clean =
        timing.overruns.is_empty() && checks.iter().all(|c| c.verified == count && c.early == 0);
    let cameras = checks
        .iter()
        .map(|c| {
            serde_json::json!({
                "publication_offset":c.offset,"verified":c.verified,"missing_proxy":c.missing_proxy,"missing_hq":c.missing_hq,
                "different":c.different,"unexpected_early_hq":c.early
            })
        })
        .collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::json!({"first":first,"frames":count,"hq_lag":lag,"early_check":checks.iter().all(|c|c.offset>=2),
        "overruns":timing.overruns,"peak_wake_us":timing.wake,"peak_finish_us":timing.finish,
        "peak_work_us":timing.work,"cameras":cameras,"clean":clean})
    );
    ensure!(clean, "pair verification failed");
    Ok(())
}

#[derive(Default)]
struct Timing {
    wake: u64,
    work: u64,
    finish: u64,
    overruns: Vec<usize>,
}

fn measure(checks: &mut [Check], count: usize, lag: usize) -> Result<(u64, Timing)> {
    let mut frame = vec![0xff; BYTES];
    let mut reference = vec![0xff; SMALL_BYTES];
    let first = now() + 2;
    let mut timing = Timing::default();
    for i in 0..count + lag {
        if i >= count && i < lag {
            continue;
        }
        let tick = first + u64::try_from(i)? + 1;
        std::thread::sleep(until(tick)?);
        let wake = publication_offset_us(tick)?;
        if i < count {
            for check in checks.iter_mut() {
                check.sample(i, tick - 1, &mut frame)?;
            }
        }
        if let Some(j) = i.checked_sub(lag) {
            for check in checks.iter_mut() {
                check.compare(j, first + u64::try_from(j)?, &mut frame, &mut reference)?;
            }
        }
        let finish = publication_offset_us(tick)?;
        timing.wake = timing.wake.max(wake);
        timing.finish = timing.finish.max(finish);
        timing.work = timing.work.max(finish.saturating_sub(wake));
        if finish >= 20_000 {
            timing.overruns.push(i);
        }
    }
    Ok((first, timing))
}
