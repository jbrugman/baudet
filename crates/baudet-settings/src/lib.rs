//! Persistent settings and provider configuration.

pub mod config;
pub mod store;

pub use config::{
    Settings, DEFAULT_KEY_ENV_VAR, DEFAULT_MAX_PARALLEL_TURNS, DEFAULT_MAX_TOOL_ITERATIONS, DEFAULT_SYSTEM_PROMPT,
};
pub use store::{ReadOutcome, SettingsFile, WriteError};
