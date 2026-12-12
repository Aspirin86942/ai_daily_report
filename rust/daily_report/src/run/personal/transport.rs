use crate::{
    evidence::require_permission,
    model::transport::{HttpResponse, ModelTransport, TransportFailure},
    reports::personal::Selection,
    run::app::App,
    ReportError,
};
use std::time::Duration;

pub(super) struct PersonalTransport<'a> {
    pub(super) app: &'a App,
    pub(super) selection: Selection,
}

impl ModelTransport for PersonalTransport<'_> {
    fn check_access(&self) -> Result<(), ReportError> {
        self.app.transport.check_access()?;
        require_permission(Some(&self.app.config), self.selection.sources())
    }
    fn prepare(&self) -> Result<(), ReportError> {
        self.app.transport.prepare()
    }
    fn before_send(&self) -> Result<(), ReportError> {
        self.app.transport.before_send()
    }
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure> {
        self.app.transport.send(request, timeout)
    }
}
