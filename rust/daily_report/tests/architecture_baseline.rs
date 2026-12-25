use ai_daily_report::{
    config::AppConfig,
    snapshots::{canonical_json, digest, valid_hash},
};
use serde_json::json;
use std::{collections::BTreeMap, fs};

#[test]
fn personal_config_fingerprints_are_deterministic_across_refactors() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::write(
        dir.path().join("config/settings.yaml"),
        "paths:\n  work_dir: C:/fixed_baseline_work\nreport:\n  profile: personal\n  notes_dir: C:/fixed_baseline_notes\nscanner:\n  max_workers: 2\nllm:\n  provider: openai\n  model_id: gpt-4o-mini\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    // 使用原来的上限复现旧指纹，并确认新版默认配置仍能恢复它。
    let mut original = config.clone();
    original.scanner.total_max_chars = Some(180_000);
    let normal = original.fingerprint(false).unwrap();
    let recovery = original.fingerprint(true).unwrap();
    assert_ne!(config.fingerprint(false).unwrap(), normal);
    assert_eq!(config.scanner.total_max_chars, Some(1_800_000));
    assert!(valid_hash(&normal));
    assert!(valid_hash(&recovery));
    assert_eq!(
        normal,
        "2fad9c27b7259d17296c475e4218a0a7cad175abd9ecfd872ea24551b36348bd"
    );
    assert_eq!(
        recovery,
        "16f2ce28a7f1f69bc9b4f21065b1c5c1edf779c7a660d3033589aecbce1de6d9"
    );
    assert_ne!(normal, recovery);
    assert!(config.matches_personal_fingerprint(&normal, false).unwrap());
    assert!(config
        .matches_personal_fingerprint(&recovery, true)
        .unwrap());
}

#[test]
fn canonical_json_and_digest_match_baseline_contract() {
    let value = json!({
        "z": 1_000_000_000_000_000_000.0_f64,
        "a": [true, null, "text"],
        "m": {"b": 2, "a": 1}
    });
    let canonical = canonical_json(&value).unwrap();
    let text = std::str::from_utf8(&canonical).unwrap();
    let hash = digest(&canonical);
    assert_eq!(
        text,
        r#"{"a":[true,null,"text"],"m":{"a":1,"b":2},"z":1e+18}"#
    );
    assert_eq!(
        hash,
        "fd02ab6a79fb50debbf9c8d4cc0b19c9caddfe9f5cb0c8e6fb2d35ccaff98cc4"
    );
}
