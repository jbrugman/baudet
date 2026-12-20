//! Provider configuration, model listing and endpoint discovery.

pub mod discovery;
pub mod listing;

pub use discovery::{
    discover, judge_probe, likely_chat_model, scan, Discovery, Protocol, ScanOutcome, CHAT_COMPLETIONS_PATH,
    PROBE_TIMEOUT, RESPONSES_PATH,
};
pub use listing::{ListingError, Model, Provider, LISTING_TIMEOUT};
