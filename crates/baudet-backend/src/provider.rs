//! Temporary provider seam for the vertical provider migration.
//!
//! The request and handle types intentionally reuse the existing backend contract
//! until a neutral provider wire contract is introduced. This module does not own
//! transport, tools, sessions, or UI state.

pub use baudet_provider::discovery;
pub use discovery::{
    discover, judge_probe, likely_chat_model, scan, Discovery, Protocol, ScanOutcome, CHAT_COMPLETIONS_PATH,
    PROBE_TIMEOUT, RESPONSES_PATH,
};

use crate::{Backend, BackendError, SendRequest, TurnHandle};
use baudet_core::Turn;
use std::sync::Arc;

/// A narrow provider contract for streaming and one-shot completion.
pub trait Provider: Send + Sync {
    fn stream(&self, request: SendRequest) -> Result<TurnHandle, BackendError>;
    fn complete(&self, system: &str, user_text: &str, max_tokens: u32) -> Result<Turn, BackendError>;
}

/// Adapts an existing [`Backend`] to [`Provider`] while retaining the Backend facade.
pub struct BackendProviderAdapter {
    backend: Arc<dyn Backend>,
}

impl BackendProviderAdapter {
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        Self { backend }
    }
}

impl Provider for BackendProviderAdapter {
    fn stream(&self, request: SendRequest) -> Result<TurnHandle, BackendError> {
        self.backend.send(request)
    }

    fn complete(&self, system: &str, user_text: &str, max_tokens: u32) -> Result<Turn, BackendError> {
        self.backend.complete_once(system, user_text, max_tokens)
    }
}

impl Backend for BackendProviderAdapter {
    fn send(&self, request: SendRequest) -> Result<TurnHandle, BackendError> {
        Provider::stream(self, request)
    }

    fn context_endpoint(&self) -> Option<(&str, &str)> {
        self.backend.context_endpoint()
    }

    fn complete_once(&self, system: &str, user_text: &str, max_tokens: u32) -> Result<Turn, BackendError> {
        Provider::complete(self, system, user_text, max_tokens)
    }

    fn resolve_approval(&self, item_id: &str, decision: baudet_core::ApprovalDecision) {
        self.backend.resolve_approval(item_id, decision);
    }
}
