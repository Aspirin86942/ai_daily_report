pub use crate::infra::json::{canonical_json, digest, valid_hash};
#[cfg(test)]
use crate::infra::json::{
    frozen_number, frozen_report_json, read_frozen_report_json, FROZEN_NUMBER,
};
use crate::{
    infra::{
        fs::{reject_redirects, temporary_file, write_immutable_file},
        json::{decode_frozen_json, valid_run_id},
    },
    processing_cache::{write_reservation_bytes, CacheQuota, CacheReservation},
    types::{parse_snapshot_filename, snapshot_relative_path},
    ReportError,
};
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use std::{
    fs::{self, File},
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex},
};

const REDIRECTED: &str = "SNAPSHOT_PATH_REDIRECTED";

pub(crate) const PERSONAL_INPUT: &str = "personal-input";
pub(crate) const PERSONAL_MATERIALS: &str = "personal-materials";
pub(crate) const PERSONAL_KINDS: [&str; 2] = [PERSONAL_INPUT, PERSONAL_MATERIALS];
const MODEL_REQUEST: &str = "model-request";
const MODEL_PLAN: &str = "model-plan";
const MODEL_RESPONSE: &str = "model-response";

pub(crate) fn snapshot_exists(path: &std::path::Path) -> Result<bool, ReportError> {
    match crate::infra::fs::checked_metadata(path, REDIRECTED)? {
        Some(info) if !info.is_file() => Err(ReportError::new(
            "SNAPSHOT_PATH_INVALID",
            "快照路径不是普通文件",
        )),
        info => Ok(info.is_some()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRef {
    pub path: String,
    pub sha256: String,
}

impl SnapshotRef {
    fn for_bytes(run: &str, kind: &str, bytes: &[u8]) -> Self {
        let sha256 = digest(bytes);
        Self {
            path: snapshot_relative_path(run, kind, &sha256),
            sha256,
        }
    }

    fn parts(&self) -> Option<(&str, &str, &str)> {
        let (run, filename) = self.path.split_once('/')?;
        let (kind, hash) = parse_snapshot_filename(filename)?;
        valid_run_id(run).then_some((run, kind, hash))
    }

    pub(crate) fn matches_kind(&self, run_id: &str, kind: &str) -> bool {
        self.parts() == Some((run_id, kind, &self.sha256))
    }
}

pub(crate) fn frozen_version(bytes: &[u8]) -> Option<u32> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    serde_json::from_slice::<Version>(bytes)
        .ok()
        .map(|v| v.version)
}

pub struct SnapshotStore {
    pub root: PathBuf,
    max_bytes: u64,
    max_file_bytes: u64,
    write_lock: Mutex<()>,
    quota: Option<Arc<CacheQuota>>,
}

const RESPONSE_RESERVATION_BYTES: u64 =
    write_reservation_bytes(crate::types::MAX_HTTP_RESPONSE_BYTES as u64);

pub(crate) struct ModelSnapshots<'a> {
    store: &'a SnapshotStore,
    run: &'a str,
    pub request: SnapshotRef,
    pub revision: SnapshotRef,
    request_bytes: &'a [u8],
    plan_bytes: &'a [u8],
    capacity: Option<CacheReservation>,
}

impl ModelSnapshots<'_> {
    pub fn verified_request(&self) -> Result<&[u8], ReportError> {
        self.store.verify(&self.request, self.request_bytes)?;
        self.store.verify(&self.revision, self.plan_bytes)?;
        Ok(self.request_bytes)
    }

    pub fn save_response(mut self, bytes: &[u8]) -> Result<SnapshotRef, ReportError> {
        let response = SnapshotRef::for_bytes(self.run, MODEL_RESPONSE, bytes);
        self.store
            .install(&response, bytes, self.capacity.as_mut())?;
        self.store.verify(&response, bytes)?;
        Ok(response)
    }
}

