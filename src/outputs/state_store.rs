//! State store for transition derivation.

use std::path::PathBuf;

/// Persisted state storage for collectors to track changes across cycles.
pub struct StateStore {
    #[allow(dead_code)]
    state_dir: PathBuf,
}

impl StateStore {
    /// Creates a new `StateStore`.
    pub fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }
}
