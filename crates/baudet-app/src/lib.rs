//! Conversation state, turn orchestration, and display-row reduction.

pub mod acp;
pub mod compaction;
pub mod provider;
pub mod reducer;
pub mod session;

pub use baudet_session::SessionError;
pub use reducer::{reduce, Emitter, Rows};
pub use session::{AppState, Sent};
