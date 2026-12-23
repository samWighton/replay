//! A deliberately narrow SMPTE ST 2136-10:2026 LUT33 and LUT65 reader.
//! Narrow-range BT.709 → BT.709 with optional linear LUT1D curves.
use crate::{Cube, Rgb};
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node, ParsingOptions};

const CORE: &str = "http://www.smpte-ra.org/ns/2136-1/2024";
const LIVE: &str = "http://www.smpte-ra.org/ns/2136-10/2026";
const LABELS: &str = "http://www.smpte-ra.org/reg/400/2012";
pub const PROFILE: &str = "http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT33";
pub const PROFILE65: &str = "http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT65";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Clipping {
    NoClip,
    SdiClip,
    NarrowClip,
    EbuR103Clip,
}

impl Clipping {
    pub fn token(&self) -> &'static str {
        match self {
            Self::NoClip => "noClip",
            Self::SdiClip => "sdiClip",
            Self::NarrowClip => "narrowClip",
            Self::EbuR103Clip => "ebur103Clip",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        [
            Self::NoClip,
            Self::SdiClip,
            Self::NarrowClip,
            Self::EbuR103Clip,
        ]
        .into_iter()
        .find(|c| c.token() == token)
    }

    /// ST 2136-10 tables 2 and 3, 10-bit narrow-range output.
    pub fn limits(&self) -> [(u16, u16); 2] {
        match self {
            Self::NoClip => [(0, 1023); 2],
            Self::SdiClip => [(4, 1019); 2],
            Self::NarrowClip => [(64, 940), (64, 960)],
            Self::EbuR103Clip => [(20, 984), (4, 1019)],
        }
    }
}

pub struct Transform {
    pub id: String,
    /// Declared companion ProcessList; not a guarantee of exact inversion.
    pub inverse_of: Option<String>,
    pub clipping: Clipping,
    labels: [Option<Label>; 4],
    short_decimals: [usize; 3],
    before: Option<Curve>,
    cube: Cube,
    after: Option<Curve>,
}

struct Label {
    language: String,
    value: String,
}

// Annex C.5: the first translation of each field is its primary value.
fn primary(parent: Node<'_, '_>, tag: &str) -> Result<Option<Label>> {
    let mut labels = parent
        .children()
        .filter(|n| n.has_tag_name((CORE, tag)))
        .peekable();
    let mut first = None;
    while let Some(node) = labels.next() {
        let lang = node.attribute("language");
        ensure!(
            lang.is_some() || (first.is_none() && labels.peek().is_none()),
            "multiple {tag} entries require language attributes"
        );
        let language = lang.unwrap_or("en");
        ensure!(
            language.len() <= 63
                && language
                    .split('-')
                    .enumerate()
                    .all(|(i, part)| (1..=8).contains(&part.len())
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))),
            "invalid {tag} language"
        );
        let raw = text(node)?;
        let value = raw.trim();
        ensure!(
            !value.is_empty() && value.len() <= 1024,
            "expected 1–1024 bytes of {tag} text"
        );
        if first.is_none() {
            first = Some(Label {
                language: language.into(),
                value: value.into(),
            });
        }
    }
    Ok(first)
}

impl Transform {
    /// Array tokens with fewer than six decimal places, in processing order.
    pub fn short_decimals(&self) -> [usize; 3] {
        self.short_decimals
    }

