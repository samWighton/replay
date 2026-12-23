//! Complete short-integer timing rows may be packed after playout.
//! Both forms go through the same per-lane validation in Report.
use super::MAX_FRAMES;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{
    Deserialize, Deserializer,
    de::{Error, SeqAccess, Visitor, value::SeqAccessDeserializer},
};
use std::{fmt, marker::PhantomData};

pub(super) trait Row {
    const WIDTH: usize;
    fn read(next: impl FnMut() -> u64) -> Self;
}

impl Row for u64 {
    const WIDTH: usize = 1;
    fn read(mut next: impl FnMut() -> u64) -> Self {
        next()
    }
}

impl Row for Option<(u64, u64)> {
    const WIDTH: usize = 2;
    fn read(mut next: impl FnMut() -> u64) -> Self {
        Some((next(), next()))
    }
}

impl Row for (u64, u64, Option<u64>, usize) {
    const WIDTH: usize = 4;
    fn read(mut next: impl FnMut() -> u64) -> Self {
        (next(), next(), Some(next()), next() as usize)
    }
}

struct Lane<T>(Vec<T>);
struct Reader<T>(PhantomData<T>);
impl<'de, T: Row + Deserialize<'de>> Visitor<'de> for Reader<T> {
    type Value = Lane<T>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("timing array or le16 timing string")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        Vec::deserialize(SeqAccessDeserializer::new(seq)).map(Lane)
    }
    fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
        let stride = 2 * T::WIDTH;
        let data = value
            .strip_prefix("le16:")
            .filter(|s| !s.is_empty() && s.len() <= 4 * (MAX_FRAMES * stride).div_ceil(3))
            .ok_or_else(|| E::custom("invalid timing encoding or length"))?;
        let bytes = STANDARD.decode(data).map_err(E::custom)?;
        if bytes.len() > MAX_FRAMES * stride || !bytes.len().is_multiple_of(stride) {
            return Err(E::custom("invalid timing row count"));
        }
        Ok(Lane(
            bytes
                .chunks_exact(stride)
                .map(|row| {
                    let mut words = row.as_chunks::<2>().0.iter();
                    T::read(|| u64::from(u16::from_le_bytes(*words.next().unwrap())))
                })
                .collect(),
        ))
    }
}
impl<'de, T: Row + Deserialize<'de>> Deserialize<'de> for Lane<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Reader(PhantomData))
    }
}
pub(super) fn series<'de, D: Deserializer<'de>, T: Row + Deserialize<'de>>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    Lane::deserialize(d).map(|lane| lane.0)
}
pub(super) fn optional<'de, D: Deserializer<'de>, T: Row + Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Option::<Lane<T>>::deserialize(d).map(|lane| lane.map(|l| l.0))
}

#[test]
fn timing_words_are_exact_and_bounded() {
    use serde_json::json;
    assert_eq!(
        series::<_, u64>(json!("le16:AAABAP//")).unwrap(),
        [0, 1, 65535]
    );
    assert_eq!(
        optional::<_, Option<(u64, u64)>>(json!([null, [99999, 1]]))
            .unwrap()
            .unwrap(),
        [None, Some((99999, 1))]
    );
    assert_eq!(
        optional::<_, Option<(u64, u64)>>(json!("le16:AAABAA=="))
            .unwrap()
            .unwrap(),
        [Some((0, 1))]
    );
    assert_eq!(
        series::<_, (u64, u64, Option<u64>, usize)>(json!("le16:AAABAP//AgA=")).unwrap(),
        [(0, 1, Some(65535), 2)]
    );
    for bad in ["", "le16:", "le16:!", "le16:AA==", "be16:AAA="] {
        assert!(series::<_, u64>(json!(bad)).is_err());
    }
    assert!(series::<_, super::presentation::Turn>(json!("le16:AAABAA==")).is_err());
    let data = |count| json!(format!("le16:{}", STANDARD.encode(vec![0; count * 2])));
    assert_eq!(
        series::<_, u64>(data(MAX_FRAMES)).unwrap().len(),
        MAX_FRAMES
    );
    assert!(series::<_, u64>(data(MAX_FRAMES + 1)).is_err());
}
