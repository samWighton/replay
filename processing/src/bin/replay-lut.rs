//! One offline picture, stdin → stdout. Never silently pass unprocessed media.
use anyhow::{Context, Result};
use replay_processing::{
    clf,
    v210::{FRAME_BYTES, black, difference, levels},
};
use std::{
    io::{Read, Write},
    path::Path,
};

#[derive(Clone, Copy)]
enum Fault {
    Stop,
    Bypass,
    Black,
}

fn process(path: &Path, fault: Fault, mut src: impl Read, mut dst: impl Write) -> Result<()> {
    let loaded = clf::load(path).with_context(|| format!("load {}", path.display()));
    if matches!(fault, Fault::Stop)
        && let Err(error) = loaded
    {
        return Err(error);
    }
    let mut input = vec![0; FRAME_BYTES];
    src.read_exact(&mut input)
        .context("expected a complete 1080p v210 picture")?;
    let mut output = vec![0; FRAME_BYTES];
    let result = loaded.and_then(|transform| {
        transform.frame(&input, &mut output)?;
        Ok(transform)
    });
    match result {
        Ok(transform) => {
            if !transform.has_uuid_syntax() {
                eprintln!("warning: ProcessList id is not a UUID");
            }
            eprintln!(
                "processed one 1080p BT.709 narrow v210 picture: {:?} {:?}",
                transform.id, transform.clipping
            );
        }
        Err(error) => {
            let action = match fault {
                Fault::Stop => return Err(error),
                Fault::Bypass => {
                    output = input;
                    "bypass"
                }
                Fault::Black => {
                    black(&mut output)?;
                    "black"
                }
            };
            eprintln!(
                "{}",
                serde_json::json!({"kind":"lut_fault","action":action,"cause":format!("{error:#}")})
            );
        }
    }
    dst.write_all(&output)?;
    dst.flush()?;
    Ok(())
}

fn rgb(
    path: &Path,
    bits: &std::ffi::OsStr,
    input: &std::ffi::OsStr,
    output: &std::ffi::OsStr,
) -> Result<()> {
    use replay_processing::rgb::{Processor, Range};
    let range = |v: &std::ffi::OsStr| match v.to_str() {
        Some("narrow") => Ok(Range::Narrow),
        Some("full") => Ok(Range::Full),
        _ => anyhow::bail!("expected narrow or full"),
    };
    let bits = bits.to_str().context("invalid bit depth")?.parse()?;
    let (input, output) = (range(input)?, range(output)?);
    let t = clf::load(path)?;
    let processor = Processor::new(&t, bits, input, output)?;
    let mut src = vec![0; 1920 * 1080 * 6];
    std::io::stdin().lock().read_exact(&mut src)?;
    let mut dst = vec![0; src.len()];
    processor.process(&src, &mut dst)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&dst)?;
    out.flush()?;
    eprintln!(
        "{}",
        serde_json::json!({"kind":"rgb444","bits":bits,"input":format!("{input:?}"),"output":format!("{output:?}"),
        "process_list":t.id,"profile":t.profile(),"clipping":t.clipping.token(),"rgb_codes":processor.limits(),
        "warning":(!t.has_uuid_syntax()).then_some("ProcessList id is not a UUID")})
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let path = match args.as_slice() {
        [flag, path, bits, input, output] if flag == "rgb" => {
            return rgb(path.as_ref(), bits, input, output);
        }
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
        [flag, path] if flag == "check" => path,
        [flag, mode, path] if flag == "--on-error" => {
            let fault = match mode.to_str() {
                Some("black") => Fault::Black,
                Some("bypass") => Fault::Bypass,
                _ => anyhow::bail!("expected --on-error bypass or black"),
            };
            return process(
                path.as_ref(),
                fault,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            );
        }
        [path] if path != "check" && path != "--on-error" && path != "diff" && path != "rgb" => {
            return process(
                path.as_ref(),
                Fault::Stop,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            );
        }
        _ => anyhow::bail!(
            "usage: replay-lut rgb FILE.clf BITS INPUT_RANGE OUTPUT_RANGE | replay-lut diff REFERENCE.v210 < candidate.v210 | replay-lut levels < input.v210 | replay-lut check FILE.clf | replay-lut [--on-error bypass|black] FILE.clf < input.v210 > output.v210"
        ),
    };
    let transform = clf::load(path.as_ref())?;
    let warning = (!transform.has_uuid_syntax()).then_some("ProcessList id is not a UUID");
    if let Some(message) = warning {
        eprintln!("warning: {message}");
    }
    let [y, c] = transform.clipping.limits();
    println!(
        "{}",
        serde_json::json!({
            "process_list":transform.id, "profile":transform.profile(),
            "labels":transform.labels(),
            "clipping":transform.clipping.token(),
            "inverse_of":transform.inverse_of,
            "curves":transform.curves(),
            "input":"BT709 SDR NARROW", "output":"BT709 SDR NARROW",
            "luma_codes":y, "chroma_codes":c, "warning":warning
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_clf_requires_explicit_fallback_and_complete_media() -> Result<()> {
        let path = Path::new("/dev/null");
        let src = vec![0x5a; FRAME_BYTES];
        let mut dst = Vec::new();
        assert!(process(path, Fault::Stop, &src[..], &mut dst).is_err());
        for mode in [Fault::Bypass, Fault::Black] {
            assert!(process(path, mode, &src[1..], &mut dst).is_err());
        }
        assert!(dst.is_empty());
        process(path, Fault::Bypass, &src[..], &mut dst)?;
        anyhow::ensure!(dst == src, "bypass changed packed samples");
        dst.clear();
        process(path, Fault::Black, &src[..], &mut dst)?;
        assert_eq!(levels(&dst)?.extrema(), [(64, 64), (512, 512), (512, 512)]);
        Ok(())
    }
}