impl SnapshotStore {
    /// Open saved snapshots without creating directories or pruning content.
    pub(crate) fn retained(root: PathBuf, max_bytes: u64) -> Result<Self, ReportError> {
        let root = std::path::absolute(root)?;
        reject_redirects(&root, REDIRECTED)?;
        Ok(Self {
            root,
            max_bytes,
            max_file_bytes: max_bytes.min(512 * 1024 * 1024),
            write_lock: Mutex::new(()),
            quota: None,
        })
    }
    pub fn new(root: PathBuf, max_bytes: u64) -> Result<Self, ReportError> {
        let mut store = Self::retained(root, max_bytes)?;
        fs::create_dir_all(&store.root)?;
        store.root = fs::canonicalize(store.root)?;
        Ok(store)
    }
    pub fn with_quota(
        root: PathBuf,
        max_bytes: u64,
        quota: Arc<CacheQuota>,
    ) -> Result<Self, ReportError> {
        let mut store = Self::new(root, max_bytes)?;
        store.quota = Some(quota);
        Ok(store)
    }

    pub(crate) fn stage_model<'a>(
        &'a self,
        run: &'a str,
        request_bytes: &'a [u8],
        plan_bytes: &'a [u8],
        prepare: impl FnOnce() -> Result<(), ReportError>,
    ) -> Result<ModelSnapshots<'a>, ReportError> {
        let request = SnapshotRef::for_bytes(run, MODEL_REQUEST, request_bytes);
        let revision = SnapshotRef::for_bytes(run, MODEL_PLAN, plan_bytes);
        // The reply hash is unknown, but its path has the same encoded length.
        let response = snapshot_relative_path(run, MODEL_RESPONSE, &request.sha256);
        let response_path = self.root.join(response);
        let inputs = [(&request, request_bytes), (&revision, plan_bytes)];
        let mut capacity = if let Some(quota) = &self.quota {
            let mut missing = Vec::new();
            let mut retained = 0;
            let mut peak = 0;
            for (reference, bytes) in inputs {
                let Some(path) = self.missing_path(reference, bytes)? else {
                    continue;
                };
                missing.push(path);
                let size = bytes.len() as u64;
                peak = peak.max(retained + write_reservation_bytes(size));
                retained += size;
            }
            let mut held = quota.reserve(peak.max(retained + RESPONSE_RESERVATION_BYTES))?;
            held.reserve_ledger(&missing, &response_path)?;
            Some(held)
        } else {
            None
        };
        prepare()?;
        for (reference, bytes) in inputs {
            self.install(reference, bytes, capacity.as_mut())?;
        }
        if let Some(held) = &mut capacity {
            held.reserve_ledger(&[], &response_path)?;
            held.shrink_to(RESPONSE_RESERVATION_BYTES)?;
        }
        Ok(ModelSnapshots {
            store: self,
            run,
            request,
            revision,
            request_bytes,
            plan_bytes,
            capacity,
        })
    }

    fn resolve(&self, reference: &SnapshotRef) -> Result<PathBuf, ReportError> {
        let (_, _, hash) = reference
            .parts()
            .ok_or_else(|| ReportError::new("SNAPSHOT_PATH_INVALID", "无效快照路径"))?;
        if hash != reference.sha256 {
            return Err(ReportError::new(
                "SNAPSHOT_HASH_MISMATCH",
                "快照文件名与引用哈希不符",
            ));
        }
        let path = self.root.join(&reference.path);
        reject_redirects(&path, REDIRECTED)?;
        Ok(path)
    }

    pub fn total_bytes(&self) -> Result<u64, ReportError> {
        let mut total = 0u64;
        for entry in walkdir::WalkDir::new(&self.root).follow_links(false) {
            let entry =
                entry.map_err(|_| ReportError::new("SNAPSHOT_READ_FAILED", "无法统计快照目录"))?;
            reject_redirects(entry.path(), REDIRECTED)?;
            if entry.file_type().is_file() {
                total += entry
                    .metadata()
                    .map_err(|_| ReportError::new("SNAPSHOT_READ_FAILED", "无法读取快照大小"))?
                    .len();
            }
        }
        Ok(total)
    }

    pub fn put(&self, run: &str, kind: &str, value: &Value) -> Result<SnapshotRef, ReportError> {
        self.put_bytes(run, kind, &canonical_json(value)?)
    }

    pub fn put_bytes(
        &self,
        run: &str,
        kind: &str,
        bytes: &[u8],
    ) -> Result<SnapshotRef, ReportError> {
        let reference = SnapshotRef::for_bytes(run, kind, bytes);
        self.install(&reference, bytes, None)?;
        Ok(reference)
    }

    fn verify(&self, reference: &SnapshotRef, bytes: &[u8]) -> Result<(), ReportError> {
        if let Some(quota) = &self.quota {
            quota.check_snapshot(&self.resolve(reference)?, true)?;
        }
        self.read_checked(reference, Some(bytes)).map(drop)
    }

    fn missing_path(
        &self,
        reference: &SnapshotRef,
        bytes: &[u8],
    ) -> Result<Option<PathBuf>, ReportError> {
        let path = self.resolve(reference)?;
        let exists = path.try_exists()?;
        if let Some(quota) = &self.quota {
            quota.check_snapshot(&path, exists)?;
        }
        if exists {
            self.read_checked(reference, Some(bytes))?;
            return Ok(None);
        }
        if bytes.len() as u64 > self.max_file_bytes
            || self.quota.is_none()
                && self.total_bytes()?.saturating_add(bytes.len() as u64) > self.max_bytes
        {
            return Err(ReportError::new(
                "SNAPSHOT_CAPACITY_EXCEEDED",
                "快照容量达到上限",
            ));
        }
        Ok(Some(path))
    }

    fn install(
        &self,
        reference: &SnapshotRef,
        bytes: &[u8],
        reserved: Option<&mut CacheReservation>,
    ) -> Result<(), ReportError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| ReportError::new("SNAPSHOT_WRITE_FAILED", "快照写入锁不可用"))?;
        // Preflight preceded transport preparation. Check again under the write lock.
        let Some(path) = self.missing_path(reference, bytes)? else {
            return Ok(());
        };
        let verify = |_| self.read_checked(reference, Some(bytes)).map(drop);
        let write =
            |held: &mut CacheReservation| held.write_immutable(&path, bytes, REDIRECTED, verify);
        match (&self.quota, reserved) {
            (_, Some(held)) => write(held),
            (Some(quota), None) => {
                write(&mut quota.reserve(write_reservation_bytes(bytes.len() as u64))?)
            }
            (None, None) => {
                write_immutable_file(&path, bytes, REDIRECTED, temporary_file, verify).map(drop)
            }
        }
    }

    pub fn read_bytes(&self, reference: &SnapshotRef) -> Result<Vec<u8>, ReportError> {
        self.read_checked(reference, None)
    }

    fn read_checked(
        &self,
        reference: &SnapshotRef,
        expected: Option<&[u8]>,
    ) -> Result<Vec<u8>, ReportError> {
        let path = self.resolve(reference)?;
        let limit = expected.map_or(self.max_file_bytes, |data| {
            self.max_file_bytes.min(data.len() as u64)
        });
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => {
                    ReportError::new("SNAPSHOT_MISSING", "快照文件不存在")
                }
                _ => error.into(),
            })?
            .take(limit + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit
            || digest(&bytes) != reference.sha256
            || expected.is_some_and(|data| data != bytes)
        {
            return Err(ReportError::new(
                "SNAPSHOT_HASH_MISMATCH",
                "快照原字节校验失败",
            ));
        }
        Ok(bytes)
    }

    pub fn read(&self, reference: &SnapshotRef) -> Result<Value, ReportError> {
        let bytes = self.read_bytes(reference)?;
        let filename = reference.path.rsplit('/').next().unwrap_or_default();
        // 历史读取按带连字符的前缀选解码器。续跑与回滚仍须精确核对种类、运行和哈希。
        let has_prefix = |kind: &str| {
            filename
                .strip_prefix(kind)
                .is_some_and(|tail| tail.starts_with('-'))
        };
        let frozen = if has_prefix(MODEL_PLAN) {
            matches!(frozen_version(&bytes), Some(6..=8))
        } else if PERSONAL_KINDS.into_iter().any(has_prefix) {
            matches!(frozen_version(&bytes), Some(5..=7))
        } else {
            false
        };
        if frozen {
            return decode_frozen_json(serde_json::from_slice::<&RawValue>(&bytes)?, 0);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| ReportError::new("SNAPSHOT_JSON_INVALID", "快照 JSON 无效"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filename_grammar_and_reference_match_run_kind_and_hash() {
        let run = "a".repeat(32);
        let sha = "b".repeat(64);
        let kind = "personal-materials_v2";
        let name = format!("{kind}-{sha}.json");
        let mut reference = SnapshotRef {
            path: snapshot_relative_path(&run, kind, &sha),
            sha256: sha.clone(),
        };
        assert_eq!(reference.path, format!("{run}/{name}"));
        assert_eq!(parse_snapshot_filename(&name), Some((kind, sha.as_str())));
        assert!(reference.matches_kind(&run, kind));
        assert!(!reference.matches_kind(&"c".repeat(32), kind));
        assert!(!reference.matches_kind(&run, "personal"));
        reference.sha256 = "c".repeat(64);
        assert!(!reference.matches_kind(&run, kind));
        for name in [
            format!("1kind-{sha}.json"),
            format!("a/b-{sha}.json"),
            format!("kind-{sha}.json.tmp"),
            "kind-deadbeef.json".into(),
        ] {
            assert_eq!(parse_snapshot_filename(&name), None);
        }
    }

    #[test]
    fn model_checkpoints_keep_their_original_names_and_exact_hashes() {
        let directory = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(directory.path().to_owned(), 1024 * 1024).unwrap();
        let run = crate::types::new_run_id();
        let staged = store
            .stage_model(&run, b"request", b"plan", || Ok(()))
            .unwrap();
        let check = |reference: &SnapshotRef, kind: &str, bytes: &[u8]| {
            let sha = digest(bytes);
            assert_eq!(reference.path, format!("{run}/{kind}-{sha}.json"));
            assert_eq!(reference.sha256, sha);
            assert_eq!(store.read_bytes(reference).unwrap(), bytes);
        };
        check(&staged.request, "model-request", b"request");
        check(&staged.revision, "model-plan", b"plan");
        check(
            &staged.save_response(b"reply").unwrap(),
            "model-response",
            b"reply",
        );
    }

    #[test]
    fn frozen_decoding_matches_historical_prefixes_and_version_windows() {
        let directory = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(directory.path().to_owned(), 1024 * 1024).unwrap();
        let run = crate::types::new_run_id();
        for (kind, window) in [
            ("personal-input", Some(5..=7)),
            ("personal-materials", Some(5..=7)),
            ("personal-input-archived", Some(5..=7)),
            ("personal-materials--", Some(5..=7)),
            ("model-plan", Some(6..=8)),
            ("model-plan-v2", Some(6..=8)),
            ("model-request", None),
            ("model-response", None),
            ("model-planner", None),
            ("personal-materials_v2", None),
            ("personal-inputs", None),
        ] {
            for version in 4..=9 {
                // 冻结 JSON 转义以空字符开头的用户键，普通 JSON 则保留原键。
                let raw = format!(r#"{{"version":{version},"\u0000key":1}}"#);
                let reference = store.put_bytes(&run, kind, raw.as_bytes()).unwrap();
                let value = store.read(&reference).unwrap();
                let key = if window
                    .as_ref()
                    .is_some_and(|range| range.contains(&version))
                {
                    "\0\0key"
                } else {
                    "\0key"
                };
                assert_eq!(value[key], 1, "{kind} v{version}");
            }
        }
    }

    #[test]
    fn historical_number_boundaries_keep_json_tokens_and_template_types() {
        for (raw, json, canonical, rendered, kind) in [
            (
                "18446744073709551615",
                "18446744073709551615",
                "18446744073709551615",
                "18446744073709551615",
                "number",
            ),
            (
                "18446744073709551616",
                "18446744073709551616",
                "18446744073709551616",
                "18446744073709551616",
                "string",
            ),
            (
                "18446744073709551617",
                "18446744073709551617",
                "18446744073709551617",
                "18446744073709551617",
                "string",
            ),
            (
                "-9223372036854775809",
                "-9223372036854775809",
                "-9223372036854775809",
                "-9223372036854775809",
                "string",
            ),
            ("0.12500", "0.12500", "0.125", "0.125", "number"),
            ("1E05", "1e+05", "100000.0", "100000.0", "number"),
            ("-0.00", "-0.00", "-0.0", "-0.0", "number"),
            ("-0", "0", "0", "0", "number"),
            ("null", "null", "null", "None", "none"),
            ("1E4096", "1e+4096", "1e+4096", "1e+4096", "string"),
            ("1E-07", "1e-07", "1e-07", "0.0000001", "number"),
        ] {
            let value = read_frozen_report_json(raw).unwrap();
            assert_eq!(frozen_report_json(&value).unwrap(), json, "{raw}");
            assert_eq!(
                canonical_json(&value).unwrap(),
                canonical.as_bytes(),
                "{raw}"
            );
            let template = crate::reports::template_value(&value);
            assert_eq!(template.to_string(), rendered, "{raw}");
            assert_eq!(template.kind().to_string(), kind, "{raw}");
        }
    }

    #[test]
    fn historical_user_objects_round_trip_without_becoming_number_tags() {
        let raw = r#"{"\u0000ai_daily_report::frozen_number":"18446744073709551617"}"#;
        let report = read_frozen_report_json(raw).unwrap();
        assert!(frozen_number(&report).is_none());
        assert_eq!(frozen_report_json(&report).unwrap(), raw);
        assert_eq!(canonical_json(&report).unwrap(), raw.as_bytes());
        let view = crate::reports::template_value(&report);
        assert_eq!(view.kind().to_string(), "map");
        let rendered = crate::reports::environment()
            .render_str(
                "{{ report[key] }}",
                minijinja::context! { report => view, key => FROZEN_NUMBER },
            )
            .unwrap();
        assert_eq!(rendered, "18446744073709551617");
    }

    #[test]
    fn historical_json_numbers_survive_snapshot_template_and_hash() {
        let directory = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(directory.path().to_path_buf(), 1024 * 1024).unwrap();
        let run = crate::types::new_run_id();
        let raw = br#"{"version":6,"request":{"giant":18446744073709551616001,"negative":-9223372036854775809,"decimal":0.12500,"exponent":1E-07,"negative_zero":-0.0,"bare_zero":-0,"none":null,"overflow":1E4096}}"#;
        let snapshot = store.put_bytes(&run, "model-plan", raw).unwrap();
        let value = store.read(&snapshot).unwrap();
        let expected = br#"{"request":{"bare_zero":0,"decimal":0.125,"exponent":1e-07,"giant":18446744073709551616001,"negative":-9223372036854775809,"negative_zero":-0.0,"none":null,"overflow":1e+4096},"version":6}"#;
        let canonical = canonical_json(&value).unwrap();
        assert_eq!(canonical, expected);
        assert_eq!(
            digest(&canonical),
            "ff873de204f63a747a452da825aceb302f4ade41aa26648a2fdf5411c051fb59"
        );
        assert_eq!(store.read_bytes(&snapshot).unwrap(), raw);

        let request = crate::reports::template_value(&value["request"]);
        let rendered = crate::reports::environment()
            .render_str(
                "{{v.giant}}|{{v.negative}}|{{v.decimal}}|{{v.exponent}}|{{v.negative_zero}}|{{v.bare_zero}}|{{v.none}}|{{v.overflow}}",
                minijinja::context! { v => request },
            )
            .unwrap();
        assert_eq!(
            rendered,
            "18446744073709551616001|-9223372036854775809|0.125|0.0000001|-0.0|0|None|1e+4096"
        );
        let serialized = frozen_report_json(&value).unwrap();
        assert!(serialized.contains("\"giant\":18446744073709551616001"));
        assert!(serialized.contains("\"decimal\":0.12500"));
        assert!(serialized.contains("\"overflow\":1e+4096"));
        assert_eq!(
            frozen_number(&read_frozen_report_json(&serialized).unwrap()["request"]["overflow"]),
            Some("1e+4096")
        );
        assert_eq!(
            canonical_json(
                &decode_frozen_json(serde_json::from_str(&serialized).unwrap(), 0).unwrap()
            )
            .unwrap(),
            expected
        );
    }

    #[test]
    fn large_input_round_trips_without_bypassing_total_capacity_or_hashes() {
        let directory = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(directory.path().to_path_buf(), 16 * 1024 * 1024).unwrap();
        let run = crate::types::new_run_id();
        let input = json!({"text": "a".repeat(9 * 1024 * 1024)});
        let reference = store.put(&run, "input", &input).unwrap();
        assert_eq!(store.read(&reference).unwrap(), input);
        assert_eq!(
            store.put(&run, "another-input", &input).unwrap_err().code,
            "SNAPSHOT_CAPACITY_EXCEEDED"
        );
        fs::write(store.root.join(&reference.path), b"{}").unwrap();
        assert!(store.read(&reference).is_err());
    }
}
