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
