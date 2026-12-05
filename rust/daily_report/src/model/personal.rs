mod bounded;
mod planner;
pub(super) mod step;
pub(super) mod validation;

pub use super::runner::generate;
use crate::reports::personal::{DAILY_COMPACT_PROMPT, DAILY_PROMPT};
pub(crate) use bounded::{PersonalPrompts, PublicationRules};
pub use planner::prepare_detailed_scan;
pub(crate) use planner::prepare_scan;
pub(crate) use step::legacy_compaction_prompt;
pub use step::{PersonalOutput, SCAN_PROMPT_DETAILED};
pub(crate) use validation::{omit_lowest_priority, source_priorities};

pub const SCAN_PROMPT_V9: &str = DAILY_PROMPT.1;
pub const COMPACT_PROMPT_V8: &str = DAILY_COMPACT_PROMPT.1;
