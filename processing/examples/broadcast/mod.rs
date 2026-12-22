//! Shared writer for the fixed demonstration ProcessLists.
use std::io::{self, Write};

pub fn write<const EDGE: u8>(
    mut out: impl Write,
    uuid: &'static str,
    inverse: Option<&'static str>,
    description: &'static str,
    [before, after]: [&'static str; 2],
    transform: impl Fn([f64; 3]) -> [f64; 3],
) -> io::Result<()> {
    assert!(matches!(EDGE, 33 | 65));
    let link = inverse.map_or_else(String::new, |id| format!(r#" inverseOf="urn:uuid:{id}""#));
    writeln!(
        out,
        r#"<ProcessList xmlns="http://www.smpte-ra.org/ns/2136-1/2024"
  xmlns:b="http://www.smpte-ra.org/ns/2136-10/2026"
  id="urn:uuid:{uuid}"{link}>
  <Description language="en">Replay BT.709 {description}</Description>
  <Info>
    <Profile>http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT{EDGE}</Profile>"#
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
{before}  <LUT3D interpolation="tetrahedral" inBitDepth="32f" outBitDepth="32f">
    <Array dim="{EDGE} {EDGE} {EDGE} 3">"#
    )?;
    for r in 0..EDGE {
        for g in 0..EDGE {
            for b in 0..EDGE {
                let [x, y, z] = transform([r, g, b].map(|v| f64::from(v) / f64::from(EDGE - 1)));
                writeln!(out, "{x:.8} {y:.8} {z:.8}")?;
            }
        }
    }
    writeln!(
        out,
        r#"    </Array>
  </LUT3D>
{after}  <Range inBitDepth="32f" outBitDepth="32f" style="noClamp">
    <minInValue>0.06256109481915934</minInValue><maxInValue>0.91886608015640270</maxInValue>
    <minOutValue>0.000000</minOutValue><maxOutValue>1.000000</maxOutValue>
  </Range>
</ProcessList>"#
    )?;
    out.flush()
}
