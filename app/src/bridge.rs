//! SSH stdio sidecar. No listener, recorder thread changes or disk subscription.
use crate::{control, snapshot};
mod cameras;
mod returns;
mod review;
use anyhow::{Context, Result, ensure};
use replay_app::proxy::encode;
use replay_mxl::{BYTES, Reader};
use replay_processing::proxy::{MAX_REQUEST, Packet};
use returns::Encoder;
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
};

struct Pictures {
    epoch: Option<u64>,
    readers: Vec<Reader>,
    frames: Vec<Vec<u8>>,
    encoder: Encoder,
}

fn status(path: &Path) -> Result<(u64, u64)> {
    let s: serde_json::Value = serde_json::from_str(&control::send(path, "status")?)?;
    Ok((
        s["epoch"].as_u64().context("missing epoch")?,
        s["next"].as_u64().context("missing tick")?,
    ))
}

impl Pictures {
    fn new(encoder: Encoder) -> Self {
        Self {
            epoch: None,
            readers: vec![],
            frames: vec![],
            encoder,
        }
    }

    fn sample(&mut self, path: &Path, images: [Vec<u8>; 2]) -> Result<Packet> {
        let start = std::time::Instant::now();
        let report = control::send(path, "monitor")?.into_bytes();
        let mut h = snapshot::header(&report)?;
        if self.epoch != Some(h.epoch) {
            self.readers.clear();
            self.frames.resize_with(h.count, || vec![0; BYTES]);
            for (_, flow) in &snapshot::BUSES[..h.count] {
                self.readers.push(Reader::new(&path.join("domain"), flow)?);
            }
            // Once attached the readers remain on these mappings. Never pair
            // an old monitor reply with a newly restarted domain.
            ensure!(status(path)?.0 == h.epoch, "session changed during attach");
            self.epoch = Some(h.epoch);
        }
        ensure!(self.readers.len() == h.count, "bus count changed");
        // Copy both short-lived publications before spending time on either
        // JPEG. Never substitute the previous frame for a missing Grain.
        let mut present = [false; 2];
        for (i, reader) in self.readers.iter_mut().enumerate() {
            present[i] = reader.try_read(h.index, &mut self.frames[i])?;
        }
        let images = self.encoder.images(&mut self.frames, present, images)?;
        let mut packet = Packet { report, images };
        // Measure inside the desk's request. Sample elapsed first so the
        // desk never subtracts time after the output-clock measurement.
        let service_us = start.elapsed().as_micros();
        if let Ok(offset) = replay_mxl::publication_offset_us(h.index) {
            h.data["return_timing"] = serde_json::json!({
                "service_us": service_us,
                "boundary_us": offset,
            });
            let timed = serde_json::to_vec(&h.data)?;
            if timed.len() <= replay_processing::proxy::MAX_REPORT {
                packet.report = timed;
            }
        }
        Ok(packet)
    }
}

fn still(path: &Path) -> Result<Packet> {
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(u64::try_from(2 * BYTES + 65536 + 16)?)
        .read_to_end(&mut bytes)?;
    let (h, frames) = snapshot::unpack(&bytes, control::expected_epoch()?)?;
    let mut packet = Packet {
        report: serde_json::to_vec(&h.data)?,
        ..Packet::default()
    };
    let mut rgb = Vec::new();
    for (frame, jpeg) in frames.as_chunks::<BYTES>().0.iter().zip(&mut packet.images) {
        *jpeg = encode(frame, &mut rgb)?;
    }
    Ok(packet)
}

fn edit(path: &Path, request: &str) -> Result<Packet> {
    let reply = if request == "monitor" {
        control::send(path, "monitor")?
    } else {
        let (epoch, next) = status(path)?;
        match control::preview_request(request, epoch, next) {
            Ok(()) => control::send_exact(path, request)?,
            Err(reason) => reason.to_owned(),
        }
    };
    Ok(Packet {
        report: reply.into_bytes(),
        ..Packet::default()
    })
}

fn serve_stream(
    mut input: impl BufRead,
    mut out: impl Write,
    mut reply: impl FnMut(&str, [Vec<u8>; 2]) -> Result<Packet>,
) -> Result<()> {
    let mut images = Default::default();
    let mut request = String::new();
    loop {
        request.clear();
        let n = input
            .by_ref()
            .take(u64::try_from(MAX_REQUEST + 2)?)
            .read_line(&mut request)?;
        if n == 0 {
            return Ok(());
        }
        ensure!(
            n <= MAX_REQUEST + 1 && request.ends_with('\n'),
            "invalid bridge request"
        );
        request.pop();
        let packet = reply(&request, images)?;
        packet.write(&mut out)?;
        images = packet.images;
    }
}

