//! Offline dedicated Programme JPEG screen. See proxy-rate.md for the
//! extraction command. Input: zero-based source, JPEG end (µs), bytes.
use std::io::{self, BufRead};

const PERIOD: u64 = 20_000;

#[derive(Clone, Copy)]
struct Picture {
    ready: u64,
    bytes: u64,
}

impl Picture {
    fn bits(self, overhead: u64) -> u64 {
        8 * (self.bytes + self.bytes.div_ceil(1200) * overhead)
    }
}

#[derive(Default, Debug, PartialEq)]
struct ResultAtRate {
    late: usize,
    peak_us: u64,
    source: usize,
}

fn simulate(pictures: &[Picture], mbps: u64, overhead: u64, budget: u64) -> ResultAtRate {
    let mut result = ResultAtRate::default();
    // Relative to this turn's presentation boundary, in bit-times.
    // Keep fractional µs when carrying unfinished service across turns.
    let mut backlog = 0;
    let mut peak = 0;
    for (source, &picture) in pictures.iter().enumerate() {
        let finish = backlog.max(picture.ready * mbps) + picture.bits(overhead);
        if finish > peak {
            peak = finish;
            result.source = source;
        }
        result.late += usize::from(finish >= budget * mbps);
        backlog = finish.saturating_sub(PERIOD * mbps);
    }
    result.peak_us = peak.div_ceil(mbps);
    result
}

fn minimum(pictures: &[Picture], overhead: u64, budget: u64) -> String {
    if pictures.iter().any(|p| p.ready >= budget) {
        return "local".into();
    }
    let passes = |rate| simulate(pictures, rate, overhead, budget).late == 0;
    let (mut low, mut high) = (0, 1000);
    if !passes(high) {
        return ">1000".into();
    }
    while low + 1 < high {
        let rate = (low + high) / 2;
        if passes(rate) {
            high = rate;
        } else {
            low = rate;
        }
    }
    high.to_string()
}

fn trace(input: impl BufRead, count: usize) -> Result<Vec<Picture>, String> {
    if !(1..=1_000_000).contains(&count) {
        return Err("expected 1–1000000 pictures".into());
    }
    let mut pictures = Vec::with_capacity(count);
    let mut previous = 0;
    for (i, line) in input.lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        let mut fields = line.split_whitespace();
        let mut number = || fields.next()?.parse::<u64>().ok();
        let (Some(source), Some(ready), Some(bytes)) = (number(), number(), number()) else {
            return Err(format!("missing or invalid return at source {i}"));
        };
        if i >= count
            || source != i as u64
            || fields.next().is_some()
            || ready > 1_000_000_000
            || !(1..=10_000_000).contains(&bytes)
        {
            return Err(format!("unexpected data at source {i}"));
        }
        let release = i as u64 * PERIOD + ready;
        if release < previous {
            return Err(format!("out-of-order completion at source {i}"));
        }
        previous = release;
        pictures.push(Picture { ready, bytes });
    }
    if pictures.len() != count {
        return Err(format!("expected {count} returns, got {}", pictures.len()));
    }
    Ok(pictures)
}

fn main() -> Result<(), String> {
    let count: usize = std::env::args()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .ok_or("usage: return-rate EXPECTED_COUNT < trace.tsv")?;
    let pictures = trace(io::stdin().lock(), count)?;
    for overhead in [0, 80] {
        let bits: u64 = pictures.iter().map(|p| p.bits(overhead)).sum();
        println!(
            "overhead {overhead} B, mean {:.3} Mbit/s",
            bits as f64 / (PERIOD * count as u64) as f64
        );
        for ms in [40, 20, 17, 14, 12] {
            let budget = ms * 1000;
            let min = minimum(&pictures, overhead, budget);
            print!("budget {ms} ms min {min} Mb/s");
            for rate in [10, 25, 50, 100] {
                let r = simulate(&pictures, rate, overhead, budget);
                print!(
                    " | {rate}: {} late, peak {} us @ {}",
                    r.late, r.peak_us, r.source
                );
            }
            println!();
        }
    }
    Ok(())
}

#[test]
fn absent_or_reordered_returns_cannot_disappear_from_the_denominator() {
    for bad in [
        "0 100 12\n",
        "0 100 12\n1\t\t0",
        "0 100 12\n2 100 12",
        "0 22000 12\n1 1000 12",
    ] {
        assert!(trace(bad.as_bytes(), 2).is_err());
    }
    assert!(trace("0 22000 12\n1 2000 12".as_bytes(), 2).is_ok());
}

#[test]
fn exact_deadline_and_partial_packets() {
    let one = Picture {
        ready: 10_000,
        bytes: 12_500,
    };
    assert_eq!(one.bits(80), 100_000 + 11 * 640);
    assert_eq!(minimum(&[one], 0, 20_000), "11");
    assert_eq!(minimum(&[one], 0, 10_000), "local");
    let just_early = Picture {
        bytes: 12_499,
        ..one
    };
    let r = simulate(&[just_early], 10, 0, 20_000);
    assert_eq!((r.peak_us, r.late), (20_000, 0));
}

#[test]
fn late_work_can_delay_the_next_picture() {
    let pictures = [
        Picture {
            ready: 19_000,
            bytes: 15_000,
        },
        Picture {
            ready: 1_000,
            bytes: 25_000,
        },
    ];
    let r = simulate(&pictures, 10, 0, 20_000);
    assert_eq!((r.late, r.peak_us, r.source), (2, 31_000, 0));
    assert_eq!(minimum(&pictures, 0, 40_000), "8");
}
