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
    let mut xml = String::new();
    std::fs::File::open(&args[0])?
        .take(u64::try_from(clf::MAX_BYTES)? + 1)
        .read_to_string(&mut xml)?;
    let transform = clf::parse(&xml)?;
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
