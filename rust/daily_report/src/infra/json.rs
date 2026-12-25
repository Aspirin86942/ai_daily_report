use crate::ReportError;
use serde::{Serialize, Serializer};
use serde_json::{value::RawValue, Map, Number, Value};
use sha2::{Digest, Sha256};

pub fn digest(bytes: &[u8]) -> String {
    daily_parsers::hex(&Sha256::digest(bytes))
}

// 调用方已经按冻结格式排列字段，直接把 JSON 送入散列器，避免为指纹再分配一份大文档。
pub(crate) fn json_digest(encoded: &impl Serialize) -> Result<String, ReportError> {
    struct Writer(Sha256);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer(Sha256::new());
    serde_json::to_writer(&mut writer, encoded)?;
    Ok(daily_parsers::hex(&writer.0.finalize()))
}

pub use daily_parsers::valid_sha256 as valid_hash;

pub(crate) fn valid_run_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// Escape real keys starting with NUL on input. Only an unescaped tag can hold a number.
pub(crate) const FROZEN_NUMBER: &str = "\0ai_daily_report::frozen_number";

pub(crate) fn frozen_json_key(key: &str) -> &str {
    if key.starts_with("\0\0") {
        &key[1..]
    } else {
        key
    }
}

pub(crate) fn frozen_float(text: &str) -> Option<f64> {
    if text.contains(['.', 'e', 'E']) {
        text.parse::<f64>().ok().filter(|value| value.is_finite())
    } else {
        None
    }
}

pub(crate) fn frozen_number(value: &Value) -> Option<&str> {
    frozen_number_token(value).map(|(text, _)| text)
}

fn frozen_number_token(value: &Value) -> Option<(&str, &RawValue)> {
    let map = value.as_object().filter(|map| map.len() == 1)?;
    let text = map.get(FROZEN_NUMBER)?.as_str()?;
    if !text.starts_with(|ch: char| ch == '-' || ch.is_ascii_digit()) {
        return None;
    }
    Some((text, serde_json::from_str(text).ok()?))
}

pub(crate) fn ordinary_json(text: &str) -> bool {
    !text.contains("\\u00") && !text.contains("$serde_json::")
}

pub(crate) fn needs_canonical_encoding(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.is_f64(),
        Value::Array(items) => items.iter().any(needs_canonical_encoding),
        Value::Object(fields) => {
            !fields.keys().is_sorted()
                || fields.contains_key(FROZEN_NUMBER)
                || fields.values().any(needs_canonical_encoding)
        }
        _ => false,
    }
}

fn plain_json(text: &str) -> Option<Value> {
    if !ordinary_json(text) {
        return None;
    }
    let value = serde_json::from_str::<Value>(text).ok()?;
    (!needs_canonical_encoding(&value) || serde_json::to_string(&value).ok()? == text)
        .then_some(value)
}

pub(crate) fn decode_frozen_json(raw: &RawValue, depth: usize) -> Result<Value, ReportError> {
    if depth == 128 {
        return Err(ReportError::new(
            "SNAPSHOT_JSON_INVALID",
            "冻结 JSON 嵌套层数超限",
        ));
    }
    let text = raw.get();
    if depth == 0 {
        if let Some(value) = plain_json(text) {
            return Ok(value);
        }
    }
    match text.as_bytes()[0] {
        b'{' => {
            let fields =
                serde_json::from_str::<std::collections::BTreeMap<String, &RawValue>>(text)?;
            Ok(Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| {
                        let key = if key.starts_with('\0') {
                            format!("\0{key}")
                        } else {
                            key
                        };
                        Ok((key, decode_frozen_json(value, depth + 1)?))
                    })
                    .collect::<Result<Map<_, _>, ReportError>>()?,
            ))
        }
        b'[' => Ok(Value::Array(
            serde_json::from_str::<Vec<&RawValue>>(text)?
                .into_iter()
                .map(|value| decode_frozen_json(value, depth + 1))
                .collect::<Result<_, _>>()?,
        )),
        b'-' | b'0'..=b'9' => {
            if let Ok(number) = text.parse::<u64>() {
                return Ok(Value::from(number));
            }
            if let Ok(number) = text.parse::<i64>() {
                return Ok(Value::from(number));
            }
            // The historical reader used a lowercase exponent with an explicit sign.
            let number = match text.split_once(['e', 'E']) {
                Some((mantissa, exponent)) if !exponent.starts_with(['+', '-']) => {
                    format!("{mantissa}e+{exponent}")
                }
                Some((mantissa, exponent)) => format!("{mantissa}e{exponent}"),
                None => text.to_owned(),
            };
            if let Some(float) = frozen_float(&number).and_then(Number::from_f64) {
                if float.to_string() == number {
                    return Ok(Value::Number(float));
                }
            }
            Ok(Value::Object(Map::from_iter([(
                FROZEN_NUMBER.into(),
                Value::String(number),
            )])))
        }
        _ => Ok(serde_json::from_str(text)?),
    }
}

