//! Read-only, clocked preflight of already running production Flows.
use super::{FlowId, control};
use anyhow::{Context, Result, ensure};
use replay_mxl::{
    BYTES, PROXY_BYTES, ProxyPair, ProxyReader, Reader, now, publication_offset_us, until,
};
use std::{path::Path, sync::mpsc::sync_channel, thread};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<Current>,
    first_probe_tick: u64,
    peak_wake_us: u64,
    peak_finish_us: u64,
    overruns: Vec<usize>,
    slowest_checks: Vec<Check>,
    pub clean: bool,
}

/// Offsets from one scheduled boundary, not independent maxima. Keep
/// bounded evidence even when every turn misses its deadline.
#[derive(serde::Serialize)]
struct Check {
    turn: usize,
    wake_us: u64,
    after_proxy_us: u64,
    after_first_hq_us: Option<u64>,
    after_hq_us: u64,
    finish_us: u64,
    followups: usize,
}

const SLOWEST: usize = 8;
impl Check {
    fn retain(self, checks: &mut Vec<Self>) {
        let at = checks.partition_point(|c| c.finish_us >= self.finish_us);
        if at < SLOWEST {
            if checks.len() == SLOWEST {
                checks.pop();
            }
            checks.insert(at, self);
        }
    }
}

impl Angle {
    fn new(count: usize) -> Self {
        Self {
            unavailable: Vec::with_capacity(count),
            seen_one_tick_later: Vec::with_capacity(count),
        }
    }
}

pub(super) fn open(domain: &Path, pairs: &[ProxyPair]) -> Result<Vec<ProxyReader>> {
    pairs
        .iter()
        .map(|&pair| ProxyReader::new(domain, pair))
        .collect()
}

pub(super) fn pairs(
    flows: &[FlowId],
    sources: &[Option<FlowId>],
    proxy: [&String; 2],
) -> Result<Vec<ProxyPair>> {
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
            ProxyPair::new(source.text(), flows[i].text(), id)
        })
        .collect()
}

impl Probe {
    fn available(&self) -> bool {
        self.overruns.is_empty()
            && self
                .angles
                .iter()
                .chain(&self.proxies)
                .all(|a| a.unavailable.is_empty())
    }
    fn new(readers: &[Reader], proxies: &[ProxyReader], lead: usize, count: usize) -> Self {
        Self {
            first_grain: 0,
            first_probe_tick: 0,
            frames: count,
            angles: readers.iter().map(|_| Angle::new(count)).collect(),
            proxies: proxies.iter().map(|_| Angle::new(count)).collect(),
            current: None,
            peak_wake_us: 0,
            peak_finish_us: 0,
            overruns: Vec::with_capacity(lead + count + 1),
            slowest_checks: Vec::with_capacity(SLOWEST),
            clean: false,
        }
    }
}

#[derive(serde::Serialize)]
struct Current {
    wait_until_us: u64,
    peak_wake_us: u64,
    unavailable: [Vec<usize>; 2],
    overruns: Vec<usize>,
    peak_finish_us: u64,
}

impl Current {
    fn sample(readers: &mut [ProxyReader], first: u64, count: usize) -> Result<Self> {
        let mut frame = vec![0xff; PROXY_BYTES];
        let mut report = Self {
            wait_until_us: replay_app::CURRENT_WAIT_US,
            peak_wake_us: 0,
            unavailable: std::array::from_fn(|_| Vec::with_capacity(count)),
            overruns: Vec::with_capacity(count),
            peak_finish_us: 0,
        };
        for i in 0..count {
            let index = first + i as u64;
            thread::sleep(until(index)?);
            report.peak_wake_us = report.peak_wake_us.max(publication_offset_us(index)?);
            for (reader, missing) in readers.iter_mut().zip(&mut report.unavailable) {
                if !replay_app::current_proxy(reader, index, &mut frame)? {
                    missing.push(i);
                }
            }
            let finish = publication_offset_us(index)?;
            report.peak_finish_us = report.peak_finish_us.max(finish);
            if finish >= 20_000 {
                report.overruns.push(i);
            }
        }
        Ok(report)
    }
}