    pub fn warning(&self) -> Option<&'static str> {
        match (self.has_uuid_syntax(), self.short_decimals != [0; 3]) {
            (true, false) => None,
            (false, false) => Some("ProcessList id is not a UUID"),
            (true, true) => Some("LUT samples below six decimal places"),
            (false, true) => {
                Some("ProcessList id is not a UUID; LUT samples below six decimal places")
            }
        }
    }

    pub fn description(&self) -> Option<&str> {
        self.labels[0].as_ref().map(|label| label.value.as_str())
    }

    pub fn labels(&self) -> serde_json::Value {
        let mut result = serde_json::json!({});
        for (key, label) in [
            "description",
            "input_descriptor",
            "output_descriptor",
            "keywords",
        ]
        .into_iter()
        .zip(&self.labels)
        {
            if let Some(label) = label {
                result[key] = serde_json::json!({"language":label.language,"text":label.value});
            }
        }
        result
    }
    pub fn edge(&self) -> u8 {
        self.cube.edge
    }

    pub fn profile(&self) -> &'static str {
        match self.edge() {
            33 => PROFILE,
            65 => PROFILE65,
            _ => unreachable!("validated cube size"),
        }
    }

    pub fn from_cube(id: String, clipping: Clipping, cube: Cube) -> Self {
        Self {
            id,
            labels: Default::default(),
            short_decimals: [0; 3],
            inverse_of: None,
            clipping,
            before: None,
            cube,
            after: None,
        }
    }

    /// Dimensions of the optional input and output curves, in CLF order.
    pub fn curves(&self) -> [Option<[usize; 2]>; 2] {
        [self.before.as_ref(), self.after.as_ref()]
            .map(|curve| curve.map(|c| [c.samples.len(), c.channels]))
    }

    /// Apply the entire narrow-range chain in normalized code space.
    #[inline(always)]
    pub fn apply(&self, rgb: Rgb) -> Rgb {
        let input = self.before.as_ref().map_or(rgb, |c| c.apply(rgb));
        let output = self.cube.apply(input);
        self.after.as_ref().map_or(output, |c| c.apply(output))
    }

    /// Resolve optional CLF stages once per small batch. Keep the
    /// ProcessList order and intermediate precision of `apply`.
    pub(crate) fn apply_batch<const N: usize>(&self, pixels: &mut [Rgb; N]) {
        if let Some(before) = &self.before {
            for pixel in &mut *pixels {
                *pixel = before.apply(*pixel);
            }
        }
        self.cube.apply_batch(pixels);
        if let Some(after) = &self.after {
            for pixel in pixels {
                *pixel = after.apply(*pixel);
            }
        }
    }

    /// Annex C.1: warn on a malformed UUID, but still allow processing.
    pub fn has_uuid_syntax(&self) -> bool {
        let raw = self.id.as_bytes();
        let id = if raw
            .get(..9)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"urn:uuid:"))
        {
            &raw[9..]
        } else {
            raw
        };
        id.len() == 36
            && id.iter().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    *b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    }
}

// Inspect the stored decimal spelling before conversion to binary floating
// point. The exponent shifts the last supplied digit's decimal position.
fn sample(tokens: &mut std::str::SplitAsciiWhitespace<'_>, short: &mut usize) -> Result<f32> {
    let token = tokens.next().context("truncated array")?;
    let value: f32 = token.parse()?;
    ensure!(value.is_finite(), "non-finite sample");
    let (mantissa, exponent) = match token.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>()?),
        None => (token, 0),
    };
    let digits = mantissa
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    if i64::try_from(digits)?.saturating_sub(exponent) < 6 {
        *short += 1;
    }
    Ok(value)
}

struct Curve {
    samples: Box<[Rgb]>,
    channels: usize,
}

impl Curve {
    fn apply(&self, rgb: Rgb) -> Rgb {
        let last = self.samples.len() - 1;
        let scale = f32::from(u16::try_from(last).expect("bounded LUT1D"));
        std::array::from_fn(|i| {
            let pos = rgb[i].clamp(0., 1.) * scale;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let index = pos as u16;
            let lo = usize::from(index);
            // LUT1D is bounded to 65,536 entries. Every index is exact
            // in f32, including the final endpoint where mix is zero.
            // Keep fract's positive zero even when pos is negative zero.
            let mix = (pos - f32::from(index)).abs();
            (1. - mix) * self.samples[lo][i] + mix * self.samples[(lo + 1).min(last)][i]
        })
    }

    fn parse(node: Node<'_, '_>, short: &mut usize) -> Result<Self> {
        ensure!(
            node.attribute("interpolation").unwrap_or("linear") == "linear",
            "expected linear LUT1D"
        );
        for key in ["halfDomain", "rawHalf", "rawHalfs", "hueAdjust"] {
            ensure!(!node.has_attribute(key), "unsupported LUT1D {key}");
        }
        let array = children(node, &["Array"])?[0];
        let mut dims = array
            .attribute("dim")
            .context("missing LUT1D dimensions")?
            .split_ascii_whitespace();
        let count: usize = dims.next().context("missing LUT1D length")?.parse()?;
        let channels: usize = dims
            .next()
            .context("missing LUT1D channel count")?
            .parse()?;
        ensure!(
            (2..=65536).contains(&count) && matches!(channels, 1 | 3) && dims.next().is_none(),
            "expected LUT1D with 2–65536 entries and 1 or 3 channels"
        );
        let values = text(array)?;
        let mut iter = values.split_ascii_whitespace();
        let mut samples = Vec::with_capacity(count);
        for index in 0..count {
            let mut row = [0f32; 3];
            for (channel, v) in row[..channels].iter_mut().enumerate() {
                *v = sample(&mut iter, short).with_context(|| {
                    let name = if channels == 1 {
                        "shared"
                    } else {
                        ["R", "G", "B"][channel]
                    };
                    format!("LUT1D index {index}, {name}")
                })?;
            }
            if channels == 1 {
                row = [row[0]; 3];
            }
            samples.push(row);
        }
        ensure!(iter.next().is_none(), "extra LUT1D samples");
        Ok(Self {
            samples: samples.into_boxed_slice(),
            channels,
        })
    }
}

