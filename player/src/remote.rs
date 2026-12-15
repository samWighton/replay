use crate::cache::Source;
use anyhow::{Context, Result, ensure};
use replay_media::{Recording, session::*};
use std::{
    sync::{Arc, Mutex, mpsc::*},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct View {
    pub status: Option<Status>,
    pub frames: u32,
    pub complete: bool,
    pub problem: Option<String>,
}
pub struct Remote {
    commands: Sender<Action>,
    view: Arc<Mutex<View>>,
}
impl Remote {
    pub fn open() -> Result<(Recording, Source, Self)> {
        let id = recording()?;
        let mut store = Store::new("proxy")?;
        let m = store.manifest()?.context("no proxy manifest yet")?;
        ensure!(
            m.frames > 0 && m.codec == "jpeg" && (m.width, m.height, m.fps) == (WIDTH, HEIGHT, FPS),
            "unsupported proxy"
        );
        let rec = Recording {
            video: id.clone().into(),
            format: m.codec,
            width: WIDTH,
            height: HEIGHT,
            fps: FPS,
            frames: m.frames,
            events: vec![],
        };
        let (commands, rx) = channel();
        let view = Arc::new(Mutex::new(View {
            frames: m.frames,
            complete: m.complete,
            ..Default::default()
        }));
        let state = view.clone();
        thread::spawn(move || {
            let mut controller = None;
            let mut poll = Instant::now();
            let mut complete = m.complete;
            loop {
                let action = match rx.recv_timeout(Duration::from_millis(60)) {
                    Ok(a) => a,
                    Err(RecvTimeoutError::Timeout) => Action::Status,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if !complete && poll.elapsed() >= Duration::from_millis(150) {
                    poll = Instant::now();
                    match store.manifest() {
                        Ok(Some(next)) if next.epoch == m.epoch => {
                            let mut v = state.lock().unwrap();
                            v.frames = next.frames;
                            v.complete = next.complete;
                            v.problem = None;
                            complete = next.complete;
                        }
                        _ => {
                            state.lock().unwrap().problem =
                                Some("Proxy timeline unavailable".into())
                        }
                    }
                }
                if controller.is_none() {
                    controller = Controller::connect(&control(), id.clone()).ok();
                }
                let result = controller.as_mut().and_then(|c| c.send(action).ok());
                if result.is_none() {
                    controller = None
                }
                state.lock().unwrap().status = result;
            }
        });
        Ok((
            rec,
            Source::Proxy(Box::new(Store::new("proxy")?)),
            Self { commands, view },
        ))
    }
    pub fn snapshot(&self) -> View {
        self.view.lock().unwrap().clone()
    }
    pub fn control(&self, label: &str, shown: Option<u32>, take: Option<u64>) {
        if self.snapshot().status.is_none() {
            return;
        }
        let action = match label {
            "Cue" => match shown {
                Some(n) => Action::Cue(n),
                None => return,
            },
            "Take" => match take {
                Some(g) => Action::Take(g),
                None => return,
            },
            "Hold" => Action::Hold,
            "Roll" => Action::Resume,
            "Half" => Action::Half,
            _ => return,
        };
        let _ = self.commands.send(action);
    }
}
