pub mod session;
pub mod switch;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, Write},
    path::{Path, PathBuf},
};

// Each little-endian 40-bit word holds Cb, Y0, Cr, Y1 from low to high.
pub const FORMAT: &str = "cb-y0-cr-y1-10le-dense/bt709-limited/v1";

#[derive(Serialize, Deserialize)]
pub struct Event {
    pub frame: u32,
    pub kind: String,
}

#[derive(Serialize, Deserialize)]
pub struct Recording {
    pub video: PathBuf,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
    pub events: Vec<Event>,
}

impl Recording {
    pub fn frame_bytes(&self) -> usize {
        self.width as usize / 2 * self.height as usize * 5
    }

    pub fn open(path: &Path) -> Result<(Self, File)> {
        let rec: Self = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        ensure!(rec.format == FORMAT, "unsupported pixel format");
        ensure!(
            rec.width > 0
                && rec.width <= 8192
                && rec.width.is_multiple_of(2)
                && (1..=8192).contains(&rec.height),
            "invalid dimensions"
        );
        ensure!(
            (1..=240).contains(&rec.fps) && rec.frames > 0,
            "invalid timebase or duration"
        );
        ensure!(
            rec.events.iter().all(|e| e.frame < rec.frames),
            "event outside recording"
        );
        ensure!(
            rec.video.file_name() == Some(rec.video.as_os_str()),
            "expected a sibling video filename"
        );
        let file = File::open(path.with_file_name(&rec.video))?;
        ensure!(
            file.metadata()?.len() == rec.frame_bytes() as u64 * u64::from(rec.frames),
            "video size does not match metadata"
        );
        Ok((rec, file))
    }

    pub fn write(&self, writer: impl Write) -> Result<()> {
        Ok(serde_json::to_writer_pretty(writer, self)?)
    }
}
