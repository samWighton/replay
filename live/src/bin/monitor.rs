use anyhow::Result;
use replay_live::*;
use std::{
    io::{self, Write},
    time::Instant,
};

fn main() -> Result<()> {
    let mut flow = Flow::open(PROGRAM, false)?;
    let mut frame = vec![0; BYTES];
    let mut clock = Instant::now();
    let mut out = io::stdout().lock();
    loop {
        if flow.read(u64::MAX, &mut frame)? {
            out.write_all(&frame)?;
        }
        pace(&mut clock);
    }
}
