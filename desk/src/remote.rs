//! Two independent SSH processes. Each channel has at most one in-flight
//! request. Discard a failed stream; never resend a control operation.
use crate::{Snapshot, compare, decode};
use anyhow::{Context, Result, ensure};
use image::ImageDecoder;
use replay_processing::{
    proxy::{MAX_REQUEST, Packet},
    v210::{PROXY_HEIGHT, PROXY_WIDTH},
};
use std::{
    io::{Cursor, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

/// A responsive SSH channel can still be serving a stopped media clock.
#[derive(Default)]
pub struct Progress {
    last: Option<(u64, u64, Instant)>,
    notified: bool,
    confirmed: bool,
    failures: u32,
}

impl Progress {
    const LIMIT: Duration = Duration::from_millis(500);

    /// Age starts before the request, not when a delayed reply is decoded.
    /// An epoch change or reconnect needs two samples showing forward motion.
    pub fn observe(&mut self, epoch: u64, tick: u64, start: Instant) -> bool {
        let previous = self.last.filter(|(e, _, _)| *e == epoch);
        if previous.is_some_and(|(_, t, _)| tick < t) {
            self.confirmed = false;
            return false;
        }
        if previous.is_none_or(|(_, t, _)| tick > t) {
            self.confirmed =
                previous.is_some() && self.failures == 0 && start.elapsed() < Self::LIMIT;
            self.last = Some((epoch, tick, start));
            self.notified = false;
        }
        self.failures = 0;
        true
    }

    pub fn failed(&mut self) {
        self.confirmed = false;
        self.failures = self.failures.saturating_add(1);
    }

    pub fn label(&self) -> String {
        if self.failures > 0 {
            return format!("Reconnecting   ·   attempt {}", self.failures);
        }
        if self.last.is_none() {
            return "Connecting".into();
        }
        if self.stale() {
            return if self
                .last
                .is_some_and(|(_, _, time)| time.elapsed() >= Self::LIMIT)
            {
                "STALE   ·   Waiting for fresh pictures".into()
            } else {
                "Checking picture clock".into()
            };
        }
        "Remote desk   ·   Receiving".into()
    }

    pub fn stale(&self) -> bool {
        !self.confirmed
            || self
                .last
                .is_none_or(|(_, _, time)| time.elapsed() >= Self::LIMIT)
    }

    pub fn mark_stale(&mut self) -> bool {
        if self.notified || !self.stale() {
            return false;
        }
        self.notified = true;
        true
    }
}

struct Link {
    child: Child,
    stream: UnixStream,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Remote {
    host: String,
    session: String,
    binary: String,
    pictures: Mutex<Option<Link>>,
    control: Mutex<Option<Link>>,
}

impl Remote {
    pub fn new(host: &str, session: &str) -> Result<Self> {
        let binary = std::env::var("REPLAY_REMOTE_BIN")
            .unwrap_or_else(|_| "projects/replay_mxl/target/release/replay".into());
        ensure!(
            !host.is_empty()
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"@._-:".contains(&b)),
            "use an SSH host or alias"
        );
        for token in [session, &binary] {
            ensure!(
                !token.is_empty()
                    && !token.starts_with('-')
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
                "invalid remote path"
            );
        }
        Ok(Self {
            host: host.into(),
            session: session.into(),
            binary,
            pictures: Mutex::new(None),
            control: Mutex::new(None),
        })
    }

    fn open(&self, mode: &str) -> Result<Link> {
        let (stream, peer) = UnixStream::pair()?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let child = Command::new("ssh")
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oControlPath=none",
                "-oClearAllForwardings=yes",
                "-oForwardAgent=no",
                "-oConnectTimeout=6",
                "--",
                &self.host,
                &self.binary,
                "bridge",
                &self.session,
                mode,
            ])
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .spawn()
            .context("start ssh")?;
        Ok(Link { child, stream })
    }

    fn request(&self, channel: &Mutex<Option<Link>>, mode: &str, request: &[u8]) -> Result<Packet> {
        Ok(self.batch(channel, mode, &[request])?.pop().unwrap())
    }

    fn batch(
        &self,
        channel: &Mutex<Option<Link>>,
        mode: &str,
        requests: &[&[u8]],
    ) -> Result<Vec<Packet>> {
        ensure!((1..=4).contains(&requests.len()), "invalid batch size");
        let mut lines = Vec::new();
        for request in requests {
            ensure!(
                request.len() <= MAX_REQUEST && !request.contains(&b'\n'),
                "invalid request"
            );
            lines.extend_from_slice(request);
            lines.push(b'\n');
        }
        let mut slot = channel
            .lock()
            .map_err(|_| anyhow::anyhow!("bridge channel unavailable"))?;
        let mut link = match slot.take() {
            Some(link) => link,
            None => self.open(mode)?,
        };
        link.stream.write_all(&lines)?;
        let mut packets = Vec::with_capacity(requests.len());
        for _ in requests {
            packets.push(Packet::read(&mut link.stream).context("SSH bridge reply")?);
        }
        link.stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        *slot = Some(link);
        Ok(packets)
    }

    pub fn control(&self, request: &[u8]) -> Result<Vec<u8>> {
        let packet = self.request(&self.control, "preview", request)?;
        ensure!(
            packet.images.iter().all(Vec::is_empty),
            "unexpected control payload"
        );
        Ok(packet.report)
    }

    pub fn sample(&self) -> Result<Snapshot> {
        pictures(self.request(&self.pictures, "pictures", b"pictures")?)
    }

    pub fn review(&self, line: &str) -> Result<Packet> {
        self.request(&self.pictures, "review", line.as_bytes())
    }

    pub fn review_batch(&self, lines: &[String]) -> Result<Vec<Packet>> {
        self.batch(
            &self.pictures,
            "review",
            &lines.iter().map(|s| s.as_bytes()).collect::<Vec<_>>(),
        )
    }

    pub fn still(&self) -> Result<Snapshot> {
        let mut link = self.open("still")?;
        pictures(Packet::read(&mut link.stream)?)
    }
}