#[test]
fn curve_coordinates_match_fractional_interpolation_through_the_last_entry() {
    for count in [2, 5, 9, 1024, 65536] {
        let curve = Curve {
            samples: (0..count)
                .map(|i| [i as f32, -(i as f32), (i % 7) as f32])
                .collect(),
            channels: 3,
        };
        let last = count - 1;
        for n in 0..=last {
            let x = n as f32 / last as f32;
            for input in [
                [x.next_down(), x, x.next_up()],
                [x, -0., x],
                [-1., (n as f32 + 0.5) / last as f32, 2.],
            ] {
                let expected: [f32; 3] = std::array::from_fn(|i| {
                    let pos = input[i].clamp(0., 1.) * last as f32;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let lo = pos as usize;
                    let mix = pos.fract();
                    (1. - mix) * curve.samples[lo][i] + mix * curve.samples[(lo + 1).min(last)][i]
                });
                assert_eq!(
                    curve.apply(input).map(f32::to_bits),
                    expected.map(f32::to_bits)
                );
            }
        }
    }
}

fn one<'a>(n: Node<'a, '_>, ns: &str, tag: &str) -> Result<Node<'a, 'a>> {
    let mut matches = n.children().filter(|c| c.has_tag_name((ns, tag)));
    let found = matches.next().with_context(|| format!("missing {tag}"))?;
    ensure!(matches.next().is_none(), "duplicate {tag}");
    Ok(found)
}

// Comments may split text at arbitrary positions, even inside a number.
fn text(n: Node<'_, '_>) -> Result<String> {
    ensure!(!n.children().any(|c| c.is_element()), "expected text");
    Ok(n.children()
        .filter(Node::is_text)
        .filter_map(|c| c.text())
        .collect())
}

fn validate_info(info: Node<'_, '_>) -> Result<Clipping> {
    for tag in ["InputCharacteristics", "OutputCharacteristics"] {
        let colour = one(info, LIVE, tag)?;
        let mut children = colour.children().filter(Node::is_element);
        for field in [
            "ColorPrimaries",
            "TransferCharacteristic",
            "CodingEquations",
        ] {
            let label = children
                .next()
                .filter(|n| n.has_tag_name((LIVE, field)))
                .with_context(|| format!("expected {tag} {field} in signal order"))?;
            ensure!(
                label.attribute("scope").unwrap_or(LABELS) == LABELS,
                "unsupported {tag} {field} register scope"
            );
            ensure!(
                text(label)?.trim() == format!("{field}_ITU709"),
                "unsupported {tag} {field}: expected ITU709"
            );
        }
        ensure!(children.next().is_none(), "extra {tag} characteristic");
    }
    Clipping::from_token(text(one(info, LIVE, "OutputVideoSignalClipping")?)?.trim())
        .context("unsupported output clipping")
}

fn children<'a>(n: Node<'a, 'a>, tags: &[&str]) -> Result<Vec<Node<'a, 'a>>> {
    let nodes: Vec<_> = n
        .children()
        .filter(Node::is_element)
        .filter(|c| !c.has_tag_name((CORE, "Description")))
        .collect();
    ensure!(
        nodes.len() == tags.len()
            && nodes
                .iter()
                .zip(tags)
                .all(|(node, tag)| node.has_tag_name((CORE, *tag))),
        "expected {tags:?} in order"
    );
    Ok(nodes)
}

fn range(node: Node<'_, '_>, expected: [f64; 4]) -> Result<()> {
    ensure!(
        node.attribute("style") == Some("noClamp"),
        "expected noClamp"
    );
    let fields = children(
        node,
        &["minInValue", "maxInValue", "minOutValue", "maxOutValue"],
    )?;
    for (field, value) in fields.into_iter().zip(expected) {
        let actual: f64 = text(field)?.trim().parse()?;
        ensure!(
            (actual - value).abs() <= 0.0000005,
            "unexpected broadcast range"
        );
    }
    Ok(())
}

pub fn load(path: &std::path::Path) -> Result<Transform> {
    use std::io::Read;
    let mut xml = String::new();
    std::fs::File::open(path)?
        .take(u64::try_from(MAX_BYTES)? + 1)
        .read_to_string(&mut xml)?;
    parse(&xml)
}

