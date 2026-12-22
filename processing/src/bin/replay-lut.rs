//! One offline picture, stdin → stdout. Never silently pass unprocessed media.
use anyhow::{Result, ensure};
use replay_processing::{clf, v210::FRAME_BYTES};
use std::io::{Read, Write};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    ensure!(
        args.len() == 1,
        "usage: replay-lut FILE.clf < input.v210 > output.v210"
    );
    let transform = clf::load(args[0].as_ref())?;
    let mut input = vec![0; FRAME_BYTES];
    let mut output = vec![0; FRAME_BYTES];
    std::io::stdin().lock().read_exact(&mut input)?;
    transform.frame(&input, &mut output)?;
    std::io::stdout().lock().write_all(&output)?;
    eprintln!(
        "processed one 1080p BT.709 narrow v210 picture: {:?} {:?}",
        transform.id, transform.clipping
    );
    Ok(())
}
