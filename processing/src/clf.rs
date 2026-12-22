//! A deliberately narrow SMPTE ST 2136-10:2026 profile 1 reader.
//! Only narrow-range BT.709 → BT.709 with no optional shapers.
use crate::{Cube, POINTS};
use anyhow::{Context, Result, ensure};
use roxmltree::{Document, Node, ParsingOptions};

const CORE: &str = "http://www.smpte-ra.org/ns/2136-1/2024";
const LIVE: &str = "http://www.smpte-ra.org/ns/2136-10/2026";
const LABELS: &str = "http://www.smpte-ra.org/reg/400/2012";
pub const PROFILE: &str = "http://www.smpte-ra.org/ns/2136-10/2026#Live_Broadcast_LUT33";
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Clipping {
    NoClip,
    SdiClip,
    NarrowClip,
    EbuR103Clip,
}

impl Clipping {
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
    pub cube: Cube,
}

impl Transform {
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
    ensure!(
        text(one(info, CORE, "Profile")?)?.trim() == PROFILE,
        "expected Live_Broadcast_LUT33"
    );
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
    match text(one(info, LIVE, "OutputVideoSignalClipping")?)?.trim() {
        "noClip" => Ok(Clipping::NoClip),
        "sdiClip" => Ok(Clipping::SdiClip),
        "narrowClip" => Ok(Clipping::NarrowClip),
        "ebur103Clip" => Ok(Clipping::EbuR103Clip),
        _ => anyhow::bail!("unsupported output clipping"),
    }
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
    ensure!(xml.len() <= MAX_BYTES, "CLF exceeds 4 MiB limit");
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
    ensure!(
        root.children()
            .any(|c| c.has_tag_name((CORE, "Description"))),
        "missing Description"
    );
    let mut nodes = root
        .children()
        .filter(Node::is_element)
        .filter(|n| !n.has_tag_name((CORE, "Description")));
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
    let clipping = validate_info(info)?;
    let list: Vec<_> = nodes.collect();
    let inverse_of = root.attribute("inverseOf");
    if let Some(other) = inverse_of {
        ensure!(
            !other.trim().is_empty() && other.len() <= 256,
            "invalid inverseOf length"
        );
    }
    Ok(Transform {
        id: id.to_owned(),
        inverse_of: inverse_of.map(str::to_owned),
        clipping,
        cube: parse_cube(&list)?,
    })
}

fn parse_cube(list: &[Node<'_, '_>]) -> Result<Cube> {
    ensure!(
        list.len() == 3,
        "expected Range, LUT3D, Range without optional shapers"
    );
    for (n, tag) in list.iter().zip(["Range", "LUT3D", "Range"]) {
        ensure!(
            n.has_tag_name((CORE, tag))
                && n.attribute("inBitDepth") == Some("32f")
                && n.attribute("outBitDepth") == Some("32f"),
            "expected 32f {tag}"
        );
    }
    // Annex B: validate both mandatory nodes but skip them for narrow I/O.
    let (black, white) = (64. / 1023., 940. / 1023.);
    range(list[0], [0., 1., black, white])?;
    range(list[2], [black, white, 0., 1.])?;
    ensure!(
        list[1].attribute("interpolation") == Some("tetrahedral"),
        "expected tetrahedral interpolation"
    );
    let array = children(list[1], &["Array"])?[0];
    ensure!(
        array
            .attribute("dim")
            .is_some_and(|s| s.split_ascii_whitespace().eq(["33", "33", "33", "3"])),
        "expected 33³ RGB"
    );
    let values = text(array)?;
    let mut iter = values.split_ascii_whitespace();
    let mut points = Vec::with_capacity(POINTS);
    for _ in 0..POINTS {
        let mut rgb = [0.; 3];
        for v in &mut rgb {
            *v = iter.next().context("truncated LUT")?.parse()?;
        }
        points.push(rgb);
    }
    ensure!(iter.next().is_none(), "extra LUT samples");
    Cube::new(points.into())
}
