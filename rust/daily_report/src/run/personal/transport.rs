use crate::{
    evidence::require_permission,
    model::transport::{HttpResponse, ModelTransport, TransportFailure},
    processing_cache::check_deadline,
    reports::personal::Selection,
    run::app::App,
    ReportError,
};
use std::time::{Duration, Instant};

pub(super) struct PersonalTransport<'a> {
    pub(super) app: &'a App,
    pub(super) selection: Selection,
    pub(super) snapshot_bytes: u64,
    pub(super) deadline: Instant,
}

impl ModelTransport for PersonalTransport<'_> {
    fn prepare(&self) -> Result<(), ReportError> {
        check_deadline(self.deadline)?;
        require_permission(Some(&self.app.config), self.selection.sources())?;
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
        require_permission(Some(&self.app.config), self.selection.sources())
    }
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure> {
        self.app.transport.send(request, timeout)
    }
}
