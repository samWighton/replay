//! One offline source picture, one proxy decision, one revised HQ handoff.
//! No clock, disk I/O service, MXL publisher or network.
use anyhow::{Context, Result, ensure};
use replay_engine::residency::{Delivery, Hold, Residency};
use replay_pipeline::{
    Budget, Decision, Grain, Pair, Plan,
    renders::{Pool, Recent},
};
use replay_processing::{
    clf,
    v210::{self, FRAME_BYTES, PROXY_BYTES},
};
use serde_json::json;
use std::{
    io::{self, Read, Write},
    path::Path,
};

// Fixture registry: one Source and two time-aligned representations.
const CAMERA: Pair = Pair {
    source: 0x020acbb1_7894_4e24_b5d7_05db05547150,
    proxy: 0x5c463419_5675_415b_af00_f0ea269afaae,
    production: 0x08fae7af_48ce_4b72_b7a6_271832919ad9,
};
const BUDGET: Budget = Budget {
    read: 1,
    process: 1,
    publish: 1,
    eager: 20,
};

fn options() -> Result<(clf::Transform, u64)> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [path, notice] = args.as_slice() else {
        anyhow::bail!("usage: recut FILE.clf NOTICE_FRAMES < input.v210 > output.v210");
    };
    let notice = notice.to_str().context("invalid notice")?.parse::<u64>()?;
    ensure!(
        notice <= 20,
        "choose 0–20 frames of notice after speculative render"
    );
    Ok((clf::load(Path::new(path))?, notice))
}

fn main() -> Result<()> {
    let (transform, notice) = options()?;
    let mut source = vec![0; FRAME_BYTES];
    io::stdin()
        .lock()
        .read_exact(&mut source)
        .context("expected one v210 picture")?;
    let mut proxy = vec![0; PROXY_BYTES];
    v210::thumbnail(&source, &mut proxy)?;
    let shown = Grain {
        flow: CAMERA.proxy,
        timestamp: 100,
    };
    let decision = Decision {
        source: CAMERA.source,
        timestamp: shown.timestamp,
        presentation: shown.timestamp + 500,
        transform: 0,
        revision: 0,
    };
    let initial = BUDGET
        .plan(100, CAMERA, decision)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    ensure!(initial.proxy == shown);

    let mut store = Residency::new(16);
    let mut pool = Pool::new([vec![0; FRAME_BYTES]].into_iter());
    let inputs = prepare(initial, &mut store, &mut pool, &source)?;
    let edit = decision.presentation - notice;
    let revised = match BUDGET.plan(
        edit,
        CAMERA,
        Decision {
            transform: 1,
            revision: 1,
            ..decision
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            pool.advance_to(initial.render_by);
            ensure!(
                pool.handoff(initial) == Some(&source),
                "lost original booking"
            );
            anyhow::bail!("revision refused: {e:?}; original handoff verified");
        }
    };
    ensure!(revised.proxy == shown && revised.production == initial.production);
    let output = revise(edit, revised, &mut store, &mut pool, &inputs, &transform)?;
    io::stdout().lock().write_all(output)?;
    eprintln!(
        "{}",
        json!({
            "offline":true, "source_tick":shown.timestamp, "edit":edit,
            "handoff":revised.render_by, "presentation":decision.presentation,
            "process_list":transform.id, "revision":revised.decision.revision,
            "proxy_bytes":proxy.len(), "hq_bytes":output.len(), "reads":1,
            "processor_input_hits":1, "read_slot_released":true,
            "discarded":1, "source":format!("{:032x}", CAMERA.source),
            "proxy_flow":format!("{:032x}", shown.flow),
            "production_flow":format!("{:032x}", revised.production.flow),
        })
    );
    Ok(())
}

fn prepare(
    initial: Plan,
    store: &mut Residency,
    pool: &mut Pool<Vec<u8>>,
    recorded: &[u8],
) -> Result<Recent<Vec<u8>>> {
    let mut inputs = Recent::new(1);
    // Simulate one write and one read completion. Residency owns only
    // addresses; the fixture keeps the opaque recorded bytes in memory.
    store.advance_to(150);
    let write = store
        .capture(initial.production.timestamp)
        .context("no write slot")?;
    store.complete(write.buffer, true);
    store
        .hold(Hold {
            start: write.source,
            end: write.source + 1,
            until: initial.expiry,
        })
        .map_err(anyhow::Error::msg)?;
    store
        .replace(&[initial.demand()])
        .map_err(anyhow::Error::msg)?;
    store.advance_to(initial.earliest);
    let read = store.prefetch().context("no read")?;
    ensure!(read.disk == write.disk && read.source == write.source);
    store.advance_to(initial.earliest + 1);
    let input = recorded.to_vec();
    store.complete(read.buffer, true);
    ensure!(store.ready(read.source) == Some(read.buffer));
    pool.advance_to(initial.earliest + 1);
    let mut old = pool
        .start(initial, initial.production)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    old.pixels_mut().copy_from_slice(&input);
    ensure!(inputs.remember(initial.production, input).is_none());
    store.replace(&[]).map_err(anyhow::Error::msg)?;
    ensure!(store.delivery(read.source) == Delivery::Recorded);
    pool.advance_to(initial.earliest + 2);
    ensure!(matches!(pool.complete(old, true), Ok(true)));
    Ok(inputs)
}

fn revise<'a>(
    edit: u64,
    revised: Plan,
    store: &mut Residency,
    pool: &'a mut Pool<Vec<u8>>,
    inputs: &Recent<Vec<u8>>,
    transform: &clf::Transform,
) -> Result<&'a [u8]> {
    // Transform 1 names exactly the loaded CLF for this fixture's lifetime.
    let source = revised.production.timestamp;
    store.advance_to(edit);
    ensure!(store.delivery(source) == Delivery::Recorded && store.prefetch().is_none());
    let input = inputs
        .get(revised.production)
        .context("lost processor input")?;
    pool.advance_to(edit);
    ensure!(pool.invalidate_from(revised.decision.presentation) == 1);
    let mut job = pool
        .start(revised, revised.production)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    transform.frame(input, job.pixels_mut())?;
    pool.advance_to(edit + 1);
    ensure!(matches!(pool.complete(job, true), Ok(true)));
    store.advance_to(revised.expiry);
    ensure!(store.ready(source).is_none());
    store.assert_consistent();
    pool.advance_to(revised.render_by);
    Ok(pool.handoff(revised).context("missed revised handoff")?)
}
