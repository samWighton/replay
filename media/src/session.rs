use anyhow::{Context, Result, ensure};
use curl::easy::Easy;
use serde::{Deserialize, Serialize};
use std::{env, time::Duration};

pub const WIDTH: u32 = 480;
pub const HEIGHT: u32 = 270;
pub const FPS: u32 = 50;
pub fn control() -> String {
    env::var("REPLAY_CONTROL").unwrap_or_else(|_| "127.0.0.1:9811".into())
}
pub fn recording() -> Result<String> {
    let id = env::var("REPLAY_ID").context("set REPLAY_ID")?;
    ensure!(valid(&id), "invalid recording ID");
    Ok(id)
}
pub fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Manifest {
    pub frames: u32,
    pub complete: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: String,
    pub epoch: u64,
}

/// One persistent HTTP connection per worker. Each object is one independently
/// decodable frame, so a random seek never depends on an earlier object.
pub struct Store {
    http: Easy,
    base: String,
}
impl Store {
    pub fn new(track: &str) -> Result<Self> {
        let endpoint = env::var("REPLAY_STORE").unwrap_or_else(|_| "http://127.0.0.1:9810".into());
        Ok(Self {
            http: Easy::new(),
            base: format!("{endpoint}/replay/{}/{track}", recording()?),
        })
    }
    fn request(&mut self, key: &str, data: Option<&[u8]>) -> Result<(u32, Vec<u8>)> {
        let http = &mut self.http;
        http.reset();
        http.url(&format!("{}/{key}", self.base))?;
        http.timeout(Duration::from_secs(3))?;
        let mut input = data.unwrap_or_default();
        if data.is_some() {
            http.upload(true)?;
            http.in_filesize(input.len() as u64)?;
        }
        let mut output = vec![];
        {
            let mut transfer = http.transfer();
            transfer.read_function(|buf| {
                let n = buf.len().min(input.len());
                buf[..n].copy_from_slice(&input[..n]);
                input = &input[n..];
                Ok(n)
            })?;
            transfer.write_function(|chunk| {
                if output.len() + chunk.len() > 8 * 1024 * 1024 {
                    return Ok(0);
                }
                output.extend_from_slice(chunk);
                Ok(chunk.len())
            })?;
            transfer.perform()?;
        }
        Ok((http.response_code()?, output))
    }
    pub fn put(&mut self, key: &str, data: &[u8]) -> Result<()> {
        let (code, _) = self.request(key, Some(data))?;
        ensure!((200..300).contains(&code), "PUT {key}: {code}");
        Ok(())
    }
    pub fn frame(&mut self, n: u32) -> Result<Vec<u8>> {
        let (code, body) = self.request(&n.to_string(), None)?;
        ensure!(code == 200, "GET frame {n}: {code}");
        Ok(body)
    }
    pub fn manifest(&mut self) -> Result<Option<Manifest>> {
        let (code, body) = self.request("manifest", None)?;
        if code == 404 {
            return Ok(None);
        }
        ensure!(code == 200, "GET manifest: {code}");
        Ok(Some(serde_json::from_slice(&body)?))
    }
}
