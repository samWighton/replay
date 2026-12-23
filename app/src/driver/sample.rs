//! Read-only, clocked preflight of already running production Flows.
use super::{FlowId, control};
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, PROXY_BYTES, ProxyReader, Reader, now, publication_offset_us, until};

#[derive(serde::Serialize)]
struct Angle {
    unavailable: Vec<usize>,
    seen_one_tick_later: Vec<usize>,
}

#[derive(serde::Serialize)]
pub(super) struct Probe {
    first_grain: u64,
    frames: usize,
    angles: Vec<Angle>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    proxies: Vec<Angle>,
    first_probe_tick: u64,
    peak_wake_us: u64,
    peak_finish_us: u64,
    overruns: Vec<usize>,
    pub clean: bool,
}

impl Angle {
    fn new(count: usize) -> Self {
        Self {
            unavailable: Vec::with_capacity(count),
            seen_one_tick_later: Vec::with_capacity(count),
        }
    }
}

pub(super) fn open_proxies(
    domain: &std::path::Path,
    flows: &[FlowId],
    sources: &[Option<FlowId>],
    proxy: [&String; 2],
) -> Result<Vec<ProxyReader>> {
    ensure!(
        flows.len() == 2 && sources.len() == 2 && proxy[0] != proxy[1],
        "expected two distinct camera proxy Flows"
    );
    for id in proxy {
        ensure!(
            !flows.iter().any(|f| f.text() == id)
                && !sources.iter().flatten().any(|s| s.text() == id)
                && ![control::SOURCE, control::SOURCE_B].contains(&id.as_str()),
            "proxy identity collision"
        );
    }
    proxy
        .into_iter()
        .enumerate()
        .map(|(i, id)| {
            let source = sources[i]
                .as_ref()
                .context("production Flow has no Source for pairing")?;
            ensure!(
                !flows.contains(source),
                "production Source collides with a Flow"
            );
            let pair = replay_mxl::ProxyPair::new(source.text(), flows[i].text(), id)?;
            ProxyReader::new(domain, pair)
        })
        .collect()
}

impl Probe {
    fn new(readers: &[Reader], proxies: &[ProxyReader], lead: usize, count: usize) -> Self {
        Self {
            first_grain: 0,
            first_probe_tick: 0,
            frames: count,
            angles: readers.iter().map(|_| Angle::new(count)).collect(),
            proxies: proxies.iter().map(|_| Angle::new(count)).collect(),
            peak_wake_us: 0,
            peak_finish_us: 0,
            overruns: Vec::with_capacity(lead + count + 1),
            clean: false,
        }
    }
}

pub(super) fn run(
    readers: &mut [Reader],
    proxies: &mut [ProxyReader],
    lag: u64,
    count: usize,
) -> Result<Probe> {
    let mut frame = vec![0xff; BYTES];
    let lead = if proxies.is_empty() {
        0
    } else {
        usize::try_from(lag - 1)?
    };
    let mut report = Probe::new(readers, proxies, lead, count);
    let first = now().checked_add(2).context("invalid MXL clock")?;
    report.first_probe_tick = first;
    report.first_grain = (first + lead as u64)
        .checked_sub(lag)
        .context("invalid MXL clock")?;
    let mut pending = [false; 2];
    let mut proxy_pending = [false; 2];
    for turn in 0..=lead + count {
        if turn == lead + count && pending == [false; 2] && proxy_pending == [false; 2] {
            break;
        }
        if turn < lead && turn >= count && proxy_pending == [false; 2] {
            continue;
        }
        let tick = first + turn as u64;
        std::thread::sleep(until(tick)?);
        report.peak_wake_us = report.peak_wake_us.max(publication_offset_us(tick)?);
        let hq = turn.checked_sub(lead).filter(|&i| i < count);
        // Take both current samples before any diagnostic follow-up.
        let mut missing = [false; 2];
        let mut proxy_missing = [false; 2];
        if turn < count {
            for (n, reader) in proxies.iter_mut().enumerate() {
                if !reader.try_read(tick - 1, &mut frame[..PROXY_BYTES])? {
                    report.proxies[n].unavailable.push(turn);
                    proxy_missing[n] = true;
                }
            }
        }
        if let Some(i) = hq {
            for (n, reader) in readers.iter_mut().enumerate() {
                if !reader.try_read(tick - lag, &mut frame)? {
                    report.angles[n].unavailable.push(i);
                    missing[n] = true;
                }
            }
        }
        for (n, reader) in proxies.iter_mut().enumerate() {
            if proxy_pending[n] && reader.try_read(tick - 2, &mut frame[..PROXY_BYTES])? {
                report.proxies[n].seen_one_tick_later.push(turn - 1);
            }
        }
        for (n, reader) in readers.iter_mut().enumerate() {
            if pending[n] && reader.try_read(tick - lag - 1, &mut frame)? {
                report.angles[n].seen_one_tick_later.push(turn - lead - 1);
            }
        }
        pending = missing;
        proxy_pending = proxy_missing;
        let finish = publication_offset_us(tick)?;
        report.peak_finish_us = report.peak_finish_us.max(finish);
        if finish >= 20_000 {
            report.overruns.push(turn);
        }
    }
    report.clean = report.overruns.is_empty()
        && report
            .angles
            .iter()
            .chain(&report.proxies)
            .all(|a| a.unavailable.is_empty());
    Ok(report)
}
