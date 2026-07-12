//! Observation delivery actor and file writer.

use chrono::{DateTime, SecondsFormat, Utc};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use super::observations::WriteError;
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::SelfMetrics;

/// Request sent to the delivery actor to write a snapshot.
pub struct WriteRequest {
    pub meta: SnapshotMeta,
    pub records: Vec<ObservationRecord>,
    pub completed_at: DateTime<Utc>,
    pub reply: oneshot::Sender<Result<(), WriteError>>,
}

/// Deletion metadata returned by the emergency bounds check.
struct BoundsDeletions {
    pub deleted_files: u64,
    pub lost_records: u64,
    pub oldest_time: Option<DateTime<Utc>>,
    pub newest_time: Option<DateTime<Utc>>,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_delivery_actor(
    mut rx: mpsc::Receiver<WriteRequest>,
    directory: PathBuf,
    staging_suffix: String,
    sealed_suffix: String,
    self_metrics: SelfMetrics,
    emergency_max_bytes: u64,
    emergency_max_age: Duration,
    max_records_per_file: usize,
) {
    let mut ticker = tokio::time::interval(Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut gap_pending = false;
    let mut deleted_files = 0;
    let mut lost_records: u64 = 0;
    let mut oldest_deleted_time: Option<DateTime<Utc>> = None;
    let mut newest_deleted_time: Option<DateTime<Utc>> = None;

    update_inventory_metrics(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;

    loop {
        tokio::select! {
            res = rx.recv() => {
                match res {
                    Some(req) => {
                        // Destructure to avoid partial-move borrow issues
                        let WriteRequest { meta, records, completed_at, reply } = req;

                        // Build final records, prepending gap event if needed
                        let snapshot_records = if gap_pending {
                            let mut final_records = Vec::with_capacity(records.len() + 1);

                            let gap_content = format!("{deleted_files}|{lost_records}");
                            let gap_observation_id = crate::domain::identity::derive_observation_id(
                                &meta.source_instance,
                                "vyos_exporter",
                                "event",
                                &meta.snapshot_id.to_string(),
                                "gap",
                                &gap_content,
                            );

                            let mut attr = serde_json::Map::new();
                            attr.insert("deleted_files".to_string(), serde_json::json!(deleted_files));
                            attr.insert("lost_records".to_string(), serde_json::json!(lost_records));
                            if let Some(t) = oldest_deleted_time {
                                attr.insert("from".to_string(), serde_json::json!(t.to_rfc3339_opts(SecondsFormat::Millis, true)));
                            }
                            if let Some(t) = newest_deleted_time {
                                attr.insert("to".to_string(), serde_json::json!(t.to_rfc3339_opts(SecondsFormat::Millis, true)));
                            }

                            final_records.push(ObservationRecord {
                                timestamp: meta.started_at,
                                schema_version: 1,
                                observation_id: gap_observation_id,
                                snapshot_id: meta.snapshot_id.to_string(),
                                source_instance: meta.source_instance.clone(),
                                source_type: "vyos_exporter",
                                kind: "event",
                                event: Some("observation_delivery_gap"),
                                ip_address: None,
                                mac_address: None,
                                hostname: None,
                                interface: None,
                                network_segment: None,
                                pool: None,
                                state: None,
                                valid_from: meta.started_at,
                                valid_until: None,
                                confidence: "strong".to_string(),
                                attributes: attr,
                            });
                            final_records.extend(records);
                            final_records
                        } else {
                            records
                        };

                        let write_res = handle_write(
                            &meta,
                            completed_at,
                            snapshot_records,
                            &directory,
                            &staging_suffix,
                            &sealed_suffix,
                            &self_metrics,
                            max_records_per_file,
                        ).await;

                        if write_res.is_ok() {
                            gap_pending = false;
                            deleted_files = 0;
                            lost_records = 0;
                            oldest_deleted_time = None;
                            newest_deleted_time = None;

                            if let Some(dels) = enforce_emergency_bounds(
                                &directory,
                                emergency_max_bytes,
                                emergency_max_age,
                                &staging_suffix,
                                &sealed_suffix,
                                &self_metrics,
                            ).await {
                                gap_pending = true;
                                deleted_files += dels.deleted_files;
                                lost_records += dels.lost_records;
                                if let Some(t) = dels.oldest_time {
                                    oldest_deleted_time = Some(
                                        oldest_deleted_time.map_or(t, |old| old.min(t)),
                                    );
                                }
                                if let Some(t) = dels.newest_time {
                                    newest_deleted_time = Some(
                                        newest_deleted_time.map_or(t, |new_| new_.max(t)),
                                    );
                                }
                            }
                        } else {
                            // Cleanup staging files from this snapshot
                            let unix_millis = meta.started_at.timestamp_millis();
                            let prefix = format!(
                                "{}-{}-{}-",
                                meta.source_instance, unix_millis, meta.snapshot_id
                            );
                            cleanup_staging(&directory, &prefix, &staging_suffix).await;
                        }

                        update_inventory_metrics(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;
                        let _ = reply.send(write_res);
                    }
                    None => break,
                }
            }
            _ = ticker.tick() => {
                if let Some(dels) = enforce_emergency_bounds(
                    &directory,
                    emergency_max_bytes,
                    emergency_max_age,
                    &staging_suffix,
                    &sealed_suffix,
                    &self_metrics,
                ).await {
                    gap_pending = true;
                    deleted_files += dels.deleted_files;
                    lost_records += dels.lost_records;
                    if let Some(t) = dels.oldest_time {
                        oldest_deleted_time = Some(oldest_deleted_time.map_or(t, |old| old.min(t)));
                    }
                    if let Some(t) = dels.newest_time {
                        newest_deleted_time = Some(newest_deleted_time.map_or(t, |new_| new_.max(t)));
                    }
                }
                update_inventory_metrics(&directory, &staging_suffix, &sealed_suffix, &self_metrics).await;
            }
        }
    }
}

async fn cleanup_staging(dir: &PathBuf, prefix: &str, staging_suffix: &str) {
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let is_file = path.is_file();
            let matches = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|name| name.starts_with(prefix) && name.ends_with(staging_suffix))
                .unwrap_or(false);
            if is_file && matches {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_write(
    meta: &SnapshotMeta,
    completed_at: DateTime<Utc>,
    records: Vec<ObservationRecord>,
    dir: &PathBuf,
    staging_suffix: &str,
    sealed_suffix: &str,
    self_metrics: &SelfMetrics,
    max_records_per_file: usize,
) -> Result<(), WriteError> {
    let result = write_files(
        meta,
        completed_at,
        &records,
        dir,
        staging_suffix,
        sealed_suffix,
        self_metrics,
        max_records_per_file,
    )
    .await;

    if result.is_err() {
        self_metrics.observation_write_failures.inc();
        self_metrics
            .observation_rotations
            .get_or_create(&crate::outputs::prometheus::RotationLabels { result: "error" })
            .inc();
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn write_files(
    meta: &SnapshotMeta,
    completed_at: DateTime<Utc>,
    records: &[ObservationRecord],
    dir: &PathBuf,
    staging_suffix: &str,
    sealed_suffix: &str,
    self_metrics: &SelfMetrics,
    max_records_per_file: usize,
) -> Result<(), WriteError> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }

    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| WriteError::Failed(format!("failed to create dir: {e}")))?;

    let unix_millis = meta.started_at.timestamp_millis();
    let chunks: Vec<&[ObservationRecord]> = if records.is_empty() {
        vec![&[]]
    } else {
        records.chunks(max_records_per_file).collect()
    };
    let num_chunks = chunks.len();

    let mut tmp_paths = Vec::with_capacity(num_chunks);
    let mut sealed_paths = Vec::with_capacity(num_chunks);
    let mut last_file_bytes: u64 = 0;

    for (i, chunk) in chunks.iter().enumerate() {
        let seq = i + 1;
        let tmp_name = format!(
            "{}-{}-{}-{:04}{staging_suffix}",
            meta.source_instance, unix_millis, meta.snapshot_id, seq
        );
        let sealed_name = format!(
            "{}-{}-{}-{:04}{sealed_suffix}",
            meta.source_instance, unix_millis, meta.snapshot_id, seq
        );

        let tmp_path = dir.join(&tmp_name);
        let sealed_path = dir.join(&sealed_name);

        let mut opts = tokio::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            // Owner-only (0600): sealed files may hold lease/topology data.
            // tokio's OpenOptions::mode is an inherent method on Unix.
            opts.mode(0o600);
        }
        let mut file = match opts.open(&tmp_path).await {
            Ok(f) => f,
            Err(e) => {
                cleanup_tmps(&tmp_paths).await;
                return Err(WriteError::Failed(format!(
                    "failed to create staging file: {e}"
                )));
            }
        };

        for r in *chunk {
            let line = serde_json::to_vec(r).map_err(|e| WriteError::Failed(e.to_string()))?;
            // 256 KiB cap including the trailing newline
            if line.len() + 1 > 262_144 {
                cleanup_tmps(&tmp_paths).await;
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(WriteError::Failed(format!(
                    "record size {} exceeds 262144 bytes",
                    line.len()
                )));
            }
            file.write_all(&line)
                .await
                .map_err(|e| WriteError::Failed(e.to_string()))?;
            file.write_all(b"\n")
                .await
                .map_err(|e| WriteError::Failed(e.to_string()))?;
        }

        // Write control record ONLY on the final chunk
        if seq == num_chunks {
            write_control_record(&mut file, meta, completed_at, records.len()).await?;
        }

        // Write control record ONLY on the final chunk (already handled above).
        file.flush()
            .await
            .map_err(|e| WriteError::Failed(e.to_string()))?;
        file.sync_all()
            .await
            .map_err(|e| WriteError::Failed(e.to_string()))?;
        // Exact on-disk size of this staging file (includes the control record on
        // the final chunk); the last chunk's value is published as the gauge.
        if let Ok(meta) = file.metadata().await {
            last_file_bytes = meta.len();
        }
        drop(file);

        tmp_paths.push(tmp_path);
        sealed_paths.push(sealed_path);
    }

    // Verify no destination exists
    for sealed_path in &sealed_paths {
        if tokio::fs::metadata(sealed_path).await.is_ok() {
            cleanup_tmps(&tmp_paths).await;
            return Err(WriteError::Failed(format!(
                "sealed file destination already exists: {}",
                sealed_path.display()
            )));
        }
    }

    // Publish atomically as a set. rename() is atomic per-file but not across
    // files, so on any failure we roll back the renames already done (moving the
    // sealed files back to their .tmp names) and then clean everything up. A
    // consumer therefore never sees a partial multi-file snapshot: either all
    // chunks (with the final control record) appear, or none do.
    for i in 0..tmp_paths.len() {
        if let Err(e) = tokio::fs::rename(&tmp_paths[i], &sealed_paths[i]).await {
            // Roll back the chunks already published in this snapshot.
            for j in 0..i {
                let _ = tokio::fs::rename(&sealed_paths[j], &tmp_paths[j]).await;
            }
            cleanup_tmps(&tmp_paths).await;
            return Err(WriteError::Failed(format!(
                "failed to rename staging file: {e}"
            )));
        }
    }

    // Fsync directory on Unix
    #[cfg(unix)]
    {
        let dir_file = std::fs::File::open(dir)
            .map_err(|e| WriteError::Failed(format!("failed to open directory for fsync: {e}")))?;
        rustix::fs::fsync(&dir_file)
            .map_err(|e| WriteError::Failed(format!("failed to fsync directory: {e}")))?;
    }

    // Update success metrics
    self_metrics
        .observation_rotations
        .get_or_create(&crate::outputs::prometheus::RotationLabels { result: "ok" })
        .inc_by(num_chunks as u64);
    self_metrics
        .observation_last_write
        .set(completed_at.timestamp());
    self_metrics
        .observation_last_seal
        .set(completed_at.timestamp());
    // Bytes in the last sealed file of this snapshot (0 when only an empty
    // control-only file was written).
    self_metrics
        .observation_file_bytes
        .set(last_file_bytes as i64);

    for r in records {
        self_metrics
            .observation_records_written
            .get_or_create(&crate::outputs::prometheus::ObservationWriteLabels {
                kind: r.kind,
                result: "ok",
            })
            .inc();
        self_metrics
            .observations
            .get_or_create(&crate::outputs::prometheus::ObservationLabels {
                collector: meta.collector,
                kind: r.kind,
                result: "ok",
            })
            .inc();
    }
    self_metrics
        .observation_records_written
        .get_or_create(&crate::outputs::prometheus::ObservationWriteLabels {
            kind: "snapshot_complete",
            result: "ok",
        })
        .inc();
    self_metrics
        .observations
        .get_or_create(&crate::outputs::prometheus::ObservationLabels {
            collector: meta.collector,
            kind: "snapshot_complete",
            result: "ok",
        })
        .inc();

    Ok(())
}

async fn cleanup_tmps(paths: &[PathBuf]) {
    for p in paths {
        let _ = tokio::fs::remove_file(p).await;
    }
}

async fn write_control_record(
    file: &mut tokio::fs::File,
    meta: &SnapshotMeta,
    completed_at: DateTime<Utc>,
    record_count: usize,
) -> Result<(), WriteError> {
    let status_str = match meta.status {
        crate::domain::snapshot::SnapshotStatus::Complete => "complete",
        crate::domain::snapshot::SnapshotStatus::Failed => "failed",
        crate::domain::snapshot::SnapshotStatus::Partial => "partial",
    };
    let content_key = format!("{status_str}|{record_count}");
    let observation_id = crate::domain::identity::derive_observation_id(
        &meta.source_instance,
        meta.source_type,
        "snapshot_control",
        &meta.snapshot_id.to_string(),
        &meta.snapshot_id.to_string(),
        &content_key,
    );

    let payload = serde_json::json!({
        "timestamp": completed_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "schema_version": 1,
        "observation_id": observation_id,
        "kind": "snapshot_complete",
        "snapshot_id": meta.snapshot_id.to_string(),
        "source_instance": meta.source_instance.as_ref(),
        "source_type": meta.source_type,
        "collector": meta.collector,
        "started_at": meta.started_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "completed_at": completed_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        "status": status_str,
        "record_count": record_count,
        "error_class": meta.error_class.map(|c| c.as_str()),
        "source_revision": null,
    });

    let line = serde_json::to_vec(&payload).map_err(|e| WriteError::Failed(e.to_string()))?;
    file.write_all(&line)
        .await
        .map_err(|e| WriteError::Failed(e.to_string()))?;
    file.write_all(b"\n")
        .await
        .map_err(|e| WriteError::Failed(e.to_string()))?;
    Ok(())
}

async fn enforce_emergency_bounds(
    dir: &PathBuf,
    max_bytes: u64,
    max_age: Duration,
    _staging_suffix: &str,
    sealed_suffix: &str,
    self_metrics: &SelfMetrics,
) -> Option<BoundsDeletions> {
    let mut files = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let is_file = path.is_file();
            let matches_sealed = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|name| name.ends_with(sealed_suffix))
                .unwrap_or(false);
            if is_file && matches_sealed {
                let mtime_res = match entry.metadata().await {
                    Ok(metadata) => match metadata.modified() {
                        Ok(mtime) => Some((metadata.len(), mtime)),
                        Err(_) => None,
                    },
                    Err(_) => None,
                };
                if let Some((len, mtime)) = mtime_res {
                    files.push((path, len, mtime));
                }
            }
        }
    }

