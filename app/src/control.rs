//! Bounded local control of the programme and preview buses.
use anyhow::{Result, ensure};
use replay_app::schedule::{Bus, Clip, Schedule, Speed};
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
pub const SOURCE_B: &str = "508e5b21-824c-4eda-9601-84be40958302";
pub const CAMERA_B: &str = "3cb163ce-1bf7-4de4-9f72-43ab915da620";
pub const PREVIEW: &str = "11bfdf58-df14-41b3-b5ae-568e187186b9";
pub const B_MARK: u64 = 1 << 63;
const MAX: usize = 256;

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Status {
    pub cameras: usize,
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
    Play(Bus, usize, Clip),
    Roll(Bus, u64, u64),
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
        Some("roll") => {
            let bus = match parts.next() {
                Some("programme") => Bus::Programme,
                Some("preview") => Bus::Preview,
                _ => return Err("unknown output"),
            };
            let mut tick = || {
                parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("expected tick")
            };
            Command::Roll(bus, tick()?, tick()?)
        }
        Some(op @ ("play" | "preview")) => {
            let bus = if op == "play" {
                Bus::Programme
            } else {
                Bus::Preview
            };
            let camera = match parts.next() {
                Some(SOURCE) => 0,
                Some(SOURCE_B) => 1,
                _ => return Err("unknown source"),
            };
            let mut number = || {
                parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or("expected tick")
            };
            Command::Play(
                bus,
                camera,
                Clip {
                    start: number()?,
                    end: number()?,
                    at: number()?,
                    speed: match parts.next() {
                        None => Speed::Normal,
                        Some("--half") => Speed::Half,
                        Some(_) => return Err("unsupported playback speed"),
                    },
                },
            )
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
    schedules: &mut [Schedule],
    status: &Status,
    mut booked: impl FnMut(Bus, usize, Clip),
    mut rolled: impl FnMut(Bus, u64, u64),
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
            Command::Roll(bus, old, new) => {
                Schedule::roll(schedules, bus, old, new)?;
                rolled(bus, old, new);
                Ok("accepted")
            }
            Command::Play(bus, camera, clip) => {
                if schedules.len() <= camera || bus as usize >= schedules.len() {
                    return Err("requires --dual");
                }
                if schedules.iter().any(|s| s.conflicts(bus, clip)) {
                    return Err("output overlap");
                }
                schedules[camera].book_on(bus, clip)?;
                booked(bus, camera, clip);
                Ok("accepted")
            }
            Command::Status => {
                let mut out = Cursor::new(&mut response[..]);
                serde_json::to_writer(&mut out, status).expect("fixed size status");
                let len = usize::try_from(out.position()).expect("bounded response");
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
            Ok(Command::Play(
                Bus::Programme,
                0,
                Clip {
                    start: 12,
                    end: 40,
                    at: 300,
                    speed: Speed::Normal,
                }
            ))
        );
        assert!(matches!(
            parse(format!("{valid} --half").as_bytes()),
            Ok(Command::Play(
                Bus::Programme,
                0,
                Clip {
                    speed: Speed::Half,
                    ..
                }
            ))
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
