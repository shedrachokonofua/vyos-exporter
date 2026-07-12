//! Source adapter layer interfaces and error types.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::time::Duration;

use crate::error::ErrorClass;

pub mod fixtures;
pub mod local;
pub mod operations;

use operations::Operation;

/// Payload returned by a successful source read.
#[derive(Debug, Clone)]
pub struct SourcePayload {
    pub bytes: Vec<u8>,
    pub op_name: &'static str,
    pub started_at: DateTime<Utc>,
    pub duration: Duration,
}

/// Errors originating from the source execution layer.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SourceError {
    #[error("Source execution timeout after {0:?}")]
    Timeout(Duration),

    #[error("Permission denied: {0}")]
    Permission(String),

    #[error("Source not found: {0}")]
    NotFound(String),

    #[error("Command exited with non-zero code: {code}")]
    Exit { code: i32 },

    #[error("Source output size limit exceeded")]
    TooLarge,

    #[error("I/O error: {0}")]
    Io(String),
}

impl SourceError {
    /// Maps the source error to the bounded ErrorClass vocabulary.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Timeout(_) => ErrorClass::Timeout,
            Self::Permission(_) => ErrorClass::Permission,
            Self::NotFound(_) => ErrorClass::SourceUnavailable,
            Self::Exit { .. } => ErrorClass::CommandFailed,
            Self::TooLarge => ErrorClass::Parse,
            Self::Io(_) => ErrorClass::Io,
        }
    }
}

/// Abstract runner for executing local commands or reading local files.
#[async_trait]
pub trait SourceRunner: Send + Sync + 'static {
    async fn run(
        &self,
        op: &'static Operation,
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError>;
    async fn run_with_args(
        &self,
        op: &'static Operation,
        args: &[String],
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError>;
}