fn pictures(packet: Packet) -> Result<Snapshot> {
    let mut snapshot = decode(&packet.report)?;
    ensure!(
        snapshot.inspection.tick > 0
            && snapshot.programme_output.is_some()
            && snapshot.preview_output.is_some() == snapshot.inputs[1].is_some(),
        "missing publication metadata"
    );
    for (report, bytes) in [&mut snapshot.programme_output, &mut snapshot.preview_output]
        .into_iter()
        .zip(packet.images)
    {
        let Some(report) = report else {
            ensure!(bytes.is_empty(), "unexpected preview proxy");
            continue;
        };
        if bytes.is_empty() {
            report.proxy_missing = true;
            continue;
        }
        let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))?;
        ensure!(
            decoder.dimensions() == (PROXY_WIDTH.try_into()?, PROXY_HEIGHT.try_into()?),
            "invalid proxy dimensions"
        );
        let mut pixels = image::DynamicImage::from_decoder(decoder)?
            .into_rgba8()
            .into_raw();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        report.proxy = Some(compare::image_from_bgra(pixels)?);
    }
    Ok(snapshot)
}

pub fn export(s: &Snapshot) -> Result<()> {
    let images = [&s.programme_output, &s.preview_output]
        .into_iter()
        .flatten()
        .map(|r| r.proxy.as_ref().context("published proxy unavailable"))
        .collect::<Result<Vec<_>>>()?;
    eprintln!(
        "Proxy epoch {} · published tick {}",
        s.inspection.epoch,
        s.inspection.tick - 1
    );
    compare::png_strip(&images)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_publications_cannot_keep_the_edit_window_alive() {
        let mut p = Progress::default();
        let now = Instant::now();
        p.observe(42, 3, now.checked_sub(Duration::from_secs(1)).unwrap());
        p.observe(42, 3, now);
        assert!(p.stale());
        assert!(p.mark_stale());
        assert!(!p.mark_stale());
        p.observe(43, 1, Instant::now());
        assert!(p.stale());
        p.observe(43, 2, Instant::now());
        assert!(!p.stale());
    }
    #[test]
    fn a_delayed_advancing_sample_and_backwards_clock_cannot_arm_editing() {
        let mut p = Progress::default();
        let now = Instant::now();
        let old = now.checked_sub(Duration::from_secs(1)).unwrap();
        p.observe(10, 41, old);
        p.observe(10, 42, old);
        assert!(p.stale());
        p.observe(10, 43, now);
        assert!(!p.stale());
        assert!(!p.observe(10, 41, now));
        assert!(p.stale());
        p.observe(10, 43, now);
        assert!(p.stale());
        p.failed();
        p.observe(10, 45, now);
        assert!(p.stale());
        p.observe(10, 46, now);
        assert!(!p.stale());
    }
    #[test]
    fn rejects_remote_shell_syntax_and_untrusted_sizes() {
        for (host, path) in [
            ("-oProxyCommand=x", "/test"),
            ("user@host", "/test;exit"),
            ("host", "$(id)"),
        ] {
            assert!(Remote::new(host, path).is_err());
        }
        let mut packet = Packet {
            report: include_bytes!("../monitor-example.json").to_vec(),
            ..Packet::default()
        };
        image::codecs::jpeg::JpegEncoder::new(&mut packet.images[0])
            .encode(&[0; 3], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert!(pictures(packet).is_err());
    }
}
