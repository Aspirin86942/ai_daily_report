//! Serialized records retained for historical model job evidence.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobContext {
    pub job_id: String,
    // Keep retained snapshot bytes stable without applying former quota fields.
    // New jobs leave these fields absent, including formerly nullable fields.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "legacy_field"
    )]
    tokens_limit: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "legacy_field"
    )]
    calls_limit: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "legacy_field"
    )]
    cost_limit_microunits: Option<Value>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "legacy_field"
    )]
    revision_sha256: Option<Value>,
}

fn legacy_field<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl JobContext {
    pub fn new(job_id: String) -> Self {
        Self {
            job_id,
            tokens_limit: None,
            calls_limit: None,
            cost_limit_microunits: None,
            revision_sha256: None,
        }
    }
}
