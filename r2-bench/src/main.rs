use anyhow::{Context, Result, ensure};
use clap::Parser;
use curl::easy::{Easy, HttpVersion, InfoType, List};
use rand::{RngCore, seq::SliceRandom};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const SIZES_MB: &[usize] = &[1, 4, 16, 64, 256];
mod seek;

#[derive(Parser)]
#[command(about = "Measure single-stream R2 replay latency. Samples are JSON Lines on stdout.")]
struct Args {
    /// Cloudflare account ID, or set CLOUDFLARE_ACCOUNT_ID.
    #[arg(long)]
    account_id: Option<String>,
    #[arg(long, default_value = "replay-mxl-bench-oc")]
    bucket: String,
    /// Skip bucket lookup and creation; object requests still use the REST API.
    #[arg(long)]
    existing_bucket: bool,
    /// Distinct objects per size; each gets one immediate and one shuffled GET.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
    rounds: u32,
    /// Benchmark paired cold frame seeks instead of PUT/readback latency.
    #[arg(long)]
    seek: bool,
    /// Distinct paired seek targets per object layout.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=143))]
    trials: u32,
}

struct Client {
    http: Easy,
    buckets_url: String,
    bucket: String,
    token: String,
}

#[derive(Default)]
struct BodyTimes {
    first: Option<Instant>,
    last: Option<Instant>,
    bytes: usize,
}

impl BodyTimes {
    fn observe(&mut self, len: usize) {
        if len > 0 {
            let now = Instant::now();
            self.first.get_or_insert(now);
            self.last = Some(now);
            self.bytes += len;
        }
    }
}

struct Transfer {
    status: u32,
    start: Instant,
    done: Instant,
    sent: BodyTimes,
    received: BodyTimes,
    new_connections: u64,
    response_prefix: Vec<u8>,
}

impl Client {
    fn object(&mut self, method: &str, key: &str, payload: &[u8]) -> Result<Transfer> {
        self.request(method, &format!("/{}/objects/{key}", self.bucket), payload)
    }

    fn request(&mut self, method: &str, path: &str, mut payload: &[u8]) -> Result<Transfer> {
        let http = &mut self.http;
        http.reset(); // Preserve the connection pool across PUTs and GETs.
        http.url(&format!("{}{path}", self.buckets_url))?;
        http.http_version(HttpVersion::V11)?;
        http.connect_timeout(Duration::from_secs(20))?;
        http.low_speed_limit(1)?;
        http.low_speed_time(Duration::from_secs(90))?;
        let mut headers = List::new();
        headers.append(&format!("Authorization: Bearer {}", self.token))?;
        headers.append(if method == "POST" {
            "Content-Type: application/json"
        } else {
            "Content-Type: application/octet-stream"
        })?;
        headers.append("Expect:")?;
        http.http_headers(headers)?;
        match method {
            "PUT" => {
                http.upload(true)?;
                http.in_filesize(payload.len() as u64)?;
            }
            "POST" => http.post_fields_copy(payload)?,
            _ => http.custom_request(method)?,
        }
        let mut sent = BodyTimes::default();
        let mut received = BodyTimes::default();
        let mut response_prefix = Vec::new();
        http.verbose(true)?;
        let start;
        let done;
        {
            let mut tr = http.transfer();
            // Use only body send events; never log headers, credentials or payloads.
            tr.debug_function(|kind, data| {
                if matches!(kind, InfoType::DataOut) {
                    sent.observe(data.len());
                }
            })?;
            tr.read_function(|buf| Ok(payload.read(buf).expect("slice read is infallible")))?;
            tr.write_function(|data| {
                received.observe(data.len());
                let keep = data.len().min(4096 - response_prefix.len());
                response_prefix.extend_from_slice(&data[..keep]);
                Ok(data.len())
            })?;
            start = Instant::now();
            tr.perform().with_context(|| format!("{method} {path}"))?;
            done = Instant::now();
        }
        Ok(Transfer {
            status: http.response_code()?,
            start,
            done,
            sent,
            received,
            new_connections: http.num_connects()?,
            response_prefix,
        })
    }

