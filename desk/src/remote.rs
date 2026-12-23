//! Two independent SSH processes. Each channel has at most one in-flight
//! request. Discard a failed stream; never resend a control operation.
pub(crate) mod cameras;
mod check;
mod delivery;
pub(crate) use delivery::{Cadence, ReturnTiming};
pub const PICTURE_INTERVAL: Duration = Duration::from_millis(40);
use crate::{Snapshot, compare, decode};
use anyhow::{Context, Result, ensure};
use replay_processing::proxy::{MAX_REQUEST, Packet};
use std::{
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

/// A responsive SSH channel can still be serving a stopped media clock.
#[derive(Default)]
pub struct Progress {
    delivery: delivery::Window,
    network: bool,
    cadence: Cadence,
    last: Option<(u64, u64, Instant)>,
    notified: bool,
    age_notified: bool,
    confirmed: bool,
    interrupted: bool,
    failures: u32,
    fault: Option<String>,
}

impl Progress {
    pub fn record(&mut self, s: &Snapshot, started: Instant, ready: Option<Instant>) {
        if self.network {
            self.delivery.record(s, started, ready, self.expired());
        }
    }

    pub fn delivery(&self) -> Option<(String, bool)> {
        self.delivery.label(self.cadence)
    }

    pub fn new(network: bool, cadence: Cadence) -> Self {
        Self {
            network,
            cadence,
            ..Default::default()
        }
    }
    const LIMIT: Duration = Duration::from_millis(500);

    // Advisory only. The estimate includes an upper bound on transit,
    // not a measurement of network delay or an editorial guard.
    pub fn age_warning(&self) -> bool {
        !self.stale()
            && self
                .last
                .is_some_and(|(_, _, origin)| origin.elapsed() >= Duration::from_millis(100))
    }

    pub fn mark_age_warning(&mut self) -> bool {
        if self.age_notified || !self.age_warning() {
            return false;
        }
        self.age_notified = true;
        true
    }

    pub fn observe_sample(&mut self, s: &Snapshot, start: Instant) -> bool {
        let prior = s
            .return_timing
            .as_ref()
            .filter(|_| self.network)
            .map_or(Duration::ZERO, |t| t.prior_age(start.elapsed()));
        let Some(origin) = start.checked_sub(prior) else {
            self.failed("Invalid publication clock");
            return false;
        };
        let accepted = self.observe(s.inspection.epoch, s.inspection.tick, origin);
        if accepted && self.expired() && !prior.is_zero() {
            self.fault = Some(
                "Output age reached the 500 ms limit. Check playout and the picture link.".into(),
            );
        }
        accepted
    }

    /// Age starts no later than the request, never when the reply is decoded.
    /// An epoch change or reconnect needs two samples showing forward motion.
    fn observe(&mut self, epoch: u64, tick: u64, start: Instant) -> bool {
        let previous = self.last.filter(|(e, _, _)| *e == epoch);
        if let Some((_, t, _)) = previous
            && tick < t
        {
            self.delivery.clear();
            self.confirmed = false;
            self.interrupted = true;
            self.fault = Some(format!(
                "Ignored backwards clock: epoch {epoch}, received tick {tick} after {t}"
            ));
            return false;
        }
        if previous.is_none_or(|(_, t, _)| tick > t) {
            self.confirmed = previous.is_some()
                && !self.interrupted
                && !self.expired()
                && start.elapsed() < Self::LIMIT;
            self.interrupted = false;
            self.last = Some((epoch, tick, start));
            self.notified = false;
            self.age_notified = false;
            if self.confirmed {
                self.fault = None;
            }
        } else if let Some((_, _, origin)) = &mut self.last {
            *origin = (*origin).min(start);
        }
        self.failures = 0;
        true
    }

    pub fn failed(&mut self, reason: &str) {
        self.delivery.clear();
        self.confirmed = false;
        self.interrupted = true;
        self.failures = self.failures.saturating_add(1);
        self.fault = Some(reason.to_owned());
    }

    pub fn diagnostic(&self) -> String {
        self.fault.clone().unwrap_or_else(|| {
            if self.expired() {
                "No fresh advancing monitor sample within 500 ms. Check the recorder clock and monitor link.".into()
            } else {
                "Waiting for two fresh monitor samples showing forward motion.".into()
            }
        })
    }

    pub fn label(&self) -> String {
        if self.failures > 0 {
            return format!("Reconnecting   ·   attempt {}", self.failures);
        }
        if self.last.is_none() {
            return "Connecting".into();
        }
        if self.stale() {
            return if self.expired() {
                "STALE   ·   Waiting for fresh pictures".into()
            } else {
                "Checking picture clock".into()
            };
        }
        if self.age_warning() {
            if self.network {
                "Remote · Est. age ≥100 ms".into()
            } else {
                "Monitor age ≥100 ms".into()
            }
        } else if self.network {
            "Remote · Receiving".into()
        } else {
            "Local · Receiving".into()
        }
    }

    pub fn stale(&self) -> bool {
        !self.confirmed || self.expired()
    }

    pub fn expired(&self) -> bool {
        self.last
            .is_some_and(|(_, _, time)| time.elapsed() >= Self::LIMIT)
    }

    // Waiting for the second sample is stale but not yet expired. Don't
    // consume the expiry notification while confirming the clock.
    pub fn mark_expired(&mut self) -> bool {
        if self.notified || !self.expired() {
            return false;
        }
        self.notified = true;
        true
    }
}

const CONNECT: Duration = Duration::from_secs(10);
const EXCHANGE: Duration = Duration::from_secs(2);

// Drop the socket before killing and reaping SSH. Scripted peers need no child.
struct Link<C = Ssh> {
    stream: UnixStream,
    _child: C,
}

struct Ssh(Child);

impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Socket timeouts are per syscall. Charge every short read/write, including
// read_exact's retries, to the same deadline across the whole batch.
struct Transaction<'a> {
    stream: &'a UnixStream,
    end: Instant,
    now: &'a dyn Fn() -> Instant,
}

