use serde::{Deserialize, Serialize};

// Each public variant is listed once. Serde independently derives the wire spelling.
macro_rules! diagnostic_enum {
    ($(#[$attr:meta])* pub enum $name:ident { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        $(#[$attr])*
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            #[cfg(test)]
            const ALL: &[Self] = &[$(Self::$variant),+];
        }
    };
}

diagnostic_enum! {
    /// Error code spellings consumed by existing scanner diagnostics and cache records.
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum ErrorCode {
        InvalidRequest => "INVALID_REQUEST",
        ContractVersionMismatch => "CONTRACT_VERSION_MISMATCH",
        WorkDirNotFound => "WORK_DIR_NOT_FOUND",
        WorkDirNotDirectory => "WORK_DIR_NOT_DIRECTORY",
        DiscoveryEntryUnreadable => "DISCOVERY_ENTRY_UNREADABLE",
        FileTooLarge => "FILE_TOO_LARGE",
        ParserStartFailed => "PARSER_START_FAILED",
        ParserTimeout => "PARSER_TIMEOUT",
        ParserInvalidPayload => "PARSER_INVALID_PAYLOAD",
        ParserFailed => "PARSER_FAILED",
        PdfProtected => "PDF_PROTECTED",
        WorkerHandshakeFailed => "WORKER_HANDSHAKE_FAILED",
        WorkerVersionMismatch => "WORKER_VERSION_MISMATCH",
        WorkerBuildChanged => "WORKER_BUILD_CHANGED",
        SourceVersionChanged => "SOURCE_VERSION_CHANGED",
        CacheOpenFailed => "CACHE_OPEN_FAILED",
        CacheWriteFailed => "CACHE_WRITE_FAILED",
        ScanAlreadyRunning => "SCAN_ALREADY_RUNNING",
        RequestInProgress => "REQUEST_IN_PROGRESS",
        RequestIdConflict => "REQUEST_ID_CONFLICT",
        RunNotFound => "RUN_NOT_FOUND",
        RunCorrupt => "RUN_CORRUPT",
        ContextBudgetInvalid => "CONTEXT_BUDGET_INVALID",
        NotImplemented => "NOT_IMPLEMENTED",
        RustCoreCrashed => "RUST_CORE_CRASHED",
        StageDeadlineExhausted => "STAGE_DEADLINE_EXHAUSTED",
        BudgetModelMismatch => "BUDGET_MODEL_MISMATCH",
        ContextFixedSectionsOverBudget => "CONTEXT_FIXED_SECTIONS_OVER_BUDGET",
        ProfileRouteInvariant => "PROFILE_ROUTE_INVARIANT",
        SourceFileLimitExceeded => "SOURCE_FILE_LIMIT_EXCEEDED",
        SourceGuardUnavailable => "SOURCE_GUARD_UNAVAILABLE",
        ScannerDbSchemaMismatch => "SCANNER_DB_SCHEMA_MISMATCH",
        DiagnosticsAggregated => "DIAGNOSTICS_AGGREGATED",
        SnapshotReuseProjectedAsFresh => "SNAPSHOT_REUSE_PROJECTED_AS_FRESH",
        ParseCacheNotApplicableProjectedAsMiss => "PARSE_CACHE_NOT_APPLICABLE_PROJECTED_AS_MISS",
        CacheMissReasonProjectedAsNewFile => "CACHE_MISS_REASON_PROJECTED_AS_NEW_FILE",
        SourceGuardNotProjected => "SOURCE_GUARD_NOT_PROJECTED",
        WorkerRssUnavailable => "WORKER_RSS_UNAVAILABLE",
        InternalError => "INTERNAL_ERROR",
    }
}

diagnostic_enum! {
    #[serde(rename_all = "snake_case")]
    pub enum DiagnosticStage {
        Request => "request",
        Discovery => "discovery",
        Cache => "cache",
        Parse => "parse",
        Context => "context",
        Process => "process",
        Doctor => "doctor",
        Internal => "internal",
    }
}

impl std::str::FromStr for ErrorCode {
    type Err = serde::de::value::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::IntoDeserializer::into_deserializer(text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub error_code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    pub stage: DiagnosticStage,
    pub file_path: Option<String>,
    pub backend: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseStatus {
    Success,
    Error,
    Timeout,
    NotParsed,
}

impl ParseStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Timeout => "timeout",
            Self::NotParsed => "not_parsed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStatus {
    Ok,
    Partial,
    Error,
}

/// The per-round record stored in v4 scan snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefillRoundAudit {
    pub round: u64,
    pub planned_source_count: u64,
    pub plan_sha256: String,
    pub candidate_slots_used: u64,
    pub classification_pages_held: u64,
    pub extraction_slots_used: u64,
    pub reserved_chars: u64,
    pub refunded_chars: u64,
    pub refunded_classification_pages: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_names_match_the_serialized_contract() {
        for &value in ErrorCode::ALL {
            assert_eq!(value.as_str(), serde_json::to_value(value).unwrap());
        }
        for &value in DiagnosticStage::ALL {
            assert_eq!(value.as_str(), serde_json::to_value(value).unwrap());
        }
    }
}