    fn ensure_bucket(&mut self) -> Result<()> {
        let mut r = self.request("GET", &format!("/{}", self.bucket), &[])?;
        if r.status == 404 {
            let body = json!({"name": self.bucket, "locationHint": "oc"});
            r = self.request("POST", "", &serde_json::to_vec(&body)?)?;
        }
        ensure!(
            r.status == 200,
            "R2 bucket lookup/creation: HTTP {}",
            r.status
        );
        let body: Value = serde_json::from_slice(&r.response_prefix)?;
        ensure!(body["success"] == true, "R2 bucket operation unsuccessful");
        eprintln!("R2 bucket location: {}", body["result"]["location"]);
        Ok(())
    }
}

fn ms(end: Instant, start: Instant) -> f64 {
    (end - start).as_secs_f64() * 1000.0
}

struct Object {
    key: String,
    bytes: usize,
}

fn read_sample(client: &mut Client, obj: &Object, put: Option<&Transfer>) -> Result<Value> {
    let get = client.object("GET", &obj.key, &[])?;
    ensure!(
        get.status == 200 && get.received.bytes == obj.bytes,
        "GET {}: HTTP {}, received {}/{} bytes",
        obj.key,
        get.status,
        get.received.bytes,
        obj.bytes
    );
    let first = get
        .received
        .first
        .context("missing first response body byte")?;
    let last = get
        .received
        .last
        .context("missing last response body byte")?;
    let mut row = json!({
        "phase": if put.is_some() { "immediate" } else { "random" },
        "key": obj.key, "bytes": obj.bytes,
        "get_first_ms": ms(first, get.start), "get_last_ms": ms(last, get.start),
        "get_new_connections": get.new_connections,
    });
    if let Some(put) = put {
        let start = put.sent.first.context("missing first outgoing body byte")?;
        let end = put.sent.last.context("missing last outgoing body byte")?;
        let upload_ms = ms(end, start);
        ensure!(
            upload_ms > 0.0,
            "upload too short to time across send callbacks"
        );
        row["upload_mbps"] = json!(obj.bytes as f64 * 8.0 / (upload_ms * 1000.0));
        row["upload_ms"] = json!(upload_ms);
        row["confirm_ms"] = json!(ms(put.done, end));
        row["put_total_ms"] = json!(ms(put.done, put.start));
        row["write_to_first_ms"] = json!(ms(first, start));
        row["write_to_last_ms"] = json!(ms(last, start));
        row["put_new_connections"] = json!(put.new_connections);
    }
    Ok(row)
}

