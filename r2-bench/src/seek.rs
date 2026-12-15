use super::{Client, ms};
use anyhow::{Context, Result, ensure};
use curl::easy::{Easy, HttpVersion, List};
use rand::{RngCore, SeedableRng, rngs::StdRng, seq::SliceRandom};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::{Duration, Instant},
};

// Same dense 10-bit Cb/Y0/Cr/Y1 layout as replay-media. Every frame has
// a different packed pixel pair, so an off-by-one seek is observable.
const FRAME_BYTES: usize = 640 * 360 / 2 * 5;
const FRAMES: usize = 192;
const WINDOW: usize = 50;
const PREROLL: usize = 5;
const TICK: Duration = Duration::from_millis(40);
const LAYOUTS: [usize; 2] = [8, 64];

fn pixel(frame: usize) -> [u8; 5] {
    let y = (64 + frame) as u64;
    let word = 512 | (y << 10) | (512 << 20) | (y << 30);
    word.to_le_bytes()[..5].try_into().unwrap()
}

fn key(prefix: &str, layout: usize, index: usize) -> String {
    format!("{prefix}/{layout}/{index}.raw")
}

struct Reader {
    http: Easy,
    base: String,
    id: String,
    secret: String,
}

impl Reader {
    fn new(client: &Client, account: &str) -> Result<Self> {
        let mut http = Easy::new();
        http.url("https://api.cloudflare.com/client/v4/user/tokens/verify")?;
        http.timeout(Duration::from_secs(20))?;
        let mut headers = List::new();
        headers.append(&format!("Authorization: Bearer {}", client.token))?;
        http.http_headers(headers)?;
        let mut body = Vec::new();
        {
            let mut tr = http.transfer();
            tr.write_function(|part| {
                body.extend_from_slice(part);
                Ok(part.len())
            })?;
            tr.perform()?;
        }
        ensure!(http.response_code()? == 200, "cannot verify R2 user token");
        let auth: Value = serde_json::from_slice(&body)?;
        Ok(Self {
            http: Easy::new(),
            base: format!(
                "https://{account}.r2.cloudflarestorage.com/{}",
                client.bucket
            ),
            id: auth["result"]["id"]
                .as_str()
                .context("missing token ID")?
                .to_owned(),
            secret: format!("{:x}", Sha256::digest(client.token.as_bytes())),
        })
    }

    fn window(
        &mut self,
        prefix: &str,
        layout: usize,
        target: usize,
        ranged: bool,
        tx: Sender<Frame>,
    ) -> Result<(usize, usize)> {
        let stop = target + WINDOW;
        let mut transferred = 0;
        let mut requests = 0;
        for index in target / layout..=(stop - 1) / layout {
            let obj_start = index * layout;
            let first = target.max(obj_start);
            let last_excl = stop.min(obj_start + layout);
            let start_byte = (first - obj_start) * FRAME_BYTES;
            let end_byte = (last_excl - obj_start) * FRAME_BYTES;
            let size = layout * FRAME_BYTES;
            let http = &mut self.http;
            http.reset();
            http.url(&format!("{}/{}", self.base, key(prefix, layout, index)))?;
            http.http_version(HttpVersion::V11)?;
            http.aws_sigv4("aws:amz:auto:s3")?;
            http.username(&self.id)?;
            http.password(&self.secret)?;
            http.timeout(Duration::from_secs(90))?;
            let mut headers = List::new();
            headers.append("x-amz-content-sha256: UNSIGNED-PAYLOAD")?;
            http.http_headers(headers)?;
            if ranged {
                http.range(&format!("{start_byte}-{}", end_byte - 1))?;
            }
            let mut pos = if ranged { start_byte } else { 0 };
            let expected_range = format!("bytes {start_byte}-{}/{size}", end_byte - 1);
            let mut valid_range = false;
            let mut frame = Vec::with_capacity(FRAME_BYTES);
            {
                let mut tr = http.transfer();
                tr.header_function(|line| {
                    if let Some((name, value)) = std::str::from_utf8(line)
                        .ok()
                        .and_then(|s| s.split_once(':'))
                        && name.eq_ignore_ascii_case("content-range")
                    {
                        valid_range = value.trim() == expected_range;
                    }
                    true
                })?;
                tr.write_function(|part| {
                    let next = pos + part.len();
                    let left = pos.max(start_byte);
                    let right = next.min(end_byte);
                    if left < right {
                        let mut bytes = &part[left - pos..right - pos];
                        while !bytes.is_empty() {
                            let n = bytes.len().min(FRAME_BYTES - frame.len());
                            frame.extend_from_slice(&bytes[..n]);
                            bytes = &bytes[n..];
                            if frame.len() == FRAME_BYTES {
                                let data =
                                    std::mem::replace(&mut frame, Vec::with_capacity(FRAME_BYTES));
                                if tx
                                    .send(Frame {
                                        data,
                                        ready: Instant::now(),
                                    })
                                    .is_err()
                                {
                                    return Ok(0);
                                }
                            }
                        }
                    }
                    pos = next;
                    transferred += part.len();
                    Ok(part.len())
                })?;
                tr.perform()?;
            }
            let status = http.response_code()?;
            if ranged {
                ensure!(
                    status == 206 && valid_range && pos == end_byte,
                    "invalid range response: HTTP {status}, expected {expected_range}"
                );
            } else {
                ensure!(
                    status == 200 && pos == size,
                    "invalid whole response: HTTP {status}, {pos}/{size} bytes"
                );
            }
            requests += 1;
        }
        Ok((transferred, requests))
    }
}

struct Frame {
    data: Vec<u8>,
    ready: Instant,
}