pub fn serve(path: &Path, mode: &str) -> Result<()> {
    ensure!(!io::stdout().is_terminal(), "bridge requires a binary pipe");
    let input = io::stdin().lock();
    let output = io::stdout().lock();
    match mode {
        "cameras" => Encoder::with_worker(|encoder| {
            let mut source = cameras::Cameras::new(encoder);
            serve_stream(input, output, |request, images| {
                source.sample(path, request, images)
            })
        }),
        "pictures" => Encoder::with_worker(|encoder| {
            let mut source = Pictures::new(encoder);
            serve_stream(input, output, |request, images| {
                ensure!(request == "pictures", "read-only picture channel");
                source.sample(path, images)
            })
        }),
        "preview" => serve_stream(input, output, |request, _| edit(path, request)),
        "still" => still(path)?.write(output),
        "review" => review::serve(path, input, output),
        _ => anyhow::bail!("expected pictures, cameras, preview, review or still"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_app::schedule::{Bus, Output, Schedule, Switcher};
    use std::time::Duration;

    #[test]
    #[ignore = "manual release proxy pair measurement; set REPLAY_PROXY_FRAME"]
    fn proxy_pair_cost() -> Result<()> {
        let mut first = vec![0; BYTES];
        std::fs::File::open(
            std::env::var_os("REPLAY_PROXY_FRAME").context("set REPLAY_PROXY_FRAME")?,
        )?
        .read_exact(&mut first)?;
        eprintln!("serial");
        measure(&mut Encoder::default(), first.clone())?;
        eprintln!("paired");
        Encoder::with_worker(|mut encoder| {
            ensure!(
                encoder.paired(),
                "paired measurement requires helper thread"
            );
            measure(&mut encoder, first)
        })
    }

    fn measure(encoder: &mut Encoder, first: Vec<u8>) -> Result<()> {
        use std::{hint::black_box, time::Instant};
        let recycle = std::env::var_os("REPLAY_PROXY_FRESH").is_none();
        let mut frames = [first.clone(), first];
        let mut sample = |images| -> Result<_> {
            let start = Instant::now();
            let pair = encoder.images(black_box(&mut frames), [true, true], images)?;
            let elapsed = start.elapsed();
            ensure!(
                pair[0] == pair[1] && !pair[0].is_empty(),
                "inconsistent return images"
            );
            Ok((elapsed, pair))
        };
        let (_, mut pair) = sample(Default::default())?;
        let expected = pair[0].clone();
        let mut times = [Duration::ZERO; 100];
        for t in &mut times {
            if !recycle {
                pair = Default::default();
            }
            let (elapsed, images) = sample(pair)?;
            pair = images;
            ensure!(pair[0] == expected, "inconsistent JPEG");
            *t = elapsed;
        }
        times.sort_unstable();
        eprintln!(
            "proxy pairs recycle={recycle} n=100 bytes/image={} mean={:?} p50={:?} p95={:?} p99={:?} max={:?}",
            expected.len(),
            times.iter().sum::<Duration>() / 100,
            times[49],
            times[94],
            times[98],
            times[99]
        );
        Ok(())
    }

    fn fixture(
        path: &Path,
        history_ns: u64,
    ) -> Result<(
        [replay_mxl::Writer; 2],
        control::Status,
        [Schedule; 2],
        crate::metrics::Metrics,
    )> {
        let domain = path.join("domain");
        std::fs::create_dir(&domain)?;
        std::fs::write(
            domain.join("options.json"),
            serde_json::to_vec(
                &serde_json::json!({"urn:x-mxl:option:history_duration/v1.0":history_ns}),
            )?,
        )?;
        let mut writers = [
            replay_mxl::Writer::new(&domain, control::PROGRAM)?,
            replay_mxl::Writer::new(&domain, control::PREVIEW)?,
        ];
        let mut schedules = [
            Schedule::delayed(64, 10).unwrap(),
            Schedule::delayed(64, 10).unwrap(),
        ];
        let mut metrics = crate::metrics::Metrics::default();
        let mut frame = vec![0; BYTES];
        for (camera, s) in schedules.iter_mut().enumerate() {
            for tick in 0..30 {
                let write = s.storage.capture(tick).unwrap();
                s.storage.complete(write.buffer, true);
                s.advance();
                let output = if tick < 10 {
                    Output::Black
                } else {
                    Output::Frame {
                        buffer: 0,
                        source: tick - 10,
                    }
                };
                metrics.outputs[camera].publish(tick, camera, output, false, |_| unreachable!());
            }
            replay_app::fixture::generate(&mut frame, 129 + camera as u64);
            writers[camera].publish(129, &frame)?;
        }
        let status = control::Status {
            epoch: 100,
            next: 30,
            cameras: 2,
            delay: 10,
            input_flows: [control::CAMERA, control::CAMERA_B]
                .map(|id| Some(control::FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        Ok((writers, status, schedules, metrics))
    }

    #[test]
    #[ignore = "manual two-host desk test; fixed Grains, no running media clock"]
    fn remote_fixture() -> Result<()> {
        let dir = tempfile::Builder::new()
            .prefix("replay-bridge-test-")
            .tempdir_in("/dev/shm")?;
        let path = dir.path();
        let (_writers, status, mut schedules, mut metrics) = fixture(path, 40_000_000)?;
        let server = control::listen(path)?;
        server.set_nonblocking(false)?;
        server.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut switcher = Switcher::new(10);
        eprintln!("Fixed test session: {}", path.display());
        if let Ok(file) = std::env::var("REPLAY_TEST_RENDEZVOUS") {
            std::fs::File::create_new(file)?.write_all(path.as_os_str().as_encoded_bytes())?;
        }
        for _ in 0..60 {
            if control::service(
                &server,
                &mut schedules,
                &mut switcher,
                &status,
                |bus, _, _, _, _| assert_eq!(bus, Bus::Preview),
                |_, _, _| unreachable!(),
                &mut metrics,
            )? {
                assert!(
                    schedules
                        .iter()
                        .all(|s| s.timeline(Bus::Programme).next().is_none())
                );
                assert_eq!(schedules[0].timeline(Bus::Preview).next().unwrap().at, 33);
                return Ok(());
            }
        }
        anyhow::bail!("fixture expired")
    }

    fn step_server(path: &Path) -> Result<std::os::unix::net::UnixDatagram> {
        let server = control::listen(path)?;
        server.set_nonblocking(false)?;
        server.set_read_timeout(Some(Duration::from_secs(10)))?;
        eprintln!("Stepped test session: {}", path.display());
        if let Ok(file) = std::env::var("REPLAY_TEST_RENDEZVOUS") {
            std::fs::File::create_new(file)?.write_all(path.as_os_str().as_encoded_bytes())?;
        }
        Ok(server)
    }

    #[test]
    #[ignore = "manual two-host cue drill; advances only on control requests"]
    fn stepped_fixture() -> Result<()> {
        let dir = tempfile::Builder::new()
            .prefix("replay-step-test-")
            .tempdir_in("/dev/shm")?;
        let path = dir.path();
        // The request completing a batch can still be copying both Grains
        // while the next pair is published. Leave room for that overlap.
        let (mut writers, mut status, mut schedules, mut metrics) = fixture(path, 80_000_000)?;
        let reserved = std::env::var_os("REPLAY_TEST_BOOKING").map(|_| {
            let shot = replay_app::schedule::Clip::freeze(12, 145, 10).unwrap();
            Schedule::sequence(&mut schedules, Bus::Preview, &[(0, shot)]).unwrap();
            shot
        });
        let trace = std::env::var_os("REPLAY_TEST_TRACE")
            .map(|_| crate::telemetry::Log::new(&std::fs::File::open(path)?, status.epoch))
            .transpose()?;
        let server = step_server(path)?;
        let mut switcher = Switcher::new(10);
        let mut frame = vec![0; BYTES];
        // No wall-clock playout: each full service batch releases one tick.
        for _ in 0..100 {
            let before = metrics.control.received;
            if control::service(
                &server,
                &mut schedules,
                &mut switcher,
                &status,
                |bus, camera, clip, kind, cue| {
                    assert_eq!(bus, Bus::Preview);
                    if let Some(log) = &trace {
                        log.record(crate::driver::edit_event(
                            &status, 0, bus, camera, clip, kind, cue,
                        ));
                    }
                },
                |_, _, _| unreachable!(),
                &mut metrics,
            )? {
                if let Some(shot) = reserved {
                    assert!(schedules[0].timeline(Bus::Preview).any(|clip| clip == shot));
                }
                if let Some(mut log) = trace {
                    log.finish()?;
                    ensure!(log.dropped() == 0, "dropped stepped telemetry");
                    crate::events::verify_drill(path, status.epoch)?;
                }
                return Ok(());
            }
            assert_eq!(metrics.control.received - before, 4, "incomplete batch");
            for s in &mut schedules {
                assert!(s.timeline(Bus::Programme).next().is_none());
                while let Some(read) = s.storage.prefetch() {
                    s.storage.complete(read.buffer, true);
                }
            }
            publish_step(
                &status,
                &mut switcher,
                &schedules,
                &mut writers,
                &mut frame,
                &mut metrics,
                trace.as_ref(),
            )?;
            for s in &mut schedules {
                s.advance();
                let write = s.storage.capture(status.next).unwrap();
                s.storage.complete(write.buffer, true);
            }
            status.next += 1;
        }
        anyhow::bail!("fixture request budget reached")
    }

    fn publish_step(
        status: &control::Status,
        switcher: &mut Switcher,
        schedules: &[Schedule],
        writers: &mut [replay_mxl::Writer],
        frame: &mut [u8],
        metrics: &mut crate::metrics::Metrics,
        trace: Option<&crate::telemetry::Log>,
    ) -> Result<()> {
        for (bus, writer) in Bus::ALL.into_iter().zip(writers) {
            let (camera, output, inserted) = switcher.select_with_origin(schedules, bus);
            let Output::Frame { source, .. } = output else {
                anyhow::bail!("missing {bus:?} fixture frame at {}", status.next);
            };
            if bus == Bus::Programme {
                assert_eq!((camera, source), (0, status.next - 10));
            }
            replay_app::fixture::generate(frame, source + 1000 * camera as u64);
            writer.publish(status.epoch + status.next, frame)?;
            metrics.outputs[bus as usize].publish(
                status.next,
                camera,
                output,
                false,
                |_| unreachable!(),
            );
            let origin = metrics.outputs[bus as usize].origin(inserted);
            if bus == Bus::Preview
                && let Some(log) = trace
            {
                log.record(crate::telemetry::Event {
                    kind: "present",
                    bus: Some("preview"),
                    camera: Some(camera),
                    source,
                    tick: status.next,
                    due: status.next,
                    origin: Some(origin),
                    offset_us: Some(0),
                    ..Default::default()
                });
            }
        }
        Ok(())
    }

    #[test]
    fn same_grain_pair_and_guarded_edit_through_real_control_socket() -> Result<()> {
        let dir = tempfile::tempdir_in("/dev/shm")?;
        let path = dir.path();
        let (mut writers, status, mut schedules, mut metrics) = fixture(path, 40_000_000)?;
        let server = control::listen(path)?;
        server.set_nonblocking(false)?;
        server.set_read_timeout(Some(Duration::from_millis(100)))?;
        let mut switcher = Switcher::new(10);
        std::thread::scope(|scope| -> Result<()> {
            let job = scope.spawn(move || -> Result<()> {
                for _ in 0..32 {
                    if control::service(
                        &server,
                        &mut schedules,
                        &mut switcher,
                        &status,
                        |bus, _, _, _, _| assert_eq!(bus, Bus::Preview),
                        |_, _, _| unreachable!(),
                        &mut metrics,
                    )? {
                        assert_eq!(schedules[0].timeline(Bus::Programme).count(), 0);
                        return Ok(());
                    }
                }
                anyhow::bail!("fixture did not stop")
            });
            let mut source = Pictures::new(Encoder::default());
            let pair = source.sample(path, Default::default())?;
            for jpeg in &pair.images {
                let image = image::load_from_memory(jpeg)?;
                assert_eq!((image.width(), image.height()), (320, 180));
            }
            let request = format!(
                "@100 before 55 instant-feed preview {} 10 --half",
                control::SOURCE
            );
            let booked: serde_json::Value = serde_json::from_slice(&edit(path, &request)?.report)?;
            assert_eq!(booked["at"], 33);
            assert_eq!(
                edit(
                    path,
                    "@100 before 30 clear-current preview 53 if-revision 3"
                )?
                .report,
                b"command expired"
            );
            writers[1].publish(131, &vec![0; BYTES])?;
            let expected = pair.images[0].clone();
            let updated = source.sample(path, pair.images)?;
            let report: serde_json::Value = serde_json::from_slice(&updated.report)?;
            assert_eq!(report["next_preview"]["at"], 33);
            assert_eq!(report["preview_revision"], 3);
            assert_eq!(
                edit(
                    path,
                    "@100 before 55 clear-current preview 53 if-revision 1"
                )?
                .report,
                b"preview revision changed"
            );
            assert_eq!(updated.images[0], expected);
            assert!(updated.images[1].is_empty());
            control::send_exact(path, "stop")?;
            job.join().unwrap()
        })
    }

    #[test]
    fn rejects_unbounded_or_non_preview_edits() {
        let check = |s: &str| control::preview_request(s, 100, 10);
        assert!(check("@100 before 35 clear-current preview 20 if-revision 3").is_ok());
        let reroute = format!("@100 before 20 return-cut preview {} 20", control::SOURCE);
        assert!(check(&format!("{reroute} if-revision 3")).is_ok());
        assert!(check(&reroute).is_err());
        for bad in [
            "@100 before 35 clear-current preview 20",
            "@100 before 36 clear-current preview 20 if-revision 3",
            "@100 before 10 clear-current preview 20",
            "@100 before 20 clear programme",
            "@100 before 20 clear-current programme 20",
            "@100 before 20 stop",
            "@100 before 20 take",
            "@100 clear-current preview 20",
            "@101 before 20 clear-current preview 20",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }
}