fn benchmark(
    client: &mut Client,
    rounds: u32,
    sizes_mb: &[usize],
    out: &mut impl Write,
) -> Result<()> {
    let mut rng = rand::thread_rng();
    let prefix = format!("r2-bench/{:016x}", rng.next_u64());
    eprintln!("Run prefix: {prefix}/");
    let mut payload = vec![0; sizes_mb.iter().max().context("missing sizes")? * 1_000_000];
    rng.fill_bytes(&mut payload);
    let mut objects = Vec::new();
    let result: Result<()> = (|| {
        for round in 1..=rounds {
            let mut order = sizes_mb.to_vec();
            order.shuffle(&mut rng);
            for mb in order {
                let obj = Object {
                    key: format!("{prefix}/{round}-{mb}MB"),
                    bytes: mb * 1_000_000,
                };
                objects.push(obj); // Include ambiguous PUT outcomes in cleanup.
                let obj = objects.last().unwrap();
                let put = client.object("PUT", &obj.key, &payload[..obj.bytes])?;
                ensure!(
                    put.status == 200 && put.sent.bytes == obj.bytes,
                    "PUT {}: HTTP {}, sent {}/{} bytes",
                    obj.key,
                    put.status,
                    put.sent.bytes,
                    obj.bytes
                );
                let row = read_sample(client, obj, Some(&put))?;
                writeln!(out, "{row}")?;
                out.flush()?;
            }
        }
        objects.shuffle(&mut rng);
        for obj in &objects {
            let row = read_sample(client, obj, None)?;
            writeln!(out, "{row}")?;
            out.flush()?;
        }
        Ok(())
    })();
    let mut cleaned = true;
    for obj in objects {
        match client.object("DELETE", &obj.key, &[]) {
            Ok(r) if matches!(r.status, 200 | 204 | 404) => (),
            outcome => {
                eprintln!(
                    "Cleanup failed for {}: {:?}",
                    obj.key,
                    outcome.map(|r| r.status)
                );
                cleaned = false;
            }
        }
    }
    result?;
    ensure!(cleaned, "some benchmark objects may remain under {prefix}/");
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let account = args
        .account_id
        .or_else(|| std::env::var("CLOUDFLARE_ACCOUNT_ID").ok())
        .context("set --account-id or CLOUDFLARE_ACCOUNT_ID (R2 Overview)")?;
    ensure!(
        account.len() == 32 && account.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid Cloudflare account ID"
    );
    ensure!(
        (3..=63).contains(&args.bucket.len())
            && args
                .bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "invalid R2 bucket name"
    );
    let token = std::fs::read_to_string(".r2-api-token")
        .context("reading .r2-api-token in current directory")?;
    let token = token.trim();
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "expected one bare token in .r2-api-token"
    );
    let mut client = Client {
        http: Easy::new(),
        buckets_url: format!("https://api.cloudflare.com/client/v4/accounts/{account}/r2/buckets"),
        bucket: args.bucket.clone(),
        token: token.to_owned(),
    };
    eprintln!("Bucket: {}", args.bucket);
    if !args.existing_bucket {
        client.ensure_bucket()?;
    }
    if args.seek {
        return seek::run(&mut client, &account, args.trials as usize);
    }
    benchmark(
        &mut client,
        args.rounds,
        SIZES_MB,
        &mut std::io::stdout().lock(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::{Method, Response, Server};

    #[test]
    fn immediate_and_random_reads_measure_body_bytes() -> Result<()> {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/buckets", server.server_addr());
        let worker = std::thread::spawn(move || {
            let mut body = Vec::new();
            let mut key = String::new();
            for method in [Method::Put, Method::Get, Method::Get, Method::Delete] {
                let mut req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.method(), &method);
                assert!(req.url().starts_with("/buckets/test/objects/r2-bench/"));
                assert!(
                    req.headers()
                        .iter()
                        .any(|h| h.field.equiv("Authorization") && h.value == "Bearer fixture")
                );
                if method == Method::Put {
                    key = req.url().to_owned();
                    req.as_reader().read_to_end(&mut body).unwrap();
                    assert_eq!(body.len(), 1_000_000);
                }
                assert_eq!(req.url(), key);
                let response = if method == Method::Get {
                    Response::from_data(body.clone())
                } else {
                    Response::from_data(br#"{"success":true}"#.to_vec())
                };
                req.respond(response).unwrap();
            }
        });
        let mut client = Client {
            http: Easy::new(),
            buckets_url: url,
            bucket: "test".into(),
            token: "fixture".into(),
        };
        let mut out = Vec::new();
        benchmark(&mut client, 1, &[1], &mut out)?;
        worker.join().unwrap();
        let rows: Vec<Value> = std::str::from_utf8(&out)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["phase"], "immediate");
        assert_eq!(rows[1]["phase"], "random");
        for row in &rows {
            assert!(row["get_last_ms"].as_f64().unwrap() >= row["get_first_ms"].as_f64().unwrap());
        }
        assert!(
            rows[0]["write_to_first_ms"].as_f64().unwrap()
                >= rows[0]["upload_ms"].as_f64().unwrap() + rows[0]["confirm_ms"].as_f64().unwrap()
        );
        Ok(())
    }
}
