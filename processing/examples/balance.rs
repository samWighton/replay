//! A known camera mismatch and its inverse in narrow BT.709 code space.
mod broadcast;
use std::io::{self, Write};

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let correct = match args.as_slice() {
        [mode] if mode == "cast" => false,
        [mode] if mode == "correct" => true,
        _ => anyhow::bail!("usage: balance cast|correct"),
    };
    generate(io::BufWriter::new(io::stdout().lock()), correct)?;
    Ok(())
}

fn generate(out: impl Write, correct: bool) -> io::Result<()> {
    const CORRECT: &str = "2f3d2168-0b67-48c7-822d-61c237d6d4ac";
    const CAST: &str = "e6215670-97f0-411b-9885-e8871a5abab7";
    let (id, inverse, name) = if correct {
        (CORRECT, CAST, "warm cast correction")
    } else {
        (CAST, CORRECT, "simulated warm cast")
    };
    broadcast::write::<33>(out, id, Some(inverse), name, ["", ""], |rgb| {
        let black = 64. / 1023.;
        std::array::from_fn(|i| {
            let gain = [1.08, 1., 0.82][i];
            let signal = rgb[i] - black;
            black
                + if correct {
                    signal / gain
                } else {
                    signal * gain
                }
        })
    })
}

#[cfg(test)]
mod tests {
    use replay_processing::{clf, v210::ROW_BYTES};

    #[test]
    fn recover_neutrals_after_packing_the_cast_to_v210() {
        let [cast, correct] = [false, true].map(|mode| {
            let mut xml = Vec::new();
            super::generate(&mut xml, mode).unwrap();
            clf::parse(std::str::from_utf8(&xml).unwrap()).unwrap()
        });
        assert_ne!(cast.id, correct.id);
        assert_eq!(cast.inverse_of.as_ref(), Some(&correct.id));
        assert_eq!(correct.inverse_of.as_ref(), Some(&cast.id));
        for y in [64u32, 260, 502, 750, 940] {
            let mut input = [0; ROW_BYTES];
            for block in input.as_chunks_mut::<8>().0 {
                block[..4].copy_from_slice(&(512 | y << 10 | 512 << 20).to_le_bytes());
                block[4..].copy_from_slice(&(y | 512 << 10 | y << 20).to_le_bytes());
            }
            let mut warm = [0; ROW_BYTES];
            let mut restored = [0; ROW_BYTES];
            cast.row(&input, &mut warm).unwrap();
            if y == 64 {
                assert_eq!(input, warm);
            } else {
                let word = u32::from_le_bytes(warm[..4].try_into().unwrap());
                assert!((word & 1023) < 512 && word >> 20 > 512);
            }
            correct.row(&warm, &mut restored).unwrap();
            for (a, b) in input
                .as_chunks::<4>()
                .0
                .iter()
                .zip(restored.as_chunks::<4>().0)
            {
                for shift in [0, 10, 20] {
                    let sample = |w| (u32::from_le_bytes(w) >> shift) & 1023u32;
                    assert!(sample(*a).abs_diff(sample(*b)) <= 1);
                }
            }
        }
    }
}
