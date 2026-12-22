//! Generate the same fixed BT.709 monochrome demonstration transform each run.
use std::io::{self, Write};

fn main() -> io::Result<()> {
    generate(io::BufWriter::new(io::stdout().lock()))
}

fn generate(mut out: impl Write) -> io::Result<()> {
    writeln!(
        out,
        r#"<ProcessList xmlns="http://www.smpte-ra.org/ns/2136-1/2024"
  xmlns:b="http://www.smpte-ra.org/ns/2136-10/2026"
  id="urn:uuid:0c7f59a3-d106-4c83-9912-d9771b5d92cb">
  <Description language="en">Replay BT.709 monochrome demonstration</Description>
  <Info>
    <Profile>http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT33</Profile>"#
    )?;
    for side in ["Input", "Output"] {
        writeln!(
            out,
            r#"    <b:{side}Characteristics>
      <b:ColorPrimaries>ColorPrimaries_ITU709</b:ColorPrimaries>
      <b:TransferCharacteristic>TransferCharacteristic_ITU709</b:TransferCharacteristic>
      <b:CodingEquations>CodingEquations_ITU709</b:CodingEquations>
    </b:{side}Characteristics>"#
        )?;
    }
    writeln!(
        out,
        r#"    <b:OutputVideoSignalClipping>sdiClip</b:OutputVideoSignalClipping>
  </Info>
  <Range inBitDepth="32f" outBitDepth="32f" style="noClamp">
    <minInValue>0.000000</minInValue><maxInValue>1.000000</maxInValue>
    <minOutValue>0.06256109481915934</minOutValue><maxOutValue>0.91886608015640270</maxOutValue>
  </Range>
  <LUT3D interpolation="tetrahedral" inBitDepth="32f" outBitDepth="32f">
    <Array dim="33 33 33 3">"#
    )?;
    for r in 0..=32 {
        for g in 0..=32 {
            for b in 0..=32 {
                let y =
                    (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) / 32.;
                writeln!(out, "{y:.8} {y:.8} {y:.8}")?;
            }
        }
    }
    writeln!(
        out,
        r#"    </Array>
  </LUT3D>
  <Range inBitDepth="32f" outBitDepth="32f" style="noClamp">
    <minInValue>0.06256109481915934</minInValue><maxInValue>0.91886608015640270</maxInValue>
    <minOutValue>0.000000</minOutValue><maxOutValue>1.000000</maxOutValue>
  </Range>
</ProcessList>"#
    )?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use replay_processing::clf::{Clipping, parse};

    #[test]
    fn monochrome_fixture_and_unsupported_variants() {
        let mut bytes = Vec::new();
        super::generate(&mut bytes).unwrap();
        let xml = String::from_utf8(bytes).unwrap();
        let t = parse(&xml).unwrap();
        assert!(t.has_uuid_syntax());
        let unlabelled = xml.replace("urn:uuid:0c7f59a3-d106-4c83-9912-d9771b5d92cb", "old-name");
        assert!(!parse(&unlabelled).unwrap().has_uuid_syntax());
        assert_eq!(t.clipping, Clipping::SdiClip);
        assert_eq!(t.cube.apply([1., 0., 0.]), [0.2126; 3]);
        assert_eq!(t.cube.apply([0., 0., 1.]), [0.0722; 3]);
        for (from, to) in [
            ("tetrahedral", "trilinear"),
            ("LUT33", "LUT65"),
            ("CodingEquations_ITU709", "CodingEquations_ITU2020"),
            ("0.06256109481915934", "0.000000"),
            ("0.00000000", "NaN"),
            ("</Array>", "0 </Array>"),
            ("<LUT3D", "<Matrix/><LUT3D"),
        ] {
            assert!(parse(&xml.replacen(from, to, 1)).is_err(), "accepted {to}");
        }
    }
}