pub fn parse(xml: &str) -> Result<Transform> {
    ensure!(xml.len() <= MAX_BYTES, "CLF exceeds 16 MiB limit");
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 8192,
            ..Default::default()
        },
    )?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name((CORE, "ProcessList")),
        "expected ST 2136-1 ProcessList"
    );
    let id = root.attribute("id").context("missing ProcessList id")?;
    ensure!(
        !id.trim().is_empty() && id.len() <= 256,
        "invalid id length"
    );
    let description = primary(root, "Description")?.context("missing Description")?;
    let mut nodes = root.children().filter(Node::is_element).filter(|n| {
        !["Description", "InputDescriptor", "OutputDescriptor"]
            .iter()
            .any(|tag| n.has_tag_name((CORE, *tag)))
    });
    if let Some(label) = nodes
        .clone()
        .next()
        .filter(|n| n.has_tag_name((CORE, "Id")))
    {
        ensure!(text(label)?.trim() == id, "Id differs from id");
        nodes.next();
    }
    let info = nodes.next().context("missing Info")?;
    ensure!(info.has_tag_name((CORE, "Info")), "expected Info");
    let edge = match text(one(info, CORE, "Profile")?)?.trim() {
        PROFILE => 33,
        PROFILE65 => 65,
        _ => anyhow::bail!("expected Live_Broadcast_LUT33 or Live_Broadcast_LUT65"),
    };
    let clipping = validate_info(info)?;
    let labels = [
        Some(description),
        primary(root, "InputDescriptor")?,
        primary(root, "OutputDescriptor")?,
        primary(info, "Keywords")?,
    ];
    let list: Vec<_> = nodes.collect();
    let inverse_of = root.attribute("inverseOf");
    if let Some(other) = inverse_of {
        ensure!(
            !other.trim().is_empty() && other.len() <= 256,
            "invalid inverseOf length"
        );
    }
    let mut transform = parse_chain(&list, id.to_owned(), clipping, edge)?;
    transform.labels = labels;
    transform.inverse_of = inverse_of.map(str::to_owned);
    Ok(transform)
}

fn parse_chain(
    list: &[Node<'_, '_>],
    id: String,
    clipping: Clipping,
    edge: usize,
) -> Result<Transform> {
    let [first, middle @ .., last] = list else {
        anyhow::bail!("missing broadcast ranges")
    };
    ensure!(
        first.has_tag_name((CORE, "Range")) && last.has_tag_name((CORE, "Range")),
        "expected outer Range pair"
    );
    for n in list {
        ensure!(
            n.attribute("inBitDepth") == Some("32f") && n.attribute("outBitDepth") == Some("32f"),
            "expected 32f process node"
        );
    }
    // Annex B: validate both mandatory nodes but skip them for narrow I/O.
    let (black, white) = (64. / 1023., 940. / 1023.);
    range(*first, [0., 1., black, white])?;
    range(*last, [black, white, 0., 1.])?;
    let mut nodes = middle.iter().copied().peekable();
    let before = nodes.next_if(|n| n.has_tag_name((CORE, "LUT1D")));
    let cube = nodes
        .next()
        .filter(|n| n.has_tag_name((CORE, "LUT3D")))
        .context("expected LUT3D")?;
    let after = nodes.next_if(|n| n.has_tag_name((CORE, "LUT1D")));
    ensure!(nodes.next().is_none(), "unexpected process node after cube");
    let mut short_decimals = [0; 3];
    let before = before
        .map(|n| Curve::parse(n, &mut short_decimals[0]))
        .transpose()
        .context("input curve")?;
    let cube = parse_cube(cube, edge, &mut short_decimals[1])?;
    let after = after
        .map(|n| Curve::parse(n, &mut short_decimals[2]))
        .transpose()
        .context("output curve")?;
    Ok(Transform {
        id,
        labels: Default::default(),
        clipping,
        inverse_of: None,
        short_decimals,
        before,
        cube,
        after,
    })
}

fn parse_cube(node: Node<'_, '_>, edge: usize, short: &mut usize) -> Result<Cube> {
    ensure!(
        node.attribute("interpolation") == Some("tetrahedral"),
        "expected tetrahedral interpolation"
    );
    let array = children(node, &["Array"])?[0];
    let size = edge.to_string();
    let dim = size.as_str();
    ensure!(
        array
            .attribute("dim")
            .is_some_and(|s| s.split_ascii_whitespace().eq([dim, dim, dim, "3"])),
        "expected {edge}³ RGB for the declared broadcast profile"
    );
    let values = text(array)?;
    let mut iter = values.split_ascii_whitespace();
    let count = edge.pow(3);
    let mut points = Vec::with_capacity(count);
    for index in 0..count {
        let mut rgb = [0.; 3];
        for (channel, v) in rgb.iter_mut().enumerate() {
            *v = sample(&mut iter, short).with_context(|| {
                format!(
                    "LUT3D [R={}, G={}, B={}], output {}",
                    index / edge / edge,
                    index / edge % edge,
                    index % edge,
                    ["R", "G", "B"][channel]
                )
            })?;
        }
        points.push(rgb);
    }
    ensure!(iter.next().is_none(), "extra LUT samples");
    Cube::new(points.into())
}
