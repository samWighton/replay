//! One continuously backlogged programme alongside eight paced proxy sources.
use anyhow::{Result, ensure};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use replay_processing::v210;
use serde_json::json;
use std::{
    sync::{Barrier, OnceLock},
    thread,
    time::{Duration, Instant},
};

const TICKS: u32 = 150;
const CAMERAS: usize = 8;
const PERIOD: Duration = Duration::from_millis(20);

// Replay observed service costs in order. Each new picture arrives one
// period apart; an idle processor cannot bank time before the next release.
fn headroom(costs: &[u64]) -> serde_json::Value {
    let period = u64::try_from(PERIOD.as_micros()).unwrap();
    let mut debt = 0u64;
    let mut peak = 0;
    let mut misses = [0usize; 4];
    for cost in costs {
        debt = (debt + cost).saturating_sub(period);
        peak = peak.max(debt);
        for (count, lead) in misses.iter_mut().zip([0, 1, 5, 20]) {
            *count += usize::from(debt > lead * period);
        }
    }
    json!({"extra_us":peak,"extra_ticks":peak.div_ceil(period),
        "misses_by_extra_ticks":{"0":misses[0],"1":misses[1],"5":misses[2],"20":misses[3]}})
}

#[test]
fn idle_time_cannot_pay_for_a_later_burst_and_exact_deadlines_count() {
    let trace = headroom(&[1_000, 1_000, 40_000, 21_000, 19_000, 10_000, 10_000]);
    assert_eq!(trace["extra_us"], 21_000);
    assert_eq!(trace["extra_ticks"], 2);
    assert_eq!(trace["misses_by_extra_ticks"]["0"], 4);
    assert_eq!(trace["misses_by_extra_ticks"]["1"], 1);
}

fn encode(input: &[u8], rgb: &mut [u8], jpeg: &mut Vec<u8>) -> Result<()> {
    v210::thumbnail_rgb(input, rgb)?;
    jpeg.clear();
    JpegEncoder::new_with_quality(jpeg, 78).encode(
        rgb,
        v210::PROXY_WIDTH.try_into()?,
        v210::PROXY_HEIGHT.try_into()?,
        ExtendedColorType::Rgb8,
    )?;
    Ok(())
}

fn wait(until: Instant) {
    if let Some(remaining) = until.checked_duration_since(Instant::now()) {
        thread::sleep(remaining);
    }
}

fn lane(
    src: &[u8],
    count: usize,
    latest: bool,
    ready: &Barrier,
    epoch: &OnceLock<Instant>,
) -> Result<Vec<Option<u64>>> {
    let inputs = vec![src.to_vec(); count];
    let mut rgb = vec![0; v210::PROXY_RGB_BYTES];
    let mut jpeg = Vec::with_capacity(16 * 1024);
    let mut done = Vec::with_capacity(TICKS as usize);
    let warm = encode(src, &mut rgb, &mut jpeg);
    ready.wait();
    let begin = *epoch.wait();
    warm?;
    let reference = jpeg.clone();
    for i in 0..TICKS {
        let release = begin + PERIOD * i;
        wait(release);
        if latest && i + 1 < TICKS && release.elapsed() >= PERIOD {
            done.push(None);
            continue;
        }
        for input in &inputs {
            encode(input, &mut rgb, &mut jpeg)?;
            ensure!(jpeg == reference, "inconsistent proxy encoding");
        }
        done.push(Some(release.elapsed().as_micros().try_into()?));
    }
    Ok(done)
}

pub(super) fn run(
    src: &[u8],
    workers: usize,
    lanes: usize,
    latest: bool,
    grade: impl Fn() -> Result<()>,
) -> Result<()> {
    for _ in 0..3 {
        grade()?;
    }
    let ready = Barrier::new(lanes + 1);
    let epoch = OnceLock::new();
    let mut costs = Vec::<u64>::with_capacity(512);
    let mut proxies = vec![Some(0); TICKS as usize];
    let mut skipped = 0;
    let span = PERIOD * TICKS;
    let mut completed = 0;
    thread::scope(|scope| -> Result<()> {
        let jobs: Vec<_> = (0..lanes)
            .map(|_| scope.spawn(|| lane(src, CAMERAS / lanes, latest, &ready, &epoch)))
            .collect();
        ready.wait();
        let begin = Instant::now() + PERIOD;
        epoch.set(begin).unwrap();
        wait(begin);
        while begin.elapsed() < span {
            let start = Instant::now();
            grade()?;
            let end = Instant::now();
            costs.push(end.duration_since(start).as_micros().try_into()?);
            completed += usize::from(end <= begin + span);
        }
        for job in jobs {
            for (slowest, elapsed) in proxies.iter_mut().zip(job.join().unwrap()?) {
                if elapsed.is_none() {
                    skipped += CAMERAS / lanes;
                }
                *slowest = slowest.zip(elapsed).map(|(a, b)| a.max(b));
            }
        }
        Ok(())
    })?;
    ensure!(!costs.is_empty(), "no HQ starts in measurement window");
    report(workers, lanes, latest, skipped, completed, &costs, &proxies);
    Ok(())
}

fn report(
    workers: usize,
    lanes: usize,
    latest: bool,
    skipped: usize,
    completed: usize,
    costs: &[u64],
    proxies: &[Option<u64>],
) {
    let span = PERIOD * TICKS;
    let stats = |samples: &[u64]| {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        json!({"samples":sorted.len(),"p95_us":sorted[(95*sorted.len()).div_ceil(100)-1],
            "p99_us":sorted[(99*sorted.len()).div_ceil(100)-1],
            "max_us":sorted.last(), "over20":sorted.iter().filter(|&&n| n>20_000).count()})
    };
    println!(
        "{}",
        json!({"grade_workers":workers,"proxy_lanes":lanes,"seconds":span.as_secs_f64(),
        "latest":latest,"skipped_pictures":skipped,
        "grade_fps":completed as f64/span.as_secs_f64(),"grade":stats(costs),
        "model":headroom(costs),
        "last_proxy":(lanes>0).then(|| stats(&proxies.iter().flatten().copied().collect::<Vec<_>>())), "grade_us":costs,
        "last_proxy_us":(lanes>0).then_some(proxies)})
    );
}