struct EncodedJson<'a> {
    value: &'a Value,
    canonical: bool,
}

impl<'a> EncodedJson<'a> {
    fn child(&self, value: &'a Value) -> Self {
        Self {
            value,
            canonical: self.canonical,
        }
    }
}

impl<'a> Serialize for EncodedJson<'a> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some((text, raw)) = frozen_number_token(self.value) {
            if self.canonical {
                if let Some(float) = frozen_float(text) {
                    return serialize_canonical_float(float, serializer);
                }
            }
            return raw.serialize(serializer);
        }
        match self.value {
            Value::Array(values) => {
                serializer.collect_seq(values.iter().map(|value| self.child(value)))
            }
            Value::Object(values) => {
                let entry = |(key, value): (&'a String, &'a Value)| {
                    (frozen_json_key(key), self.child(value))
                };
                if self.canonical && !values.keys().is_sorted() {
                    let mut sorted: Vec<_> = values.iter().collect();
                    sorted.sort_unstable_by_key(|(key, _)| *key);
                    serializer.collect_map(sorted.into_iter().map(entry))
                } else {
                    serializer.collect_map(values.iter().map(entry))
                }
            }
            Value::Number(number) if self.canonical && number.is_f64() => {
                let float = number
                    .as_f64()
                    .ok_or_else(|| serde::ser::Error::custom("浮点数超出范围"))?;
                serialize_canonical_float(float, serializer)
            }
            value => value.serialize(serializer),
        }
    }
}

fn serialize_number_token<S: Serializer>(token: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serde_json::from_str::<&RawValue>(token)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

fn serialize_canonical_float<S: Serializer>(number: f64, serializer: S) -> Result<S::Ok, S::Error> {
    if number != 0.0 && (number.abs() < 0.0001 || number.abs() >= 1e16) {
        let exponent_form = format!("{number:e}");
        let (mantissa, exponent) = exponent_form.split_once('e').unwrap();
        let exponent: i32 = exponent.parse().unwrap();
        return serialize_number_token(&format!("{mantissa}e{exponent:+03}"), serializer);
    }
    number.serialize(serializer)
}

pub(crate) fn frozen_report_json(value: &Value) -> Result<String, ReportError> {
    Ok(serde_json::to_string(&EncodedJson {
        value,
        canonical: false,
    })?)
}

pub(crate) fn encode_publication(
    value: &Value,
    input: &str,
    template: &str,
) -> Result<(Box<RawValue>, String), ReportError> {
    // 库内按原数值保存。普通整数报告直接复用已排序的字节，历史数值单独规范化。
    #[derive(Serialize)]
    struct Publication<'a> {
        input: &'a str,
        report: &'a RawValue,
        template: &'a str,
    }
    let stored = serde_json::value::to_raw_value(&EncodedJson {
        value,
        canonical: false,
    })?;
    let canonical = needs_canonical_encoding(value)
        .then(|| canonical_fragment(value))
        .transpose()?;
    let report = canonical.as_deref().unwrap_or(&stored);
    let hash = json_digest(&Publication {
        input,
        report,
        template,
    })?;
    Ok((stored, hash))
}

