use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use serde_json::{Value, json};

use crate::metadata::FieldKind;

use super::{Localization, Reader};

#[repr(i32)]
enum PoolKind {
    Int32 = 1,
    Int64 = 2,
    Number = 3,
    IntMap = 4,
    String = 6,
    Vector2 = 7,
    Vector3 = 8,
}

pub(super) struct Pools<'a> {
    data: HashMap<i32, &'a [u8]>,
    localization: &'a Localization,
}

impl<'a> Pools<'a> {
    pub(super) fn parse(
        reader: &mut Reader<'a>,
        count: usize,
        localization: &'a Localization,
    ) -> Result<Self> {
        let mut data = HashMap::new();
        for _ in 0..count {
            let kind = reader.i32()?;
            let length = reader.count()?;
            let bytes = reader.bytes(length)?;
            if kind != 0 {
                data.insert(kind, bytes);
            }
        }
        Ok(Self { data, localization })
    }

    pub(super) fn read_field(&self, reader: &mut Reader<'_>, kind: &FieldKind) -> Result<Value> {
        Ok(match kind {
            FieldKind::I32 | FieldKind::Other => json!(reader.i32()?),
            FieldKind::I64 => json!(reader.i64()?),
            FieldKind::Bool => json!(reader.u8()? != 0),
            FieldKind::F32 => json!(reader.f32()?),
            FieldKind::String => json!(self.string(reader.i32()?)),
            FieldKind::Vector2 => vector(reader.fixed::<8>()?),
            FieldKind::Vector3 => vector(reader.fixed::<12>()?),
            FieldKind::Int32Array => json!(self.ints(reader.i32()?).collect::<Vec<_>>()),
            FieldKind::Int64Array => json!(array_values(
                self.get(PoolKind::Int64),
                reader.i32()?,
                i64::from_le_bytes,
            )),
            FieldKind::NumberArray => json!(self.numbers(reader.i32()?)),
            FieldKind::Vector2Array => json!(array_values(
                self.get(PoolKind::Vector2),
                reader.i32()?,
                vector::<8>,
            )),
            FieldKind::Vector3Array => json!(array_values(
                self.get(PoolKind::Vector3),
                reader.i32()?,
                vector::<12>,
            )),
            FieldKind::StringArray => {
                json!(self.resolve_array(reader.i32()?, |id| self.string(id)))
            }
            FieldKind::MlStringArray => {
                json!(self.resolve_array(reader.i32()?, |id| self.localization.get(id)))
            }
            FieldKind::Int32Table => {
                json!(self.resolve_array(reader.i32()?, |id| self.ints(id).collect::<Vec<_>>()))
            }
            FieldKind::StringTable => {
                json!(self.resolve_array(reader.i32()?, |inner| {
                    self.resolve_array(inner, |id| self.string(id))
                }))
            }
            FieldKind::MlStringTable => json!(self.resolve_array(reader.i32()?, |inner| {
                self.resolve_array(inner, |id| self.localization.get(id))
            })),
            FieldKind::NumberTable => {
                json!(self.resolve_array(reader.i32()?, |id| self.numbers(id)))
            }
            FieldKind::StringTripleArray => json!(self.string_triples(reader.i32()?)),
            FieldKind::KvIntInt => json!(read_int_map(self.get(PoolKind::IntMap), reader.i32()?)),
        })
    }