    files.sort_by_key(|f| f.2);
    let mut total_bytes: u64 = files.iter().map(|f| f.1).sum();
    let mut deleted_files = 0;
    let mut lost_records: u64 = 0;
    let mut oldest_time = None;
    let mut newest_time = None;

    for (path, size, mtime) in files {
        let age = match std::time::SystemTime::now().duration_since(mtime) {
            Ok(a) => a,
            Err(_) => Duration::ZERO,
        };

        if total_bytes <= max_bytes && age <= max_age {
            continue;
        }

        let mtime_utc: DateTime<Utc> = mtime.into();

        // Stream-count lines to avoid allocating the entire file
        let mut file_lost_records: u64 = 0;
        if let Ok(file) = tokio::fs::File::open(&path).await {
            let mut reader = tokio::io::BufReader::new(file);
            let mut line = String::new();
            loop {
                line.clear();
                match tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        // A control record has top-level "kind":"snapshot_complete".
                        // Substring matching would miss records whose nested
                        // attributes contain that pattern, so parse the top-level field.
                        let is_control = serde_json::from_str::<serde_json::Value>(&line)
                            .ok()
                            .and_then(|v| {
                                v.get("kind")
                                    .and_then(|k| k.as_str())
                                    .map(|k| k == "snapshot_complete")
                            })
                            .unwrap_or(false);
                        if !is_control {
                            file_lost_records += 1;
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        if tokio::fs::remove_file(&path).await.is_ok() {
            total_bytes = total_bytes.saturating_sub(size);
            deleted_files += 1;
            lost_records += file_lost_records;
            oldest_time =
                Some(oldest_time.map_or(mtime_utc, |old: DateTime<Utc>| old.min(mtime_utc)));
            newest_time =
                Some(newest_time.map_or(mtime_utc, |new_: DateTime<Utc>| new_.max(mtime_utc)));
            self_metrics.observation_emergency_deletions.inc();
            self_metrics
                .observation_data_loss_records
                .inc_by(file_lost_records);
            warn!(
                "Emergency deleted oldest sealed file: {} due to bounds",
                path.display()
            );
        }
    }

    if deleted_files > 0 {
        Some(BoundsDeletions {
            deleted_files,
            lost_records,
            oldest_time,
            newest_time,
        })
    } else {
        None
    }
}

async fn update_inventory_metrics(
    dir: &PathBuf,
    staging_suffix: &str,
    sealed_suffix: &str,
    self_metrics: &SelfMetrics,
) {
    let mut sealed_count = 0;
    let mut sealed_bytes = 0;
    let mut staging_count = 0;
    let mut oldest_mtime: Option<std::time::SystemTime> = None;

    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let is_file = path.is_file();
            let matches_sealed = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|name| name.ends_with(sealed_suffix))
                .unwrap_or(false);
            let matches_staging = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|name| name.ends_with(staging_suffix))
                .unwrap_or(false);

            if is_file && matches_sealed {
                sealed_count += 1;
                if let Ok(metadata) = entry.metadata().await {
                    sealed_bytes += metadata.len();
                    if let Ok(mtime) = metadata.modified() {
                        oldest_mtime = Some(oldest_mtime.map_or(mtime, |old| old.min(mtime)));
                    }
                }
            } else if is_file && matches_staging {
                staging_count += 1;
            }
        }
    }

    self_metrics.observation_sealed_files.set(sealed_count);
    self_metrics
        .observation_sealed_bytes
        .set(sealed_bytes as i64);
    self_metrics.observation_staging_files.set(staging_count);

    let oldest_age_secs = if let Some(mtime) = oldest_mtime {
        match std::time::SystemTime::now().duration_since(mtime) {
            Ok(age) => age.as_secs() as i64,
            Err(_) => 0,
        }
    } else {
        0
    };
    self_metrics
        .observation_oldest_sealed_age
        .set(oldest_age_secs);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::domain::snapshot::SnapshotStatus;
    use crate::outputs::prometheus::SelfMetrics;
    use prometheus_client::registry::Registry;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn test_meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: ulid::Ulid::from_datetime(chrono::Utc::now().into()),
            collector: "test_collector",
            source_type: "vyos_exporter",
            source_instance: "test-instance".into(),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        }
    }

    fn empty_record(meta: &SnapshotMeta) -> ObservationRecord {
        ObservationRecord {
            timestamp: meta.started_at,
            schema_version: 1,
            observation_id: "a".repeat(32),
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: "vyos_exporter",
            kind: "lease",
            event: None,
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: None,
            valid_from: meta.started_at,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes: serde_json::Map::new(),
        }
    }

    #[tokio::test]
    async fn test_write_single_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut reg = Registry::default();
        let metrics = SelfMetrics::new(&mut reg);
        let meta = test_meta();
        let record = empty_record(&meta);
        let records = vec![record];

        let result = handle_write(
            &meta,
            meta.started_at,
            records,
            &dir,
            ".tmp",
            ".ndjson",
            &metrics,
            5000,
        )
        .await;

        assert!(result.is_ok());

        // Verify sealed file exists
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        entries.retain(|e| e.path().to_string_lossy().ends_with(".ndjson"));
        assert_eq!(entries.len(), 1);

        // Verify content is valid NDJSON
        let content = std::fs::read_to_string(entries[0].path()).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2); // record + control

        // Last line is control record
        let control: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(control["kind"], "snapshot_complete");
        assert_eq!(control["status"], "complete");
        assert_eq!(control["record_count"], 1);

        // observation_file_bytes gauge equals the sealed file's on-disk size.
        let sealed_len = std::fs::metadata(entries[0].path()).unwrap().len();
        assert!(sealed_len > 0);
        assert_eq!(metrics.observation_file_bytes.get(), sealed_len as i64);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_sealed_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut reg = Registry::default();
        let metrics = SelfMetrics::new(&mut reg);
        let meta = test_meta();
        let records = vec![empty_record(&meta)];

        handle_write(
            &meta,
            meta.started_at,
            records,
            &dir,
            ".tmp",
            ".ndjson",
            &metrics,
            5000,
        )
        .await
        .unwrap();

        let sealed = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.path().to_string_lossy().ends_with(".ndjson"))
            .expect("sealed file");
        let mode = sealed.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "sealed file must be owner-only, got {mode:o}");
    }

    #[tokio::test]
    async fn test_multifile_publish_rolls_back_on_partial_failure() {
        // Two chunks (max_records_per_file=1, 2 records). Pre-create a NON-EMPTY
        // directory at the second chunk's sealed path so its rename fails with
        // ENOTEMPTY. The publish must roll back the first chunk's rename, leaving
        // NO sealed .ndjson files — a consumer never sees a partial snapshot.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut reg = Registry::default();
        let metrics = SelfMetrics::new(&mut reg);
        let meta = test_meta();
        let records = vec![empty_record(&meta), empty_record(&meta)];

        let millis = meta.started_at.timestamp_millis();
        let blocker = dir.join(format!(
            "{}-{}-{}-0002.ndjson",
            meta.source_instance, millis, meta.snapshot_id
        ));
        std::fs::create_dir_all(&blocker).unwrap();
        std::fs::write(blocker.join("occupied"), b"x").unwrap();

        let result = handle_write(
            &meta,
            meta.started_at,
            records,
            &dir,
            ".tmp",
            ".ndjson",
            &metrics,
            1,
        )
        .await;
        assert!(result.is_err(), "publish should fail on the blocked rename");

        // No sealed .ndjson FILES leaked (the blocker dir shares the .ndjson
        // suffix but is a directory).
        let sealed_files = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path().to_string_lossy().ends_with(".ndjson")
                    && e.file_type().map(|t| t.is_file()).unwrap_or(false)
            })
            .count();
        assert_eq!(
            sealed_files, 0,
            "no sealed files should remain after rollback"
        );
        // No staging .tmp files leaked either.
        let tmp_files = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(
            tmp_files, 0,
            "no staging files should remain after rollback"
        );
    }

    #[tokio::test]
    async fn test_emergency_bounds_deletes_and_counts_lost_records() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut reg = Registry::default();
        let metrics = SelfMetrics::new(&mut reg);

        // Two sealed files: each has 2 data records + 1 control line
        let f1 = dir.join("test-1000000000-01AK.ndjson");
        std::fs::write(
            &f1,
            b"{\"kind\":\"lease\"}\n{\"kind\":\"lease\"}\n{\"kind\":\"snapshot_complete\"}\n",
        )
        .unwrap();
        // f2: one plain data record, one data record whose *nested* attributes
        // contain "kind":"snapshot_complete" (must still count as a lost record,
        // not be mistaken for a top-level control record), and one real control.
        let f2 = dir.join("test-1000000001-01AL.ndjson");
        std::fs::write(
            &f2,
            b"{\"kind\":\"lease\"}\n{\"kind\":\"lease\",\"attributes\":{\"kind\":\"snapshot_complete\"}}\n{\"kind\":\"snapshot_complete\"}\n",
        )
        .unwrap();

        // max_bytes = 0 forces every sealed file over the byte bound
        let dels = enforce_emergency_bounds(
            &dir,
            0,
            Duration::from_secs(3600),
            ".tmp",
            ".ndjson",
            &metrics,
        )
        .await
        .expect("bounds should trigger deletions");

        assert_eq!(dels.deleted_files, 2);
        // f1: 2 data records lost; f2: 2 data records lost (nested pattern still
        // counts); both control lines excluded => 4 total.
        assert_eq!(dels.lost_records, 4);
        assert!(!f1.exists());
        assert!(!f2.exists());
    }
}
