//! Observation snapshot writer and delivery interface.

use super::delivery_files::WriteRequest;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::SnapshotMeta;
use chrono::{DateTime, Utc};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Errors that can occur during observation snapshot submission.
#[derive(Debug, Clone, thiserror::Error)]
pub enum WriteError {
    #[error("Pipeline write failed: {0}")]
    Failed(String),
    #[error("Observation write timed out after {0:?}")]
    Timeout(Duration),
}

/// Handle to submit observation snapshots to the delivery pipeline.
#[derive(Clone)]
pub struct DeliveryHandle {
    tx: mpsc::Sender<WriteRequest>,
    max_open_duration: Duration,
}

impl DeliveryHandle {
    /// Creates a new `DeliveryHandle`.
    pub fn new(tx: mpsc::Sender<WriteRequest>, max_open_duration: Duration) -> Self {
        Self {
            tx,
            max_open_duration,
        }
    }

    /// Submits a snapshot and its records to the delivery writer.
    pub async fn write_snapshot(
        &self,
        meta: SnapshotMeta,
        records: Vec<ObservationRecord>,
        completed_at: DateTime<Utc>,
    ) -> Result<(), WriteError> {
        let send_fut = async {
            // Reserve a channel permit first to ensure slot capacity is guaranteed
            // before setting the submitted flag.
            let permit = self.tx.reserve().await.map_err(|e| {
                WriteError::Failed(format!("failed to reserve delivery actor capacity: {e}"))
            })?;

            meta.submitted
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let (reply_tx, reply_rx) = oneshot::channel();

            // Send synchronously using the reserved permit
            permit.send(WriteRequest {
                meta,
                records,
                completed_at,
                reply: reply_tx,
            });

            reply_rx
                .await
                .map_err(|e| WriteError::Failed(format!("delivery actor channel dropped: {e}")))?
        };

        match tokio::time::timeout(self.max_open_duration, send_fut).await {
            Ok(res) => res,
            Err(_) => Err(WriteError::Timeout(self.max_open_duration)),
        }
    }
}
