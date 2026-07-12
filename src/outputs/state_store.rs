//! Persisted per-collector state for transition-event derivation.
//!
//! Each collector persists the data from its last *complete* snapshot at
//! `state_directory/state/<collector>.json`. On the next cycle the collector
//! loads the previous state and diffs it against the current one to derive
//! transition events (appearances/disappearances/changes).
//!
//! Derivation rule (global, plan §539): transition events are emitted only when
//! a previous state exists, `prev.status == Complete`, AND the current snapshot
//! is complete. Restart (no prev file), failed, or partial snapshots emit no
//! disappearance/appearance events — this store never resurrects phantom state.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use tracing::warn;

use crate::domain::snapshot::SnapshotStatus;

/// Previous-cycle state persisted for one collector.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PrevState<T> {
    pub snapshot_id: String,
    pub completed_at: DateTime<Utc>,
    pub status: SnapshotStatus,
    pub data: T,
}

/// Persisted state storage for collectors to track changes across cycles.
pub struct StateStore {
    state_dir: PathBuf,
}

impl StateStore {
    /// Creates a new `StateStore` rooted at `state_dir` (the
    /// `state_directory/state/` folder created by the runtime).
    pub fn new(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    fn path_for(&self, collector: &str) -> PathBuf {
        self.state_dir.join(format!("{collector}.json"))
    }

    /// Load the previous state for `collector`.
    ///
    /// A missing or corrupt file is not fatal: it returns `None` (after a
    /// `warn` for the corrupt case), which the caller treats as "no prior
    /// state" and therefore suppresses transition derivation for this cycle.
    pub fn load<T: DeserializeOwned>(&self, collector: &str) -> Option<PrevState<T>> {
        let path = self.path_for(collector);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        "state load: unreadable state file {}: {e}; treating as absent",
                        path.display()
                    );
                }
                return None;
            }
        };
        match serde_json::from_slice::<PrevState<T>>(&bytes) {
            Ok(state) => Some(state),
            Err(e) => {
                warn!(
                    "state load: corrupt state file {}: {e}; treating as absent",
                    path.display()
                );
                None
            }
        }
    }

    /// Persist the new state for `collector` durably.
    ///
    /// Writes to a `.tmp` sibling, fsyncs it, then atomically renames over the
    /// destination. Called only after the cycle's sealed observation file is
    /// durably written (plan §539 commit ordering), so a crash between seal and
    /// store re-derives at-least-once rather than losing evidence.
    pub fn store<T: Serialize>(
        &self,
        collector: &str,
        state: &PrevState<T>,
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        let path = self.path_for(collector);
        let tmp_path = self.state_dir.join(format!("{collector}.json.tmp"));

        let bytes = serde_json::to_vec(state)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        write_and_sync(&tmp_path, &bytes)?;
        std::fs::rename(&tmp_path, &path)?;
        sync_dir(&self.state_dir)?;
        Ok(())
    }
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    let dir_file = std::fs::File::open(dir)?;
    rustix::fs::fsync(&dir_file).map_err(std::io::Error::from)
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn store_at(dir: &Path) -> StateStore {
        StateStore::new(dir.to_path_buf())
    }

    fn sample(data: BTreeMap<String, String>) -> PrevState<BTreeMap<String, String>> {
        PrevState {
            snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            completed_at: Utc::now(),
            status: SnapshotStatus::Complete,
            data,
        }
    }

    #[test]
    fn test_missing_state_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let loaded: Option<PrevState<BTreeMap<String, String>>> = store.load("dhcp");
        assert!(loaded.is_none());
    }

    #[test]
    fn test_store_then_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());
        let mut data = BTreeMap::new();
        data.insert("192.168.1.10|aa:bb".to_string(), "active".to_string());
        let state = sample(data.clone());

        store.store("dhcp", &state).unwrap();
        let loaded: PrevState<BTreeMap<String, String>> = store.load("dhcp").unwrap();

        assert_eq!(loaded.snapshot_id, state.snapshot_id);
        assert_eq!(loaded.status, SnapshotStatus::Complete);
        assert_eq!(loaded.data, data);
        // No staging file left behind after the atomic rename.
        assert!(!tmp.path().join("dhcp.json.tmp").exists());
    }

    #[test]
    fn test_corrupt_state_returns_none_not_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("neighbors.json"), b"{ this is not json").unwrap();
        let store = store_at(tmp.path());
        let loaded: Option<PrevState<BTreeMap<String, String>>> = store.load("neighbors");
        assert!(loaded.is_none());
    }

    #[test]
    fn test_store_overwrites_prior_state() {
        let tmp = tempfile::tempdir().unwrap();
        let store = store_at(tmp.path());

        let mut first = BTreeMap::new();
        first.insert("a".to_string(), "1".to_string());
        store.store("lldp", &sample(first)).unwrap();

        let mut second = BTreeMap::new();
        second.insert("b".to_string(), "2".to_string());
        store.store("lldp", &sample(second.clone())).unwrap();

        let loaded: PrevState<BTreeMap<String, String>> = store.load("lldp").unwrap();
        assert_eq!(loaded.data, second);
    }
}
