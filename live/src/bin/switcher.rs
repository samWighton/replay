use anyhow::{Context, Result, ensure};
use replay_live::storage::{Encoded, RollingStore};
use replay_live::*;
use replay_media::switch::*;
use std::{
    collections::VecDeque,
    io::{BufReader, BufWriter, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
type Pair = Arc<[Vec<u8>; 2]>;
#[derive(Default)]
struct Feed {
    timeline: Timeline,
    history: VecDeque<Pair>,
}
type Shared = Arc<(Mutex<Feed>, Condvar)>;

// Socket I/O never holds the capture lock. A new connection catches up from
// the rolling history, then receives only new frames and the current cut list.
fn push(socket: TcpStream, shared: Shared) -> Result<()> {
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut out = BufWriter::new(socket);
    let mut next = 0;
    loop {
        let (timeline, pairs) = {
            let feed = shared.0.lock().unwrap();
            let feed = shared
                .1
                .wait_while(feed, |s| s.history.is_empty() || s.timeline.live < next)
                .unwrap();
            let count = (feed.timeline.live + 1 - next).min(feed.history.len() as u64) as usize;
            let pairs = feed
                .history
                .range(feed.history.len() - count..)
                .cloned()
                .collect::<Vec<_>>();
            (feed.timeline.clone(), pairs)
        };
        next = timeline.live + 1;
        send_message(
            &mut out,
            &Update {
                timeline,
                pairs: pairs.len(),
            },
        )?;
        for pair in pairs {
            for jpeg in pair.iter() {
                write_block(&mut out, jpeg)?;
            }
        }
        out.flush()?;
    }
}

fn serve(shared: Shared) -> Result<mpsc::Receiver<Edit>> {
    let listener = TcpListener::bind(ADDRESS)?;
    let (tx, rx) = mpsc::sync_channel(64);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(writer) = stream.try_clone() else {
                continue;
            };
            let feed = shared.clone();
            thread::spawn(move || {
                let _ = push(writer, feed);
            });
            let mut input = BufReader::new(stream);
            while let Ok(edit) = receive_message(&mut input) {
                if tx.send(edit).is_err() {
                    return;
                }
            }
            let _ = input.into_inner().shutdown(std::net::Shutdown::Both);
        }
    });
    Ok(rx)
}

// Two opposing views of the same court. Each v210 group is six pixels wide.
fn court(cam: Camera) -> Vec<u8> {
    let mut pixels = vec![0; BYTES];
    for (i, p) in pixels.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let (x, y) = ((i % 320) as i32 * 6, (i / 320) as i32);
        let (dx, dy) = ((x - 960).abs(), (y - 540).abs());
        let stripe = if (x / 120) % 2 == 0 { 0 } else { 34 };
        let field = if dx > 900 || dy > 480 {
            180
        } else {
            // Fine turf detail survives in the lossless archive, while the
            // downscaled JPEG mostly preserves the broad mowing stripes.
            325 + stripe + ((x * 13 + y * 3) % 47) as u32
        };
        let line = dx < 6
            || (dx - 900).abs() < 6
            || (dy - 480).abs() < 5
            || ((dx * dx + dy * dy) - 200 * 200).abs() < 1900
            || (dx > 895 && dy < 120)
            || ((dx - 900).pow(2) + dy * dy - 250 * 250).abs() < 2200;
        let colour = if line && dx <= 906 && dy <= 485 {
            group(790, 512, 512)
        } else if cam == Camera::A {
            group(field, 625, 365)
        } else {
            group(field + 56, 325, 710)
        };
        *p = colour;
    }
    pixels
}

fn draw(frame: &mut [u8], cam: Camera, n: u64) {
    let bounce = |v: u64, span: u64| (v % (2 * span)).abs_diff(span) as i32 + 120;
    let (mut x, mut y) = (bounce(n * 13, 1680), bounce(n * 9, 840));
    if cam == Camera::B {
        (x, y) = (1920 - x, 1080 - y)
    }
    for (offset, r, light) in [(10, 59, 125), (0, 56, 938)] {
        for dy in -r..=r {
            let dx = i32::isqrt(r * r - dy * dy);
            for col in (x + offset - dx) / 6..=(x + offset + dx) / 6 {
                let pos = (((y + dy + offset) * 320 + col) * 16) as usize;
                frame[pos..pos + 16].copy_from_slice(&group(light, 512, 512));
            }
        }
    }
}

// Each camera compresses independently. Only the storage engine writes files.
fn capture(cam: Camera, rx: mpsc::Receiver<u64>, tx: mpsc::SyncSender<Encoded>) -> Result<()> {
    let background = court(cam);
    let mut frame = background.clone();
    for n in rx {
        frame.copy_from_slice(&background);
        draw(&mut frame, cam, n);
        tx.send(Encoded {
            archive: zstd::bulk::compress(&frame, 1)?,
            proxy: proxy(&frame)?,
        })?;
    }
    Ok(())
}

struct Track {
    trigger: mpsc::SyncSender<u64>,
    result: mpsc::Receiver<Encoded>,
    worker: thread::JoinHandle<Result<()>>,
}
impl Track {
    fn new(cam: Camera) -> Self {
        let (trigger, rx) = mpsc::sync_channel(1);
        let (tx, result) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let result = capture(cam, rx, tx);
            if let Err(e) = &result {
                eprintln!("Camera {cam:?}: {e}")
            }
            result
        });
        Self {
            trigger,
            result,
            worker,
        }
    }
}

fn main() -> Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .context("usage: switcher STORAGE_ROOT")?,
    );
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let feed = Shared::default();
    let edits = serve(feed.clone())?;
    let mut flow = Flow::open(PROGRAM, true)?;
    let mut store = RollingStore::open(&root)?;
    let tracks = CAMERAS.map(Track::new);
    let mut timeline = Timeline::default();
    let mut output = group(64, 512, 512).repeat(BYTES / 16);
    let mut decoder = zstd::bulk::Decompressor::new()?;
    let mut clock = Instant::now();
    let epoch = Flow::now();
    eprintln!(
        "Switcher on {ADDRESS} • temporary rolling store in {} • Ctrl+C to stop and clean up",
        root.display()
    );
    for n in 0.. {
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        for t in &tracks {
            t.trigger.send(n)?
        }
        timeline.advance(n, edits.try_iter());
        if let Some(source) = timeline.output() {
            // Advance both cursors so a last-moment switch needs no seek.
            let archives = store.archives(source)?;
            let bytes = &archives[timeline.program.unwrap() as usize];
            ensure!(
                decoder.decompress_to_buffer(bytes, &mut output[..])? == BYTES,
                "short archive frame"
            );
        }
        flow.publish(epoch + n, &output)?;
        let encoded = [tracks[0].result.recv()?, tracks[1].result.recv()?];
        store.append(n, &encoded)?;
        let pair = Arc::new(encoded.map(|f| f.proxy));
        {
            let mut state = feed.0.lock().unwrap();
            state.timeline.clone_from(&timeline);
            state.history.push_back(pair);
            if state.history.len() > DELAY as usize + 1 {
                state.history.pop_front();
            }
        }
        feed.1.notify_all();
        pace(&mut clock);
    }
    for t in tracks {
        drop(t.trigger);
        t.worker.join().expect("camera thread")?;
    }
    Ok(())
}
