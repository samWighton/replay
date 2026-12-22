//! LUT65 demonstration: progressively desaturate bright BT.709 colours.
mod broadcast;
use std::io::{self, Write};

fn highlight(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let signal = ((y * 1023. - 64.) / 876.).clamp(0., 1.);
    let t = ((signal - 0.5) * 2.).clamp(0., 1.);
    let fade = t * t * (3. - 2. * t);
    rgb.map(|c| c + (y - c) * fade)
}

fn generate(out: impl Write) -> io::Result<()> {
    broadcast::write::<65>(
        out,
        "274c4888-347c-4d2b-b8ba-d81d1621d0ac",
        None,
        "highlight desaturation",
        ["", ""],
        highlight,
    )
}

fn main() -> io::Result<()> {
    generate(io::BufWriter::new(io::stdout().lock()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::clf;

    #[test]
    fn lut65_keeps_odd_grid_knots_and_matches_profile() {
        let mut bytes = Vec::new();
        generate(&mut bytes).unwrap();
        let xml = String::from_utf8(bytes).unwrap();
        let t = clf::parse(&xml).unwrap();
        assert_eq!(t.profile(), clf::PROFILE65);
        assert_eq!(t.edge(), 65);
        for codes in [
            [1u8, 3, 5],
            [63, 45, 13],
            [31, 55, 61],
            [64, 64, 64],
            [0, 0, 0],
        ] {
            let actual = t.apply(codes.map(|n| f32::from(n) / 64.));
            let expected = highlight(codes.map(|n| f64::from(n) / 64.));
            for (a, b) in actual.into_iter().zip(expected) {
                assert!((f64::from(a) - b).abs() < 1e-6);
            }
        }
        assert!(clf::parse(&xml.replacen("LUT65", "LUT33", 1)).is_err());
        assert!(clf::parse(&xml.replacen("65 65 65 3", "65 65 33 3", 1)).is_err());
    }
}
