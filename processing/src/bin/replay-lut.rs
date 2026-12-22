//! One offline picture, stdin → stdout. Never silently pass unprocessed media.
use anyhow::Result;
use replay_processing::{
    clf,
    v210::{FRAME_BYTES, difference, levels},
};
use std::io::{Read, Write};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (check, path) = match args.as_slice() {
        [flag, path] if flag == "diff" => {
            let mut reference = vec![0; FRAME_BYTES];
            let mut candidate = vec![0; FRAME_BYTES];
            std::fs::File::open(path)?.read_exact(&mut reference)?;
            std::io::stdin().lock().read_exact(&mut candidate)?;
            println!("{}", difference(&reference, &candidate)?);
            return Ok(());
        }
        [flag] if flag == "levels" => {
            let mut frame = vec![0; FRAME_BYTES];
            std::io::stdin().lock().read_exact(&mut frame)?;
            println!("{}", levels(&frame)?.report());
            return Ok(());
        }
        [flag, path] if flag == "check" => (true, path),
        [path] if path != "check" => (false, path),
        _ => anyhow::bail!(
            "usage: replay-lut diff REFERENCE.v210 < candidate.v210 | replay-lut levels < input.v210 | replay-lut check FILE.clf | replay-lut FILE.clf < input.v210 > output.v210"
        ),
    };
    let transform = clf::load(path.as_ref())?;
    let warning = (!transform.has_uuid_syntax()).then_some("ProcessList id is not a UUID");
    if let Some(message) = warning {
        eprintln!("warning: {message}");
    }
    if check {
        let [y, c] = transform.clipping.limits();
        println!(
            "{}",
            serde_json::json!({
                "process_list":transform.id, "profile":transform.profile(),
                "labels":transform.labels(),
                "inverse_of":transform.inverse_of,
                "curves":transform.curves(),
                "input":"BT709 SDR NARROW", "output":"BT709 SDR NARROW",
                "luma_codes":y, "chroma_codes":c, "warning":warning
            })
        );
        return Ok(());
    }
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
