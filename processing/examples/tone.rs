//! Contrast curve, BT.709 monochrome cube, then split-tone RGB curves.
mod broadcast;
use std::io::{self, Write};

const BEFORE: &str = r#"  <LUT1D interpolation="linear" inBitDepth="32f" outBitDepth="32f">
    <Array dim="9 1">
      0.000000
      0.125000
      0.200000
      0.340000
      0.500000
      0.660000
      0.800000
      0.875000
      1.000000
    </Array>
  </LUT1D>
"#;
const AFTER: &str = r#"  <LUT1D interpolation="linear" inBitDepth="32f" outBitDepth="32f">
    <Array dim="5 3">
      0.000000 0.000000 0.000000
      0.190000 0.250000 0.350000
      0.500000 0.500000 0.500000
      0.850000 0.750000 0.600000
      1.000000 1.000000 1.000000
    </Array>
  </LUT1D>
"#;

fn generate(out: impl Write, curves: [&'static str; 2]) -> io::Result<()> {
    broadcast::write::<33>(
        out,
        "adc6c6bb-e695-4ca8-b03b-c4171c601246",
        None,
        "cool shadows and warm highlights",
        curves,
        |[r, g, b]| [0.2126 * r + 0.7152 * g + 0.0722 * b; 3],
    )
}

fn main() -> io::Result<()> {
    generate(io::BufWriter::new(io::stdout().lock()), [BEFORE, AFTER])
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::{clf, v210::ROW_BYTES};

    fn xml(curves: [&'static str; 2]) -> String {
        let mut bytes = Vec::new();
        generate(&mut bytes, curves).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn preflight_counts_written_places_and_locates_invalid_samples() {
        let input = xml([BEFORE, AFTER]);
        let original = clf::parse(&input).unwrap();
        assert_eq!(original.warning(), None);
        let short = input
            .replacen("0.340000", "34e-2", 1)
            .replacen(
                "0.00000000 0.00000000 0.00000000",
                "0.0 0e-6 0.000000E+1",
                1,
            )
            .replacen(
                "0.190000 0.250000 0.350000",
                "0.19 0.25<!-- split -->0000 0.350000",
                1,
            );
        let t = clf::parse(&short).unwrap();
        assert_eq!(t.short_decimals(), [1, 2, 1]);
        assert!(t.warning().unwrap().contains("six decimal"));
        assert_eq!(t.apply([0.375; 3]), original.apply([0.375; 3]));
        let invalid = |xml: &str| format!("{:#}", clf::parse(xml).err().unwrap());
        assert!(
            invalid(&input.replacen("0.340000", "NaN", 1))
                .contains("input curve: LUT1D index 3, shared")
        );
        assert!(
            invalid(&input.replacen("0.190000 0.250000", "0.190000 invalid", 1))
                .contains("output curve: LUT1D index 1, G")
        );
        let preceding = "0 0 0 ".repeat(33 * 33 + 2 * 33 + 3);
        let broken = input.replacen(
            "0.00000000 0.00000000 0.00000000",
            &format!("{preceding}0 0 invalid"),
            1,
        );
        assert!(invalid(&broken).contains("LUT3D [R=1, G=2, B=3], output B"));
    }

    #[test]
    fn curves_are_independent_and_applied_in_document_order() {
        for (curves, expected) in [
            ([BEFORE, ""], [0.2, 0.2, 0.2]),
            (["", AFTER], [0.19, 0.25, 0.35]),
            ([BEFORE, AFTER], [0.152, 0.2, 0.28]),
        ] {
            let t = clf::parse(&xml(curves)).unwrap();
            let result = t.apply([0.25; 3]);
            for (actual, target) in result.into_iter().zip(expected) {
                assert!((actual - target).abs() < 1e-6);
            }
            assert_eq!(t.apply([-0.1; 3]), [0.; 3]);
            assert_eq!(t.apply([1.1; 3]), [1.; 3]);
        }
    }

    #[test]
    fn packed_neutral_shadows_turn_blue_and_highlights_turn_warm() {
        let t = clf::parse(&xml([BEFORE, AFTER])).unwrap();
        assert_eq!(t.curves(), [Some([9, 1]), Some([5, 3])]);
        for y in [256u32, 767] {
            let mut src = [0; ROW_BYTES];
            for block in src.as_chunks_mut::<8>().0 {
                block[..4].copy_from_slice(&(512 | y << 10 | 512 << 20).to_le_bytes());
                block[4..].copy_from_slice(&(y | 512 << 10 | y << 20).to_le_bytes());
            }
            let mut dst = [0; ROW_BYTES];
            t.row(&src, &mut dst).unwrap();
            let word = u32::from_le_bytes(dst[..4].try_into().unwrap());
            let (cb, cr) = (word & 1023, word >> 20);
            if y == 256 {
                assert!(cb > 512 && cr < 512);
            } else {
                assert!(cb < 512 && cr > 512);
            }
        }
    }

    #[test]
    fn reject_unsupported_curves_before_processing() {
        let input = xml([BEFORE, AFTER]);
        for (from, to) in [
            ("9 1", "1 1"),
            ("9 1", "65537 1"),
            ("9 1", "9 2"),
            ("9 1", "9 3"),
            ("9 1", "8 1"),
            ("linear", "cubic"),
            ("0.340000", "NaN"),
            ("<LUT1D", r#"<LUT1D halfDomain="true""#),
            ("<LUT1D", r#"<LUT1D rawHalfs="true""#),
            ("<LUT1D", r#"<LUT1D hueAdjust="dw3""#),
            (
                "<LUT3D",
                r#"<LUT1D inBitDepth="32f" outBitDepth="32f"/><LUT3D"#,
            ),
        ] {
            assert!(
                clf::parse(&input.replacen(from, to, 1)).is_err(),
                "accepted {to}"
            );
        }
    }
}
