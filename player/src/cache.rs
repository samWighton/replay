use anyhow::{Result, ensure};
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use replay_media::Recording;
use replay_media::session::{HEIGHT, Store, WIDTH};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    os::unix::fs::FileExt,
    sync::{Arc, Condvar, Mutex},
    thread,
};

pub type Picture = Arc<RenderImage>;

// Fixed-point limited-range BT.709 -> GPUI's BGRA8 display format.
fn decode(raw: &[u8], width: u32, height: u32) -> Picture {
    let mut bgra = vec![0; width as usize * height as usize * 4];
    let (pairs, _) = raw.as_chunks::<5>();
    let (display_pairs, _) = bgra.as_chunks_mut::<8>();
    for (src, dst) in pairs.iter().zip(display_pairs) {
        let word = u32::from_le_bytes(src[..4].try_into().unwrap());
        let cb = (word & 1023) as i32 - 512;
        let cr = ((word >> 20) & 1023) as i32 - 512;
        let y0 = ((word >> 10) & 1023) as i32;
        let y1 = ((word >> 30) | u32::from(src[4]) << 2) as i32;
        let chroma = [541 * cb, -55 * cb - 136 * cr, 459 * cr];
        let (pixels, _) = dst.as_chunks_mut::<4>();
        for (pixel, y) in pixels.iter_mut().zip([y0, y1]) {
            let luma = 298 * (y - 64) + 512;
            for channel in 0..3 {
                pixel[channel] = ((luma + chroma[channel]) >> 10).clamp(0, 255) as u8;
            }
            pixel[3] = 255;
        }
    }
    let buffer = RgbaImage::from_raw(width, height, bgra).unwrap();
    Arc::new(RenderImage::new([Frame::new(buffer)]))
}

pub struct Cache {
    slots: Vec<Option<(u32, Picture)>>,
    index: HashMap<u32, usize>,
    hand: usize,
    wanted: HashSet<u32>,
    pending: std::collections::VecDeque<u32>,
    pub error: Option<String>,
    closed: bool,
}

impl Cache {
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn get(&self, frame: u32) -> Option<&Picture> {
        let slot = *self.index.get(&frame)?;
        self.slots[slot].as_ref().map(|(_, image)| image)
    }

    pub fn plan(&mut self, priority: impl IntoIterator<Item = u32>) {
        self.wanted.clear();
        self.pending.clear();
        for frame in priority {
            if self.wanted.insert(frame) && !self.index.contains_key(&frame) {
                self.pending.push_back(frame);
            }
            if self.wanted.len() == self.capacity() {
                break;
            }
        }
    }

    fn insert(&mut self, frame: u32, image: Picture) {
        if !self.wanted.contains(&frame) || self.index.contains_key(&frame) {
            return;
        }
        // At most capacity distinct frames are wanted. One of them is missing,
        // so there must be a vacant slot or one outside the new stride/window.
        loop {
            let i = self.hand;
            self.hand = (i + 1) % self.capacity();
            if self.slots[i]
                .as_ref()
                .is_some_and(|(old, _)| self.wanted.contains(old))
            {
                continue;
            }
            if let Some((old, _)) = self.slots[i].replace((frame, image)) {
                self.index.remove(&old);
            }
            self.index.insert(frame, i);
            break;
        }
    }
}

pub struct Reader {
    pub shared: Arc<(Mutex<Cache>, Condvar)>,
    worker: Option<thread::JoinHandle<()>>,
}

pub enum Source {
    File(File),
    Proxy(Box<Store>),
}
impl Source {
    fn picture(&mut self, n: u32, raw: &mut [u8], width: u32, height: u32) -> Result<Picture> {
        match self {
            Self::File(file) => {
                file.read_exact_at(raw, u64::from(n) * raw.len() as u64)?;
                Ok(decode(raw, width, height))
            }
            Self::Proxy(store) => {
                let jpeg = store.frame(n)?;
                let mut pixels =
                    image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)?
                        .into_rgba8();
                ensure!(
                    pixels.dimensions() == (WIDTH, HEIGHT),
                    "invalid proxy dimensions"
                );
                for pixel in pixels.pixels_mut() {
                    pixel.0.swap(0, 2)
                }
                Ok(Arc::new(RenderImage::new([Frame::new(pixels)])))
            }
        }
    }
}
impl Reader {
    pub fn new(rec: &Recording, mut source: Source, mib: usize) -> Result<Self> {
        let frame_bytes = rec.frame_bytes();
        let (width, height) = (rec.width, rec.height);
        let decoded = width as usize * height as usize * 4;
        // Reserve the packed read scratch, one decode in flight and up to two
        // presentations retained across a GPUI paint. The small ring stores IDs.
        let reserve = frame_bytes + 3 * decoded;
        let max_slots = if matches!(source, Source::Proxy(_)) {
            150
        } else {
            rec.frames as usize
        };
        let min_slots = max_slots.min(9);
        let min_bytes = reserve + min_slots * decoded;
        let budget = mib
            .checked_mul(1 << 20)
            .ok_or_else(|| anyhow::anyhow!("budget too large"))?;
        ensure!(
            budget >= min_bytes,
            "need at least {} MiB of frame RAM",
            min_bytes.div_ceil(1 << 20)
        );
        let slots = ((budget - reserve) / decoded).min(max_slots);
        let shared = Arc::new((
            Mutex::new(Cache {
                slots: vec![None; slots],
                hand: 0,
                index: HashMap::new(),
                wanted: HashSet::new(),
                pending: Default::default(),
                error: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let thread_state = shared.clone();
        let worker = thread::Builder::new()
            .name("replay-reader".into())
            .spawn(move || {
                let (lock, wake) = &*thread_state;
                let mut raw = vec![0; frame_bytes];
                loop {
                    let frame = {
                        let mut state = lock.lock().unwrap();
                        loop {
                            if state.closed {
                                return;
                            }
                            if let Some(frame) = state.pending.pop_front() {
                                if state.get(frame).is_none() {
                                    break frame;
                                }
                            } else {
                                state = wake.wait(state).unwrap();
                            }
                        }
                    };
                    let image = match source.picture(frame, &mut raw, width, height) {
                        Ok(image) => image,
                        Err(err) => {
                            lock.lock().unwrap().error = Some(format!("Read frame {frame}: {err}"));
                            return;
                        }
                    };
                    lock.lock().unwrap().insert(frame, image);
                }
            })?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().closed = true;
        self.shared.1.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
