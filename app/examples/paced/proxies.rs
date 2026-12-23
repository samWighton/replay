//! Independent latest-only lanes, starting with HQ preroll and continuing
//! through the last scheduled handoff. Never block HQ on proxy completion.
use super::{PERIOD, Pixels};
use anyhow::{Result, ensure};
use replay_app::proxy::encode;
use serde_json::{Value, json};
use std::{sync::OnceLock, thread, time::Instant};

const CAMERAS: usize = 8;

pub(super) fn run(
    lanes: usize,
    inputs: &[Pixels; 2],
    frames: usize,
    preroll: u64,
    start: Option<Instant>,
    render: impl FnOnce(Instant) -> Result<Value>,
) -> Result<Value> {
    let epoch = OnceLock::<Instant>::new();
    let count = CAMERAS / lanes;
    let sets = frames + usize::try_from(preroll)?;
    thread::scope(|scope| {
        let mut tasks = Vec::new();
        for lane in 0..lanes {
            let pictures: Vec<_> = (0..count)
                .map(|i| inputs[(lane * count + i) % 2].clone())
                .collect();
            let epoch = &epoch;
            tasks.push(scope.spawn(move || -> Result<Vec<Option<u128>>> {
                let mut rgb = Vec::new();
                let start = *epoch.wait();
                let mut samples = Vec::with_capacity(sets);
                for i in 0..sets {
                    let release = start + PERIOD * u32::try_from(i)?;
                    thread::sleep(release.saturating_duration_since(Instant::now()));
                    if release.elapsed() >= PERIOD {
                        samples.push(None);
                        continue;
                    }
                    for picture in &pictures {
                        let jpeg = encode(picture, &mut rgb)?;
                        ensure!(!jpeg.is_empty(), "empty JPEG");
                    }
                    samples.push(Some(release.elapsed().as_nanos().div_ceil(1000)));
                }
                Ok(samples)
            }));
        }
        let start = start.unwrap_or_else(|| Instant::now() + PERIOD);
        epoch.set(start).unwrap();
        let mut report = render(start)?;
        let mut last = vec![Some(0); sets];
        let mut skipped = 0;
        for task in tasks {
            for (slowest, sample) in last.iter_mut().zip(task.join().unwrap()?) {
                if sample.is_none() {
                    skipped += count;
                }
                *slowest = slowest.zip(sample).map(|(a, b)| a.max(b));
            }
        }
        let mut complete: Vec<_> = last.iter().flatten().copied().collect();
        complete.sort_unstable();
        let n = complete.len();
        let over = complete.iter().filter(|&&v| v > PERIOD.as_micros()).count();
        report["proxies"] = json!({
            "lanes": lanes, "cameras": CAMERAS, "sets": sets, "preroll":preroll, "complete": n,
            "skipped_pictures": skipped, "last_proxy_us": &last[..],
            "p95_us": (n > 0).then(|| complete[(n*95).div_ceil(100)-1]),
            "max_us": complete.last(),
            "over_period": over, "clean": n == sets && over == 0,
        });
        Ok(report)
    })
}