impl Transaction<'_> {
    fn remaining(&self) -> io::Result<Duration> {
        self.end
            .checked_duration_since((self.now)())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }

    fn reply(&mut self) -> Result<Packet> {
        let packet = Packet::read(&mut *self).context("SSH bridge reply")?;
        // The last read may have returned after the deadline.
        self.remaining()
            .context("SSH bridge reply completed after deadline")?;
        Ok(packet)
    }
}

fn socket_error(error: io::Error) -> io::Error {
    // Unix reports an expired socket timeout as EAGAIN/EWOULDBLOCK.
    if error.kind() == io::ErrorKind::WouldBlock {
        io::ErrorKind::TimedOut.into()
    } else {
        error
    }
}

impl Read for Transaction<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf).map_err(socket_error)
    }
}

impl Write for Transaction<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(self.remaining()?.min(EXCHANGE)))?;
        self.stream.write(buf).map_err(socket_error)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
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
        self.open_with_stderr(mode, Stdio::inherit())
    }

    fn open_with_stderr(&self, mode: &str, stderr: Stdio) -> Result<Link> {
        let (stream, peer) = UnixStream::pair()?;
        let child = Command::new("ssh")
            // The desk validates live reports locally. Don't forward its
            // pin to unrelated still and archive commands via SendEnv.
            .env_remove("REPLAY_EXPECT_EPOCH")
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
            .stderr(stderr)
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .spawn()
            .context("start ssh")?;
        Ok(Link {
            stream,
            _child: Ssh(child),
        })
    }

    fn request(&self, channel: &Mutex<Option<Link>>, mode: &str, request: &[u8]) -> Result<Packet> {
        Ok(
            Self::batch(channel, mode, &[request], || self.open(mode), &Instant::now)?
                .pop()
                .unwrap(),
        )
    }

    fn batch<C>(
        channel: &Mutex<Option<Link<C>>>,
        mode: &str,
        requests: &[&[u8]],
        open: impl FnOnce() -> Result<Link<C>>,
        now: &dyn Fn() -> Instant,
    ) -> Result<Vec<Packet>> {
        let start = now();
        ensure!(
            requests.len() == 1 || (mode == "review" && (2..=4).contains(&requests.len())),
            "invalid batch size"
        );
        let mut lines = Vec::new();
        for request in requests {
            ensure!(
                request.len() <= MAX_REQUEST && !request.contains(&b'\n'),
                "invalid request"
            );
            lines.extend_from_slice(request);
            lines.push(b'\n');
        }
        // Don't queue a time-sensitive request behind another exchange.
        let mut slot = channel
            .try_lock()
            .map_err(|_| anyhow::anyhow!("bridge channel unavailable"))?;
        let (link, budget, connection) = match slot.take() {
            Some(link) => (link, EXCHANGE, "existing"),
            None => (
                open().with_context(|| format!("open {mode} SSH link"))?,
                CONNECT,
                "new",
            ),
        };
        let context = || {
            format!(
                "{connection} {mode} SSH link ({}s deadline)",
                budget.as_secs()
            )
        };
        let mut tx = Transaction {
            stream: &link.stream,
            end: start + budget,
            now,
        };
        tx.write_all(&lines)
            .context("SSH bridge request")
            .with_context(context)?;
        let mut packets = Vec::with_capacity(requests.len());
        for _ in requests {
            let packet = tx.reply().with_context(context)?;
            ensure!(
                mode != "preview" || packet.images.iter().all(Vec::is_empty),
                "unexpected control payload"
            );
            packets.push(packet);
        }
        *slot = Some(link);
        Ok(packets)
    }

    pub fn control(&self, request: &[u8]) -> Result<Vec<u8>> {
        let packet = self.request(&self.control, "preview", request)?;
        Ok(packet.report)
    }

    pub fn sample(&self) -> Result<Snapshot> {
        live_pictures(self.request(&self.pictures, "pictures", b"pictures")?)
    }

    pub fn review(&self, line: &str) -> Result<Packet> {
        self.request(&self.pictures, "review", line.as_bytes())
    }

    pub fn review_batch(&self, lines: &[String]) -> Result<Vec<Packet>> {
        Self::batch(
            &self.pictures,
            "review",
            &lines.iter().map(|s| s.as_bytes()).collect::<Vec<_>>(),
            || self.open("review"),
            &Instant::now,
        )
    }

    pub fn still(&self) -> Result<Snapshot> {
        let end = Instant::now() + CONNECT;
        let link = self.open("still")?;
        pictures(
            Transaction {
                stream: &link.stream,
                end,
                now: &Instant::now,
            }
            .reply()?,
        )
    }
}

