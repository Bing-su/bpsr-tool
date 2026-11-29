use anyhow::{Context, Result};
use clap::ValueEnum;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub(crate) enum ZtableFormat {
    JsonPretty,
    Json,
    JsonArray,
    Ndjson,
}

impl ZtableFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::JsonPretty | Self::Json | Self::JsonArray => "json",
            Self::Ndjson => "ndjson",
        }
    }
    pub(crate) fn serialize(self, value: &Value) -> Result<Vec<u8>> {
        match self {
            Self::JsonPretty => Ok(serde_json::to_vec_pretty(value)?),
            Self::Json => Ok(serde_json::to_vec(value)?),
            Self::JsonArray => Ok(serde_json::to_vec(
                &value
                    .as_object()
                    .context("ZTable is not an object")?
                    .values()
                    .collect::<Vec<_>>(),
            )?),
            Self::Ndjson => {
                let mut output = Vec::new();
                for row in value
                    .as_object()
                    .context("ZTable is not an object")?
                    .values()
                {
                    serde_json::to_writer(
                        &mut output,
                        row.as_object().context("ZTable row is not an object")?,
                    )?;
                    output.push(b'\n');
                }
                Ok(output)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ZtableFormat::*, *};
    use rstest::rstest;
    use serde_json::json;

    #[rstest]
    #[case::pretty(
        JsonPretty,
        "json",
        r#"{
  "42": {
    "Id": 42,
    "Value": 7
  },
  "84": {
    "Id": 84,
    "Nested": [
      1,
      2
    ]
  }
}"#
    )]
    #[case::compact(
        Json,
        "json",
        r#"{"42":{"Id":42,"Value":7},"84":{"Id":84,"Nested":[1,2]}}"#
    )]
    #[case::array(JsonArray, "json", r#"[{"Id":42,"Value":7},{"Id":84,"Nested":[1,2]}]"#)]
    #[case::ndjson(
        Ndjson,
        "ndjson",
        "{\"Id\":42,\"Value\":7}\n{\"Id\":84,\"Nested\":[1,2]}\n"
    )]
    fn serializes_rows_in_key_order(
        #[case] format: ZtableFormat,
        #[case] extension: &str,
        #[case] expected: &str,
    ) {
        let value = json!({
            "84": {"Id": 84, "Nested": [1, 2]},
            "42": {"Id": 42, "Value": 7}
        });

        assert_eq!(format.extension(), extension);
        assert_eq!(format.serialize(&value).unwrap(), expected.as_bytes());
    }

    #[rstest]
    #[case::pretty(JsonPretty, "{}")]
    #[case::compact(Json, "{}")]
    #[case::array(JsonArray, "[]")]
    #[case::ndjson(Ndjson, "")]
    fn serializes_empty_tables(#[case] format: ZtableFormat, #[case] expected: &str) {
        assert_eq!(format.serialize(&json!({})).unwrap(), expected.as_bytes());
    }

    #[rstest]
    #[case::array_table(JsonArray, json!([]), "ZTable is not an object")]
    #[case::ndjson_table(Ndjson, json!([]), "ZTable is not an object")]
    #[case::ndjson_row(Ndjson, json!({"42": null}), "ZTable row is not an object")]
    fn rejects_invalid_row_output(
        #[case] format: ZtableFormat,
        #[case] value: Value,
        #[case] expected: &str,
    ) {
        assert_eq!(format.serialize(&value).unwrap_err().to_string(), expected);
    }
}