pub(super) fn run(
    readers: &mut [Reader],
    proxies: &mut [ProxyReader],
    lag: u64,
    count: usize,
    current: Option<(&Path, &[ProxyPair])>,
) -> Result<Probe> {
    let Some((domain, pairs)) = current else {
        return probe(readers, proxies, lag, count, None);
    };
    // The bounded wait must never delay the normal +1 or HQ probes.
    thread::scope(|scope| {
        let (ready, wait) = sync_channel(1);
        let (start, epoch) = sync_channel(1);
        let worker = scope.spawn(move || {
            let mut inputs = open(domain, pairs)?;
            ready.send(())?;
            Current::sample(&mut inputs, epoch.recv()?, count)
        });
        let result = wait
            .recv()
            .context("current proxy setup failed")
            .and_then(|()| probe(readers, proxies, lag, count, Some(start)));
        let early = worker
            .join()
            .map_err(|_| anyhow::anyhow!("current probe panicked"))??;
        let mut report = result?;
        report.clean &= early.overruns.is_empty() && early.unavailable.iter().all(Vec::is_empty);
        report.current = Some(early);
        Ok(report)
    })
}

struct Primary {
    timing: Check,
    missing: [bool; 2],
    proxy_missing: [bool; 2],
}

impl Probe {
    fn primary(
        &mut self,
        turn: usize,
        lead: usize,
        readers: &mut [Reader],
        proxies: &mut [ProxyReader],
        frame: &mut [u8],
    ) -> Result<Primary> {
        let tick = self.first_probe_tick + turn as u64;
        std::thread::sleep(until(tick)?);
        let wake_us = publication_offset_us(tick)?;
        self.peak_wake_us = self.peak_wake_us.max(wake_us);
        let mut missing = [false; 2];
        let mut proxy_missing = [false; 2];
        let mut after_proxy_us = wake_us;
        if !proxies.is_empty() && turn < self.frames {
            for (n, reader) in proxies.iter_mut().enumerate() {
                if !reader.try_read(tick - 1, &mut frame[..PROXY_BYTES])? {
                    self.proxies[n].unavailable.push(turn);
                    proxy_missing[n] = true;
                }
            }
            after_proxy_us = publication_offset_us(tick)?;
        }
        let mut after_first_hq_us = None;
        let mut after_hq_us = after_proxy_us;
        if let Some(i) = turn.checked_sub(lead).filter(|&i| i < self.frames) {
            for (n, reader) in readers.iter_mut().enumerate() {
                if !reader.try_read(self.first_grain + i as u64, frame)? {
                    self.angles[n].unavailable.push(i);
                    missing[n] = true;
                }
                after_hq_us = publication_offset_us(tick)?;
                if n == 0 {
                    after_first_hq_us = Some(after_hq_us);
                }
            }
        }
        Ok(Primary {
            missing,
            proxy_missing,
            timing: Check {
                turn,
                wake_us,
                after_proxy_us,
                after_first_hq_us,
                after_hq_us,
                finish_us: after_hq_us,
                followups: 0,
            },
        })
    }
}

fn probe(
    readers: &mut [Reader],
    proxies: &mut [ProxyReader],
    lag: u64,
    count: usize,
    start: Option<std::sync::mpsc::SyncSender<u64>>,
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
    if let Some(tx) = start {
        tx.send(report.first_grain)?;
    }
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
        // Take both current samples before any diagnostic follow-up.
        let Primary {
            missing,
            proxy_missing,
            mut timing,
        } = report.primary(turn, lead, readers, proxies, &mut frame)?;
        timing.followups = pending
            .iter()
            .chain(&proxy_pending)
            .filter(|&&miss| miss)
            .count();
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
        timing.finish_us = finish;
        timing.retain(&mut report.slowest_checks);
        report.peak_finish_us = report.peak_finish_us.max(finish);
        if finish >= 20_000 {
            report.overruns.push(turn);
        }
    }
    report.clean = report.available();
    Ok(report)
}
