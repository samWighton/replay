use anyhow::{Result, ensure};
use replay_live::*;
use replay_media::session::*;
use std::{
    collections::VecDeque,
    io::{BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::*,
    },
    thread,
    time::{Duration, Instant},
};

type Request = (Action, Sender<Status>);
fn serve(stream: TcpStream, id: &str, tx: &Sender<Request>) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(stream);
    loop {
        let (session, action): (String, Action) = receive(&mut reader)?;
        ensure!(session == id, "wrong recording");
        let (reply, rx) = channel();
        tx.send((action, reply))?;
        let response = serde_json::to_string(&rx.recv()?)?;
        writeln!(reader.get_mut(), "{response}")?;
    }
}

type Frame = (u32, Vec<u8>);
enum Message {
    Picture(Frame),
    End,
    Error(String),
}
fn fetch(mut n: u32, tx: &SyncSender<Message>, stop: &AtomicBool) -> Result<()> {
    let mut store = Store::new("archive")?;
    let mut available = 0;
    while !stop.load(Ordering::Relaxed) {
        if n >= available {
            if let Some(m) = store.manifest()? {
                ensure!(
                    (m.width, m.height, m.fps) == (1920, 1080, FPS) && m.codec == "v210-zstd",
                    "unsupported archive"
                );
                available = m.frames;
                if m.complete && n >= available {
                    tx.send(Message::End)?;
                    break;
                }
            }
            if n >= available {
                thread::sleep(TICK);
                continue;
            }
        }
        let raw = zstd::bulk::decompress(&store.frame(n)?, BYTES)?;
        ensure!(raw.len() == BYTES, "short archive frame {n}");
        tx.send(Message::Picture((n, raw)))?;
        n += 1;
    }
    Ok(())
}
struct Buffer {
    first: u32,
    frames: VecDeque<Frame>,
    input: Receiver<Message>,
    end: bool,
    error: Option<String>,
    stop: Arc<AtomicBool>,
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed)
    }
}
impl Buffer {
    fn cue(first: u32) -> Self {
        let (tx, input) = sync_channel(2);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        thread::spawn(move || {
            if let Err(e) = fetch(first, &tx, &cancel) {
                let _ = tx.send(Message::Error(e.to_string()));
            }
        });
        Self {
            first,
            frames: VecDeque::new(),
            input,
            end: false,
            error: None,
            stop,
        }
    }
    fn fill(&mut self) {
        while self.frames.len() < 10 && !self.end {
            match self.input.try_recv() {
                Ok(Message::Picture(f)) => self.frames.push_back(f),
                Ok(Message::End) => self.end = true,
                Ok(Message::Error(e)) => {
                    self.error = Some(e);
                    self.end = true
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("archive reader stopped".into());
                    self.end = true
                }
            }
        }
    }
    fn ready(&self) -> bool {
        self.error.is_none() && (self.frames.len() >= 5 || self.end && !self.frames.is_empty())
    }
}

fn main() -> Result<()> {
    let mut flow = Flow::open(PROGRAM, true)?;
    let id = recording()?;
    let mut state = Status {
        recording: id.clone(),
        ..Default::default()
    };
    let listener = TcpListener::bind(control())?;
    let (tx, requests) = channel();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Err(e) = serve(stream, &id, &tx) {
                eprintln!("control: {e}")
            }
        }
    });
    let mut pending: Option<Buffer> = None;
    let mut active: Option<Buffer> = None;
    let mut output = vec![0; BYTES];
    // Legal black before the first take.
    for group in output.as_chunks_mut::<16>().0 {
        for (word, value) in group.as_chunks_mut::<4>().0.iter_mut().zip(
            [512u32 | 64 << 10 | 512 << 20, 64 | 512 << 10 | 64 << 20]
                .into_iter()
                .cycle(),
        ) {
            word.copy_from_slice(&value.to_le_bytes());
        }
    }
    let mut repeat = false;
    let mut clock = Instant::now();
    let mut index = Flow::now();
    std::fs::write(domain().join("program.ready"), "")?;
    loop {
        for b in pending.iter_mut().chain(active.iter_mut()) {
            b.fill()
        }
        let request = requests.try_recv().ok();
        state.error = None;
        if let Some((action, _)) = &request {
            match *action {
                Action::Cue(n) => {
                    state.generation += 1;
                    pending = Some(Buffer::cue(n));
                }
                Action::Take(g)
                    if g == state.generation && pending.as_ref().is_some_and(Buffer::ready) =>
                {
                    active = pending.take();
                    state.rolling = true;
                    state.half = false;
                    repeat = false;
                }
                Action::Take(_) => state.error = Some("cue changed or not ready".into()),
                Action::Hold => state.rolling = false,
                Action::Resume | Action::Half => {
                    state.rolling = active.is_some();
                    state.half = matches!(action, Action::Half);
                    repeat = false;
                }
                Action::Status => {}
            }
        }
        if state.rolling
            && let Some(b) = &mut active
        {
            if repeat {
                repeat = false
            } else if let Some((n, frame)) = b.frames.pop_front() {
                state.program = Some(n);
                output = frame;
                repeat = state.half;
            } else if b.end {
                state.rolling = false
            } else {
                state.stalls += 1
            }
        }
        flow.publish(index, &output)?;
        index += 1;
        if let Some((_, reply)) = request {
            state.cue = pending.as_ref().map(|b| b.first);
            state.ready = pending.as_ref().is_some_and(Buffer::ready);
            state.buffered = pending.as_ref().map_or(0, |b| b.frames.len());
            state.ahead = active.as_ref().map_or(0, |b| b.frames.len());
            for b in pending.iter().chain(active.iter()) {
                if b.error.is_some() {
                    state.error.clone_from(&b.error)
                }
            }
            if pending
                .as_ref()
                .is_some_and(|b| b.end && b.frames.is_empty() && b.error.is_none())
            {
                state.error = Some("cue outside recording".into());
            }
            let _ = reply.send(state.clone());
        }
        pace(&mut clock);
    }
}