// Headless output: consume real, complete raw frames at 25 fps. Use the
// arrival clock to distinguish network starvation from OS wake-up jitter.
fn playout(rx: Receiver<Frame>, target: usize, start: Instant) -> Result<Value> {
    let mut preroll = Vec::new();
    for _ in 0..PREROLL {
        preroll.push(rx.recv()?);
    }
    let first_ready = preroll[0].ready;
    let mut frames = preroll.into_iter().chain(rx);
    let mut deadline = Instant::now();
    let mut released = None;
    let mut stalls = 0;
    let mut stalled = Duration::ZERO;
    for number in target..target + WINDOW {
        let frame = frames.next().context("missing playout frame")?;
        let expected = pixel(number);
        ensure!(
            frame.data.starts_with(&expected) && frame.data.ends_with(&expected),
            "wrong frame at {number}"
        );
        if frame.ready > deadline {
            stalls += 1;
            stalled += frame.ready - deadline;
            deadline = frame.ready;
        }
        if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }
        if released.is_none() {
            let now = Instant::now();
            released = Some(now);
            deadline = now;
        }
        deadline += TICK;
    }
    Ok(
        json!({"first_frame_ms": ms(first_ready, start), "playout_ms": ms(released.unwrap(), start),
              "late_frames": stalls, "stall_ms": stalled.as_secs_f64()*1000.0}),
    )
}

pub(super) fn run(client: &mut Client, account: &str, trials: usize) -> Result<()> {
    let mut reader = Reader::new(client, account)?;
    let prefix = format!("r2-bench/seek-{:016x}", rand::thread_rng().next_u64());
    eprintln!("Seek fixture: {prefix}/");
    let mut keys = Vec::new();
    let result = (|| -> Result<()> {
        for layout in LAYOUTS {
            for index in 0..FRAMES / layout {
                let mut body = Vec::with_capacity(layout * FRAME_BYTES);
                for frame in index * layout..(index + 1) * layout {
                    body.extend_from_slice(&pixel(frame).repeat(FRAME_BYTES / 5));
                }
                keys.push(key(&prefix, layout, index));
                let put = client.object("PUT", keys.last().unwrap(), &body)?;
                ensure!(
                    put.status == 200 && put.sent.bytes == body.len(),
                    "fixture PUT: HTTP {}",
                    put.status
                );
            }
        }
        let mut rng = StdRng::seed_from_u64(2110);
        let mut targets: Vec<_> = (0..=FRAMES - WINDOW).collect();
        targets.shuffle(&mut rng);
        let mut out = std::io::stdout().lock();
        for (trial, &target) in targets.iter().take(trials).enumerate() {
            let mut layouts = LAYOUTS;
            layouts.shuffle(&mut rng);
            for layout in layouts {
                let range_first = trial % 2 == 1;
                for ranged in [range_first, !range_first] {
                    let (tx, rx) = channel();
                    let start = Instant::now();
                    let sink = thread::spawn(move || playout(rx, target, start));
                    let read = reader.window(&prefix, layout, target, ranged, tx);
                    let played = sink
                        .join()
                        .map_err(|_| anyhow::anyhow!("playout thread failed"))?;
                    let (bytes, requests) = read?;
                    let mut row = played?;
                    row["trial"] = json!(trial + 1);
                    row["target_frame"] = json!(target);
                    row["frames_per_object"] = json!(layout);
                    row["strategy"] = json!(if ranged { "range" } else { "whole" });
                    row["bytes"] = json!(bytes);
                    row["requests"] = json!(requests);
                    writeln!(out, "{row}")?;
                    out.flush()?;
                }
            }
        }
        Ok(())
    })();
    let mut cleaned = true;
    for key in keys {
        if !matches!(client.object("DELETE", &key, &[]), Ok(r) if matches!(r.status, 200|204|404)) {
            eprintln!("Could not clean up {key}");
            cleaned = false;
        }
    }
    result?;
    ensure!(cleaned, "fixture cleanup incomplete: {prefix}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Header, Response, Server};

    #[test]
    fn range_seek_at_object_boundary_delivers_requested_frames_in_order() -> Result<()> {
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut reader = Reader {
            http: Easy::new(),
            base: format!("http://{}", server.server_addr()),
            id: "test".into(),
            secret: "test".into(),
        };
        let worker = thread::spawn(move || {
            for (object, first, end) in [(0, 63, 64), (1, 0, 49)] {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.url(), format!("/fixture/64/{object}.raw"));
                let range = format!("{}-{}", first * FRAME_BYTES, end * FRAME_BYTES - 1);
                let header = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("range"))
                    .unwrap();
                assert_eq!(header.value.as_str(), format!("bytes={range}"));
                let mut bytes = Vec::new();
                for n in first..end {
                    bytes.extend(pixel(object * 64 + n).repeat(FRAME_BYTES / 5));
                }
                let content_range = format!("bytes {range}/{}", 64 * FRAME_BYTES);
                let response = Response::from_data(bytes)
                    .with_status_code(206)
                    .with_header(Header::from_bytes("Content-Range", content_range).unwrap());
                req.respond(response).unwrap();
            }
        });
        let (tx, rx) = channel();
        assert_eq!(
            reader.window("fixture", 64, 63, true, tx)?,
            (WINDOW * FRAME_BYTES, 2)
        );
        worker.join().unwrap();
        for n in 63..63 + WINDOW {
            let frame = rx.recv()?;
            assert_eq!(frame.data.len(), FRAME_BYTES);
            assert!(frame.data.starts_with(&pixel(n)) && frame.data.ends_with(&pixel(n)));
        }
        assert!(rx.recv().is_err());
        Ok(())
    }
}
