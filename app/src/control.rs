//! Bounded, local command interface for the single-input experiment.
use anyhow::{Result, ensure};
use replay_engine::schedule::{Clip, Schedule, Speed};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Cursor},
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    },
    path::Path,
    time::Duration,
};

pub const SOURCE: &str = "ed180445-195c-4205-a442-f69c93ab277e";
pub const CAMERA: &str = "2ffe612f-e339-41a8-92cd-734eac0bca45";
pub const PROGRAM: &str = "d9589b79-25b9-4182-8f15-48c090c687b4";
const MAX: usize = 256;

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Status {
    pub epoch: u64,
    pub next: u64,
    pub stored: usize,
    pub evicted: u64,
    pub misses: u64,
    pub capture_gaps: u64,
    pub late_outputs: u64,
    pub dropped: u64,
}
#[derive(Debug, PartialEq)]
enum Command {
    Status,
    Play(Clip),
    Stop,
}

fn parse(bytes: &[u8]) -> Result<Command, &'static str> {
    if bytes.len() > MAX {
        return Err("command too large");
    }
    let mut parts = std::str::from_utf8(bytes)
        .map_err(|_| "invalid UTF-8")?
        .split_ascii_whitespace();
    let cmd = match parts.next() {
        Some("status") => Command::Status,
        Some("stop") => Command::Stop,
        Some("play") => {
            if parts.next() != Some(SOURCE) {
                return Err("unknown source");
            }
            let mut number = || {
                parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or("expected tick")
            };
            Command::Play(Clip {
                start: number()?,
                end: number()?,
                at: number()?,
                speed: match parts.next() {
                    None => Speed::Normal,
                    Some("--half") => Speed::Half,
                    Some(_) => return Err("unsupported playback speed"),
                },
            })
        }
        _ => return Err("unknown command"),
    };
    if parts.next().is_some() {
        return Err("trailing data");
    }
    Ok(cmd)
}
pub fn listen(session: &Path) -> Result<UnixDatagram> {
    let socket = UnixDatagram::bind(session.join("control"))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub fn service(
    socket: &UnixDatagram,
    schedule: &mut Schedule,
    status: &Status,
    mut booked: impl FnMut(Clip),
) -> Result<bool> {
    let mut packet = [0; MAX + 1];
    for _ in 0..4 {
        let (n, addr) = match socket.recv_from(&mut packet) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            other => other?,
        };
        if !addr
            .as_abstract_name()
            .is_some_and(|s| s.starts_with(b"replay-"))
        {
            continue;
        }
        let mut response = [0; 512];
        let mut stop = false;
        let result = parse(&packet[..n]).and_then(|cmd| match cmd {
            Command::Play(clip) => {
                schedule.book(clip)?;
                booked(clip);
                Ok("accepted")
            }
            Command::Status => {
                let mut out = Cursor::new(&mut response[..]);
                serde_json::to_writer(&mut out, status).expect("fixed size status");
                let len = out.position() as usize;
                Ok(std::str::from_utf8(&response[..len]).expect("JSON is UTF-8"))
            }
            Command::Stop => {
                stop = true;
                Ok("stopping")
            }
        });
        // A departed command client must not interrupt playout.
        let _ = socket.send_to_addr(result.unwrap_or_else(|msg| msg).as_bytes(), &addr);
        if stop {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn send(session: &Path, command: &str) -> Result<String> {
    ensure!(command.len() <= MAX, "command too large");
    let name = format!("replay-{}", std::process::id());
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    socket.connect(session.join("control"))?;
    socket.send(command.as_bytes())?;
    let mut response = [0; 512];
    let n = socket.recv(&mut response)?;
    Ok(std::str::from_utf8(&response[..n])?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hostile_commands() {
        let valid = format!("play {SOURCE} 12 40 300");
        assert_eq!(
            parse(valid.as_bytes()),
            Ok(Command::Play(Clip {
                start: 12,
                end: 40,
                at: 300,
                speed: Speed::Normal,
            }))
        );
        assert!(matches!(
            parse(format!("{valid} --half").as_bytes()),
            Ok(Command::Play(Clip {
                speed: Speed::Half,
                ..
            }))
        ));
        for suffix in [" extra", "\0", "\nstop", "0000000000000000000000000"] {
            assert!(parse(format!("{valid}{suffix}").as_bytes()).is_err());
        }
        for b in 0..=255 {
            let mut data = valid.as_bytes().to_vec();
            for i in 0..data.len() {
                let old = std::mem::replace(&mut data[i], b);
                let _ = parse(&data);
                data[i] = old;
            }
        }
        assert!(parse(&[b' '; MAX + 1]).is_err());
        assert!(parse(b"stop\xff").is_err());
    }
}
