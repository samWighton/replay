//! Independent latest-only lanes, starting with HQ preroll and continuing
//! through the last scheduled handoff. Never block HQ on proxy completion.
use super::{Clip, PERIOD};
use anyhow::{Result, ensure};
use replay_app::proxy::encode_into;
use serde_json::{Value, json};
use std::{sync::OnceLock, thread, time::Instant};

const CAMERAS: usize = 8;

#[test]
fn skipped_lane_does_not_shift_later_camera_faults() {
    let mut faults = [[0; 2]; 3];
    let camera = Camera {
        samples: vec![20_000, 20_001],
        bytes: 2,
    };
    camera.mark_faults(7, &[Some(20_000), None, Some(20_001)], &mut faults);
    camera.mark_faults(0, &[Some(20_000), Some(20_001), None], &mut faults);
    assert_eq!(faults, [[0, 0], [1, 128], [128, 1]]);
}

pub(super) fn prepare(
    inputs: &[Clip; 2],
    directory: Option<&std::path::Path>,
) -> Result<[Clip; CAMERAS]> {
    let Some(dir) = directory else {
        return Ok(std::array::from_fn(|i| inputs[i % 2].clone()));
    };
    let mut clips: [Clip; CAMERAS] = std::array::from_fn(|_| Vec::new());
    clips[..2].clone_from_slice(inputs);
    for (slot, name) in clips[2..].iter_mut().zip('C'..='H') {
        *slot = super::clip(&dir.join(format!("{name}.v210")), inputs[0].len())
            .map_err(|e| anyhow::anyhow!("ISO {name}: {e}"))?;
    }
    Ok(clips)
}

#[derive(Default)]
struct Camera {
    samples: Vec<u128>,
    bytes: u64,
}

impl Camera {
    fn new(sets: usize) -> Self {
        Self {
            samples: Vec::with_capacity(sets),
            bytes: 0,
        }
    }

    fn encode(
        &mut self,
        frame: &[u8],
        rgb: &mut Vec<u8>,
        jpeg: &mut Vec<u8>,
        release: Instant,
    ) -> Result<()> {
        encode_into(frame, rgb, jpeg)?;
        ensure!(!jpeg.is_empty(), "empty JPEG");
        self.bytes += jpeg.len() as u64;
        self.samples
            .push(release.elapsed().as_nanos().div_ceil(1000));
        Ok(())
    }

    // Reconstruct release positions before sorting the completed samples.
    // A lane skips the entire group or encodes it in camera order.
    fn mark_faults(&self, index: usize, lane: &[Option<u128>], faults: &mut [[u8; 2]]) {
        let mut times = self.samples.iter();
        for (set, release) in faults.iter_mut().zip(lane) {
            if release.is_none() {
                set[1] |= 1 << index;
            } else if *times.next().expect("completed lane") > PERIOD.as_micros() {
                set[0] |= 1 << index;
            }
        }
        assert!(times.next().is_none());
    }

    fn report(mut self, index: usize, sets: usize) -> Value {
        self.samples.sort_unstable();
        let n = self.samples.len();
        json!({
            "camera": (["A","B","C","D","E","F","G","H"][index]),
            "skipped":sets-n,"jpeg_bytes":self.bytes,
            "p95_us":(n>0).then(||self.samples[(n*95).div_ceil(100)-1]),
            "max_us":self.samples.last(),
            "over_period":self.samples.iter().filter(|&&v|v>PERIOD.as_micros()).count(),
        })
    }
}

pub(super) fn run(
    lanes: usize,
    inputs: &[Clip; CAMERAS],
    frames: usize,
    preroll: u64,
    start: Option<Instant>,
    render: impl FnOnce(Instant) -> Result<Value>,
) -> Result<Value> {
    let epoch = OnceLock::<Instant>::new();
    let count = CAMERAS / lanes;
    let sets = frames + usize::try_from(preroll)?;
    let first = usize::try_from(super::FIRST - preroll)?;
    thread::scope(|scope| {
        let mut tasks = Vec::new();
        for pictures in inputs.chunks_exact(count) {
            let epoch = &epoch;
            tasks.push(scope.spawn(move || -> Result<_> {
                let mut rgb = Vec::new();
                let mut jpeg = Vec::new();
                let mut stats: Vec<_> = (0..count).map(|_| Camera::new(sets)).collect();
                let start = *epoch.wait();
                let mut samples = Vec::with_capacity(sets);
                for i in 0..sets {
                    let release = start + PERIOD * u32::try_from(i)?;
                    thread::sleep(release.saturating_duration_since(Instant::now()));
                    if release.elapsed() >= PERIOD {
                        samples.push(None);
                        continue;
                    }
                    for (clip, camera) in pictures.iter().zip(&mut stats) {
                        let frame = &clip[(first + i) % clip.len()];
                        camera.encode(frame, &mut rgb, &mut jpeg, release)?;
                    }
                    samples.push(stats[count - 1].samples.last().copied());
                }
                Ok((samples, stats))
            }));
        }
        let start = start.unwrap_or_else(|| Instant::now() + PERIOD);
        epoch.set(start).unwrap();
        let mut report = render(start)?;
        let mut last = vec![Some(0); sets];
        let mut faults = vec![[0u8; 2]; sets];
        let mut skipped = 0;
        let mut cameras = Vec::with_capacity(CAMERAS);
        for task in tasks {
            let (samples, stats) = task.join().unwrap()?;
            for camera in stats {
                camera.mark_faults(cameras.len(), &samples, &mut faults);
                cameras.push(camera.report(cameras.len(), sets));
            }
            for (slowest, sample) in last.iter_mut().zip(samples) {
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
            "encoder":if cfg!(feature="native-jpeg") {"libjpeg"} else {"image"},
            "per_camera":cameras,
            "late_skipped_masks":faults,
            "lanes": lanes, "cameras": CAMERAS, "sets": sets, "preroll":preroll, "complete": n,
            "skipped_pictures": skipped, "last_proxy_us": &last[..],
            "p95_us": (n > 0).then(|| complete[(n*95).div_ceil(100)-1]),
            "max_us": complete.last(),
            "over_period": over, "clean": n == sets && over == 0,
        });
        Ok(report)
    })
}