pub(crate) fn read_frozen_report_json(text: &str) -> Result<Value, ReportError> {
    decode_frozen_json(serde_json::from_str::<&RawValue>(text)?, 0)
}

pub(crate) fn canonical_fragment(value: &Value) -> Result<Box<RawValue>, ReportError> {
    Ok(serde_json::value::to_raw_value(&EncodedJson {
        value,
        canonical: true,
    })?)
}

// 逐条排序并编码，任一条失败都不能产出可提交的半份快照。
pub(crate) struct CanonicalRecords<'a, T>(pub &'a [T]);

impl<T: Serialize> Serialize for CanonicalRecords<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error, SerializeSeq};
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            let value = serde_json::to_value(item).map_err(S::Error::custom)?;
            seq.serialize_element(&EncodedJson {
                value: &value,
                canonical: true,
            })?;
        }
        seq.end()
    }
}

/// Match the existing Python canonical JSON contract. Existing snapshots are
/// always hashed as original bytes and are never rewritten through this function.
pub fn canonical_json(value: &Value) -> Result<Vec<u8>, ReportError> {
    Ok(serde_json::to_vec(&EncodedJson {
        value,
        canonical: true,
    })?)
}

pub fn fingerprint(value: &Value) -> Result<String, ReportError> {
    Ok(digest(&canonical_json(value)?))
}

#[cfg(test)]
mod tests {
    use super::{
        canonical_json, decode_frozen_json, digest, frozen_report_json, plain_json,
        read_frozen_report_json, valid_hash, valid_run_id,
    };

    #[test]
    fn ordinary_reports_keep_the_lossless_number_and_key_contract() {
        for text in [
            r#"{"name":"原文","price":123,"terms":[0,null,true]}"#,
            r#"{"temperature":0.2}"#,
            r#"{"x":-0,"large":18446744073709551616}"#,
            r#"{"x":1e400,"small":1.20E-004}"#,
            r#"{"\u0000ai_daily_report::frozen_number":"1e400"}"#,
            r#"{"$serde_json::private::RawValue":"123"}"#,
            r#"{"\u0024serde_json::private::RawValue":"true"}"#,
            r#"{"code":1,"code":1.00}"#,
        ] {
            let expected = decode_frozen_json(serde_json::from_str(text).unwrap(), 1).unwrap();
            let decoded = read_frozen_report_json(text).unwrap();
            assert_eq!(decoded, expected);
            assert_eq!(
                canonical_json(&decoded).unwrap(),
                canonical_json(&expected).unwrap()
            );
            assert_eq!(
                frozen_report_json(&decoded).unwrap(),
                frozen_report_json(&expected).unwrap()
            );
            let input = "录入\0\"";
            let template = "模板\r\n\\🙂";
            let (stored, hash) = super::encode_publication(&decoded, input, template).unwrap();
            assert_eq!(stored.get(), frozen_report_json(&expected).unwrap());
            let mut publication = serde_json::json!({"input":input, "template":template});
            publication["report"] = expected;
            assert_eq!(hash, super::fingerprint(&publication).unwrap(), "{text}");
        }
        assert!(plain_json(r#"{"temperature":0.2}"#).is_some());
        assert!(plain_json(r#"{"temperature":0.20}"#).is_none());
    }

    #[test]
    fn record_encoding_stops_on_an_invalid_map_key() {
        let good = std::collections::BTreeMap::new();
        let bad = std::collections::BTreeMap::from([((1, 2), "invalid")]);
        let records = [good, bad];
        assert!(serde_json::value::to_raw_value(&super::CanonicalRecords(&records)).is_err());
    }

    #[test]
    fn hex_validators_require_exact_lowercase_lengths() {
        let hash = digest(b"sample");
        assert!(valid_hash(&hash));
        assert!(!valid_hash(&hash.to_ascii_uppercase()));
        assert!(!valid_hash(&hash[..63]));
        assert!(valid_run_id(&hash[..32]));
        assert!(!valid_run_id(&hash));
    }
}
