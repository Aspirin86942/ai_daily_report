pub use super::schema::ArchiveSettings;
use crate::ReportError;

impl ArchiveSettings {
    pub fn validate(&self) -> Result<(), ReportError> {
        if self.model_ignored_prefixes.iter().any(|prefix| {
            prefix.is_empty() || prefix.len() > 128 || prefix.contains(['/', '\\', '\r', '\n'])
        }) || self.worker_memory_mib != 512
            || !(1..=300).contains(&self.parse_seconds)
            || !(1..=512).contains(&self.max_input_mib)
            || !(1..=256).contains(&self.max_output_mib)
        {
            return Err(ReportError::new(
                "ARCHIVE_CONFIG_INVALID",
                "Invalid retained evidence settings",
            ));
        }
        Ok(())
    }
}