fn pictures(packet: Packet) -> Result<Snapshot> {
    let s = live_pictures(packet)?;
    for (name, output) in [
        ("Programme", &s.programme_output),
        ("Preview", &s.preview_output),
    ] {
        if let Some(error) = output.as_ref().and_then(|r| r.proxy_error.as_ref()) {
            anyhow::bail!("{name} proxy: {error}");
        }
    }
    Ok(s)
}

// The packet is already framed. One broken JPEG cannot change the
// association of its neighbour with the validated publication report.
fn live_pictures(packet: Packet) -> Result<Snapshot> {
    let mut snapshot = decode(&packet.report)?;
    snapshot.reply_bytes = packet.encoded_len();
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
        match decode_proxy(bytes) {
            Ok(image) => report.proxy = Some(image),
            Err(error) => {
                report.proxy_missing = true;
                report.proxy_error = Some(error.to_string());
            }
        }
    }
    Ok(snapshot)
}

fn decode_proxy(bytes: Vec<u8>) -> Result<std::sync::Arc<gpui::RenderImage>> {
    compare::image_from_bgra(crate::jpeg::live(&bytes)?)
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
mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::v210::{PROXY_HEIGHT, PROXY_WIDTH};
    #[test]
    fn age_advice_survives_repeats_but_never_swallows_expiry() {
        let mut p = Progress::new(true, Cadence::Fast);
        let now = Instant::now();
        p.observe(1, 1, now - Duration::from_millis(220));
        assert!(!p.mark_age_warning());
        p.observe(1, 2, now - Duration::from_millis(200));
        assert!(p.mark_age_warning());
        p.observe(1, 2, now);
        assert!(p.age_warning() && !p.stale() && !p.mark_age_warning());
        p.observe(1, 3, now);
        assert!(!p.age_warning());
        p.observe(1, 3, now - Duration::from_millis(200));
        assert!(p.mark_age_warning());
        p.observe(1, 3, now - Duration::from_secs(1));
        assert!(p.mark_expired() && !p.age_warning() && p.stale());
    }
    #[test]
    fn repeated_publications_cannot_keep_the_edit_window_alive() {
        let mut p = Progress::default();
        let now = Instant::now();
        p.observe(42, 3, now.checked_sub(Duration::from_secs(1)).unwrap());
        p.observe(42, 3, now);
        assert!(p.stale());
        assert!(p.mark_expired());
        assert!(!p.mark_expired());
        p.observe(43, 1, Instant::now());
        assert!(p.stale());
        assert!(!p.mark_expired());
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
        assert!(p.stale());
        p.observe(10, 44, now);
        assert!(!p.stale());
        assert!(!p.observe(10, 41, now));
        assert!(p.stale());
        p.observe(10, 44, now);
        assert!(p.stale());
        assert!(p.diagnostic().contains("backwards"));
        p.observe(10, 45, now);
        assert!(p.stale());
        p.observe(10, 46, now);
        assert!(!p.stale());
        p.failed("broken picture link");
        p.observe(10, 46, now);
        p.observe(10, 47, now);
        assert!(p.stale());
        assert_eq!(p.diagnostic(), "broken picture link");
        p.observe(10, 48, now);
        assert!(!p.stale());
        assert!(p.fault.is_none());
    }
    #[test]
    fn damaged_jpeg_only_blanks_the_affected_live_bus() {
        let mut good = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut good)
            .encode(
                &vec![0; PROXY_WIDTH * PROXY_HEIGHT * 3],
                PROXY_WIDTH as u32,
                PROXY_HEIGHT as u32,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        for bad in 0..2 {
            let mut images = [good.clone(), good.clone()];
            images[bad].truncate(12);
            let packet = || Packet {
                report: include_bytes!("../monitor-example.json").to_vec(),
                images: images.clone(),
            };
            assert!(pictures(packet()).is_err());
            let s = live_pictures(packet()).unwrap();
            let buses = [
                s.programme_output.as_ref().unwrap(),
                s.preview_output.as_ref().unwrap(),
            ];
            assert!(buses[bad].proxy_missing && buses[bad].proxy_error.is_some());
            assert!(buses[bad].proxy.is_none());
            assert!(buses[1 - bad].proxy.is_some() && !buses[1 - bad].proxy_missing);
            assert!(s.matched_source_tick().is_none());
        }
        assert!(
            live_pictures(Packet {
                report: vec![],
                images: [good.clone(), good]
            })
            .is_err()
        );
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
