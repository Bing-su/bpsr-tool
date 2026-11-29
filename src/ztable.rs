use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

mod format;
mod pools;

pub(crate) use format::ZtableFormat;
use pools::Pools;

use crate::metadata::Field;

pub(crate) struct Localization {
    values: HashMap<i32, String>,
}

impl Localization {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let count = reader.count()?;
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push((reader.i32()?, reader.i32()?));
        }
        let count = reader.count()?;
        let mut strings = Vec::with_capacity(count);
        for _ in 0..count {
            strings.push(reader.dotnet_string()?);
        }
        for _ in 0..2 {
            let count = reader.count()?;
            for _ in 0..count {
                reader.i32()?;
                reader.i32()?;
            }
        }
        let values = indices
            .into_iter()
            .filter_map(|(key, index)| {
                strings
                    .get(index as usize)
                    .cloned()
                    .map(|value| (key, value))
            })
            .collect();
        Ok(Self { values })
    }
    fn get(&self, key: i32) -> &str {
        self.values
            .get(&key)
            .map(String::as_str)
            .unwrap_or_default()
    }
}

pub(crate) fn parse(bytes: &[u8], fields: &[Field], localization: &Localization) -> Result<Value> {
    let mut reader = Reader::new(bytes);
    reader.i64()?;
    let row_count = reader.count()?;
    let pool_count = reader.count()?;
    let data_offset = reader.count()?;
    let row_size = data_offset.checked_div(row_count).unwrap_or(0);
    let mut rows = Vec::with_capacity(row_count);
    for _ in 0..row_count {
        rows.push(reader.i64()?);
    }
    let row_base = reader.position;
    reader.seek(
        row_base
            .checked_add(data_offset)
            .context("table data offset overflow")?,
    )?;
    let pools = Pools::parse(&mut reader, pool_count, localization)?;
    let mut output = BTreeMap::new();
    for (index, key) in rows.into_iter().enumerate() {
        let start = row_base
            .checked_add(index * row_size)
            .context("row offset overflow")?;
        let mut row = Reader::at(bytes, start)?;
        let mut used = 0;
        let mut object = Map::new();
        for field in fields.iter().filter(|field| field.name != "Key") {
            let size = field.kind.inline_size();
            if used + size > row_size {
                break;
            }
            used += size;
            object.insert(field.name.clone(), pools.read_field(&mut row, &field.kind)?);
        }
        output.insert(key.to_string(), Value::Object(object));
    }
    Ok(serde_json::to_value(output)?)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }
    fn at(bytes: &'a [u8], position: usize) -> Result<Self> {
        let mut r = Self::new(bytes);
        r.seek(position)?;
        Ok(r)
    }
    fn bytes(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(length)
            .context("offset overflow")?;
        let value = self
            .bytes
            .get(self.position..end)
            .context("truncated data")?;
        self.position = end;
        Ok(value)
    }
    fn seek(&mut self, position: usize) -> Result<()> {
        if position > self.bytes.len() {
            bail!("offset outside data");
        }
        self.position = position;
        Ok(())
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self
            .bytes
            .get(self.position..)
            .and_then(<[u8]>::first_chunk)
            .context("truncated data")?;
        self.position += N;
        Ok(*bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        let [byte] = self.fixed()?;
        Ok(byte)
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.fixed()?))
    }
    fn count(&mut self) -> Result<usize> {
        usize::try_from(self.i32()?).context("negative count")
    }
    fn dotnet_string(&mut self) -> Result<String> {
        let length = self.seven_bit()?;
        Ok(std::str::from_utf8(self.bytes(length)?)?.to_owned())
    }
    fn seven_bit(&mut self) -> Result<usize> {
        let mut result = 0usize;
        for shift in (0..35).step_by(7) {
            let byte = self.u8()?;
            result |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
        bail!("invalid 7-bit integer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::FieldKind;
    use rstest::rstest;
    use serde_json::json;

    fn table_bytes(rows: &[(i64, &[u8])], pools: &[(i32, &[u8])]) -> Vec<u8> {
        let data_size = rows.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        let mut table = Vec::new();
        table.extend(0_i64.to_le_bytes());
        for count in [rows.len(), pools.len(), data_size] {
            table.extend(i32::try_from(count).unwrap().to_le_bytes());
        }
        for (key, _) in rows {
            table.extend(key.to_le_bytes());
        }
        for (_, bytes) in rows {
            table.extend_from_slice(bytes);
        }
        for (kind, bytes) in pools {
            table.extend(kind.to_le_bytes());
            table.extend(i32::try_from(bytes.len()).unwrap().to_le_bytes());
            table.extend_from_slice(bytes);
        }
        table
    }

    #[test]
    fn decodes_rows_with_inline_and_localized_strings() {
        let translated = "한".repeat(64);
        let mut localization = Vec::new();
        for word in [1_i32, 99, 0, 1] {
            localization.extend(word.to_le_bytes());
        }
        localization.extend([0xc0, 0x01]); // 192 UTF-8 bytes as a .NET 7-bit length.
        localization.extend_from_slice(translated.as_bytes());
        localization.extend([0; 8]);
        let localization = Localization::parse(&localization).unwrap();

        let row = |flag: u8, value: i32, string_index: i32| {
            let mut data = vec![flag];
            data.extend(value.to_le_bytes());
            for coordinate in [1.0_f32, 2.0, 3.0] {
                data.extend(coordinate.to_le_bytes());
            }
            data.extend(string_index.to_le_bytes());
            data
        };
        let table = table_bytes(
            &[(42, &row(1, 7, 0)), (12, &row(0, 9, 99))],
            &[(6, b"\x03\x00abc")],
        );
        let fields = [
            ("Key", FieldKind::I64),
            ("Active", FieldKind::Bool),
            ("Value", FieldKind::I32),
            ("Position", FieldKind::Vector3),
            ("Name", FieldKind::String),
            ("Trailing", FieldKind::Bool),
        ]
        .map(|(name, kind)| Field {
            name: name.into(),
            kind,
        });

        let value = parse(&table, &fields, &localization).unwrap();
        assert_eq!(
            value,
            json!({
                "42": { "Active": true, "Value": 7, "Position": { "x": 1.0, "y": 2.0, "z": 3.0 }, "Name": "abc" },
                "12": { "Active": false, "Value": 9, "Position": { "x": 1.0, "y": 2.0, "z": 3.0 }, "Name": translated }
            })
        );
    }

    #[rstest]
    #[case::inline(FieldKind::StringTable, "inline")]
    #[case::localized(FieldKind::MlStringTable, "localized")]
    fn decodes_nested_strings_from_the_selected_source(
        #[case] kind: FieldKind,
        #[case] expected: &str,
    ) {
        let mut localization = Vec::new();
        for word in [1_i32, 0, 0, 1] {
            localization.extend(word.to_le_bytes());
        }
        localization.extend(b"\x09localized");
        localization.extend([0; 8]);
        let localization = Localization::parse(&localization).unwrap();

        // The outer array at offset 8 references the inner array at offset 2.
        let mut offsets = vec![0; 2];
        for index in [0_i32, 2] {
            offsets.extend(1_i16.to_le_bytes());
            offsets.extend(index.to_le_bytes());
        }
        let table = table_bytes(
            &[(42, &8_i32.to_le_bytes())],
            &[(1, &offsets), (6, b"\x06\x00inline")],
        );
        let fields = [Field {
            name: "Words".into(),
            kind,
        }];

        assert_eq!(
            parse(&table, &fields, &localization).unwrap(),
            json!({"42": {"Words": [[expected]]}})
        );
    }

    #[rstest]
    #[case::header(vec![0; 11], "truncated data")]
    #[case::row_key(table_bytes(&[(42, &[])], &[])[..25].to_vec(), "truncated data")]
    #[case::row_data(table_bytes(&[(42, &[0; 4])], &[])[..31].to_vec(), "offset outside data")]
    #[case::pool(table_bytes(&[], &[(6, b"abc")])[..30].to_vec(), "truncated data")]
    fn rejects_truncated_tables(#[case] table: Vec<u8>, #[case] expected: &str) {
        let localization = Localization::parse(&[0; 16]).unwrap();

        let error = parse(&table, &[], &localization).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}
