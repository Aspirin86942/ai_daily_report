use crate::{
    evidence::{denied_sources, permission_denied},
    model::{
        plan::PlannedStep,
        transport::{HttpResponse, ModelTransport, TransportFailure},
    },
    processing_cache::check_deadline,
    reports::personal::Selection,
    run::app::App,
    ReportError,
};
use std::time::{Duration, Instant};

pub(super) struct PersonalTransport<'a> {
    pub(super) app: &'a App,
    pub(super) selection: &'a Selection,
    pub(super) plan: &'a PlannedStep,
    pub(super) snapshot_bytes: u64,
    pub(super) deadline: Instant,
}
impl PersonalTransport<'_> {
    fn check(&self) -> Result<(), ReportError> {
        let sent = self
            .selection
            .sources()
            .filter(|s| self.plan.source_map.get(&s.source_id).is_some());
        if denied_sources(&self.app.config, sent)?.is_empty() {
            Ok(())
        } else {
            Err(permission_denied())
        }
    }
}

impl ModelTransport for PersonalTransport<'_> {
    fn prepare(&self) -> Result<(), ReportError> {
        check_deadline(self.deadline)?;
        self.check()?;
        let session = self
            .app
            .processing
            .as_ref()
            .ok_or_else(|| ReportError::new("PROCESSING_LOCK_REQUIRED", "缺少处理会话"))?;
        // Admission is shared with the writer under the processing lock.
        drop(session.quota.reserve(self.snapshot_bytes)?);
        self.app.transport.prepare()
    }
    fn before_send(&self) -> Result<(), ReportError> {
        self.app.transport.before_send()?;
        self.check()
    }
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure> {
        self.app.transport.send(request, timeout)
    }
}