    fn get(&self, kind: PoolKind) -> &'a [u8] {
        self.data.get(&(kind as i32)).copied().unwrap_or_default()
    }

    fn string(&self, index: i32) -> &'a str {
        if index < 0 {
            return "";
        }
        let Some((length, data)) = record(self.get(PoolKind::String), index) else {
            return self.localization.get(index);
        };
        let Ok(length) = usize::try_from(length) else {
            return "";
        };
        std::str::from_utf8(data.get(..length).unwrap_or_default()).unwrap_or_default()
    }

    fn ints(&self, index: i32) -> impl Iterator<Item = i32> + '_ {
        array_elements(self.get(PoolKind::Int32), index).map(i32::from_le_bytes)
    }

    fn numbers(&self, index: i32) -> Vec<f32> {
        array_values(self.get(PoolKind::Number), index, f32::from_le_bytes)
    }

    fn resolve_array<T>(&self, index: i32, resolve: impl Fn(i32) -> T) -> Vec<T> {
        self.ints(index).map(resolve).collect()
    }

    fn string_triples(&self, index: i32) -> Vec<Vec<&'a str>> {
        self.ints(index)
            .flat_map(|outer| self.ints(outer))
            .filter(|&inner| inner > 0)
            .map(|inner| self.resolve_array(inner, |id| self.string(id)))
            .collect()
    }
}

fn record(pool: &[u8], index: i32) -> Option<(i16, &[u8])> {
    let record = pool.get(usize::try_from(index).ok()?..)?;
    let (prefix, data) = record.split_first_chunk()?;
    Some((i16::from_le_bytes(*prefix), data))
}

fn array_payload(pool: &[u8], index: i32) -> (usize, &[u8]) {
    if index > 0
        && let Some((count, data)) = record(pool, index)
    {
        return (count.max(0) as usize, data);
    }
    (0, &[])
}

fn array_elements<const N: usize>(pool: &[u8], index: i32) -> impl Iterator<Item = [u8; N]> + '_ {
    let (count, data) = array_payload(pool, index);
    let (elements, _) = data.as_chunks::<N>();
    elements.iter().take(count).copied()
}

fn array_values<const N: usize, T>(
    pool: &[u8],
    index: i32,
    convert: impl Fn([u8; N]) -> T,
) -> Vec<T> {
    array_elements(pool, index).map(convert).collect()
}

fn vector<const N: usize>(bytes: [u8; N]) -> Value {
    let (words, _) = bytes.as_chunks::<4>();
    let coordinates = ["x", "y", "z"]
        .into_iter()
        .zip(words)
        .map(|(axis, word)| (axis.to_owned(), json!(f32::from_le_bytes(*word))))
        .collect();
    Value::Object(coordinates)
}

fn read_int_map(pool: &[u8], index: i32) -> BTreeMap<i32, i32> {
    let (count, data) = array_payload(pool, index);
    let (words, _) = data.as_chunks::<4>();
    // Consecutive pairs share a word: [a, b, c] encodes (a, b) and (b, c).
    words
        .iter()
        .zip(words.iter().skip(1))
        .take(count)
        .map(|(key, value)| (i32::from_le_bytes(*key), i32::from_le_bytes(*value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const INT_POOL: [u8; 12] = [0, 0, 2, 0, 3, 0, 0, 0, 5, 0, 0, 0];

    #[rstest]
    #[case::complete(&INT_POOL, 2, &[3, 5])]
    #[case::truncated_item(&INT_POOL[..11], 2, &[3])]
    #[case::truncated_count(&INT_POOL[..3], 2, &[])]
    #[case::zero_index(&INT_POOL[2..], 0, &[])]
    #[case::negative_index(&INT_POOL, -1, &[])]
    #[case::negative_count(&[0, 0, 0xff, 0xff, 3, 0, 0, 0], 2, &[])]
    fn reads_complete_pool_items(
        #[case] pool: &[u8],
        #[case] index: i32,
        #[case] expected: &[i32],
    ) {
        assert_eq!(array_values(pool, index, i32::from_le_bytes), expected);
    }

    #[rstest]
    #[case::complete(16, &[(10, 20), (20, 30)])]
    #[case::truncated_last_word(15, &[(10, 20)])]
    fn reads_overlapping_int_map_pairs(#[case] size: usize, #[case] expected: &[(i32, i32)]) {
        let pool = [0, 0, 2, 0, 10, 0, 0, 0, 20, 0, 0, 0, 30, 0, 0, 0];
        assert_eq!(
            read_int_map(&pool[..size], 2)
                .into_iter()
                .collect::<Vec<_>>(),
            expected
        );
    }
}
