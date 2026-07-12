//! Fixture source runner implementation for unit and integration testing.

use async_trait::async_trait;
use chrono::Utc;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{SourceError, SourcePayload, SourceRunner};
use crate::sources::operations::Operation;

/// Fixture runner that yields static payloads from directory files or test overrides.
pub struct FixtureRunner {
    root: PathBuf,
    payloads: Mutex<HashMap<String, Vec<u8>>>,
    errors: Mutex<HashMap<String, SourceError>>,
    delays: Mutex<HashMap<String, Duration>>,
}

impl FixtureRunner {
    /// Creates a new `FixtureRunner` pointing to a directory.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            payloads: Mutex::new(HashMap::new()),
            errors: Mutex::new(HashMap::new()),
            delays: Mutex::new(HashMap::new()),
        }
    }

    /// Overrides the payload returned for a specific operation name.
    pub fn with_payload(&self, name: &str, bytes: Vec<u8>) {
        let mut p = self.payloads.lock().unwrap_or_else(|err| err.into_inner());
        p.insert(name.to_string(), bytes);
    }

    /// Injects an error for a specific operation name.
    pub fn with_error(&self, name: &str, error: SourceError) {
        let mut e = self.errors.lock().unwrap_or_else(|err| err.into_inner());
        e.insert(name.to_string(), error);
    }

    /// Injects a delay before executing a specific operation name.
    pub fn with_delay(&self, name: &str, delay: Duration) {
        let mut d = self.delays.lock().unwrap_or_else(|err| err.into_inner());
        d.insert(name.to_string(), delay);
    }

    /// Resets all overrides.
    pub fn reset(&self) {
        self.payloads
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.errors
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.delays
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
    }
}

#[async_trait]
impl SourceRunner for FixtureRunner {
    async fn run(
        &self,
        op: &'static Operation,
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError> {
        self.run_with_args(op, &[], timeout).await
    }

    async fn run_with_args(
        &self,
        op: &'static Operation,
        args: &[String],
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError> {
        let started_at = Utc::now();
        let start_inst = Instant::now();

        // 1. Check delay
        let delay = {
            let d = self.delays.lock().unwrap_or_else(|err| err.into_inner());
            d.get(op.name).copied()
        };
        if let Some(d) = delay {
            if d >= timeout {
                tokio::time::sleep(timeout).await;
                return Err(SourceError::Timeout(timeout));
            } else {
                tokio::time::sleep(d).await;
            }
        }

        // 2. Check error injection
        let error = {
            let e = self.errors.lock().unwrap_or_else(|err| err.into_inner());
            e.get(op.name).cloned()
        };
        if let Some(err) = error {
            return Err(err);
        }

        // 3. Check payload override
        let payload_override = {
            let p = self.payloads.lock().unwrap_or_else(|err| err.into_inner());
            p.get(op.name).cloned()
        };

        let bytes = if let Some(p) = payload_override {
            p
        } else {
            // Find in files
            let name_slug = if args.is_empty() {
                op.name.to_string()
            } else {
                let slug = args
                    .iter()
                    .map(|s| s.replace(['/', '@', '.', ' '], "_"))
                    .collect::<Vec<String>>()
                    .join("_");
                format!("{}.{}", op.name, slug)
            };

            let mut paths_to_try = vec![
                self.root.join(format!("{name_slug}.json")),
                self.root.join(format!("{name_slug}.txt")),
            ];
            if !args.is_empty() {
                paths_to_try.push(self.root.join(format!("{}.json", op.name)));
                paths_to_try.push(self.root.join(format!("{}.txt", op.name)));
            }

            let mut read_bytes = None;
            for path in &paths_to_try {
                if let Ok(b) = tokio::fs::read(path).await {
                    read_bytes = Some(b);
                    break;
                }
            }

            match read_bytes {
                Some(b) => b,
                None => {
                    return Err(SourceError::NotFound(format!(
                        "Fixture not found for {}",
                        op.name
                    )));
                }
            }
        };

        if bytes.len() > op.max_output_bytes {
            return Err(SourceError::TooLarge);
        }

        Ok(SourcePayload {
            bytes,
            op_name: op.name,
            started_at,
            duration: start_inst.elapsed(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::sources::operations::{OpKind, Operation};
    use tempfile::TempDir;

    static TEST_OP: Operation = Operation {
        name: "test_op",
        kind: OpKind::File { path: "" },
        max_output_bytes: 1024,
        parser_version: 1,
        compat: "test",
    };

    #[tokio::test]
    async fn test_fixture_runner_load_file() {
        let temp = TempDir::new().unwrap();
        let file_path = temp.path().join("test_op.json");
        tokio::fs::write(&file_path, b"{\"status\":\"ok\"}")
            .await
            .unwrap();

        let runner = FixtureRunner::new(temp.path().to_path_buf());
        let res = runner.run(&TEST_OP, Duration::from_secs(1)).await.unwrap();
        assert_eq!(res.bytes, b"{\"status\":\"ok\"}");
    }

    #[tokio::test]
    async fn test_fixture_runner_override_payload() {
        let temp = TempDir::new().unwrap();
        let runner = FixtureRunner::new(temp.path().to_path_buf());
        runner.with_payload("test_op", b"override_bytes".to_vec());

        let res = runner.run(&TEST_OP, Duration::from_secs(1)).await.unwrap();
        assert_eq!(res.bytes, b"override_bytes");
    }

    #[tokio::test]
    async fn test_fixture_runner_override_error() {
        let temp = TempDir::new().unwrap();
        let runner = FixtureRunner::new(temp.path().to_path_buf());
        runner.with_error("test_op", SourceError::Permission("denied".to_string()));

        let err = runner
            .run(&TEST_OP, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(err, SourceError::Permission(_)));
    }

    #[tokio::test]
    async fn test_fixture_runner_override_delay_timeout() {
        let temp = TempDir::new().unwrap();
        let runner = FixtureRunner::new(temp.path().to_path_buf());
        runner.with_delay("test_op", Duration::from_millis(50));

        // Under timeout
        let res = runner
            .run(&TEST_OP, Duration::from_millis(10))
            .await
            .unwrap_err();
        assert!(matches!(res, SourceError::Timeout(_)));
    }

    #[tokio::test]
    async fn test_fixture_runner_slug_resolution() {
        let temp = TempDir::new().unwrap();
        let file_path = temp.path().join("test_op.arg1_arg2.json");
        tokio::fs::write(&file_path, b"slugged_data").await.unwrap();

        let runner = FixtureRunner::new(temp.path().to_path_buf());
        let res = runner
            .run_with_args(
                &TEST_OP,
                &["arg1".to_string(), "arg2".to_string()],
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(res.bytes, b"slugged_data");
    }
}
