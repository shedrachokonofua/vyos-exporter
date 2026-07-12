//! Router-info collector — VyOS version, boot time, and config revision.
//!
//! Source_type `vyos_router`. Emits metrics plus a
//! `router_configuration_revision_changed` event when the hashed config
//! revision changes across cycles. The config content itself is NEVER stored,
//! logged, or emitted — only its 16-hex sha256 prefix. Follows the
//! cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::gauge::Gauge;
use sha2::{Digest, Sha256};

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use crate::sources::operations;

const SOURCE_TYPE: &str = "vyos_router";

/// Labels for the version info metric.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct VersionLabels {
    version: String,
    release: String,
}

/// Labels for the config revision info metric.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct RevisionLabels {
    revision: String,
}

/// Parsed router-info snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct RouterData {
    version: Option<String>,
    release: Option<String>,
    boot_time_seconds: Option<i64>,
    config_revision: Option<String>,
}

/// Router-info collector with a lock-free cached snapshot.
pub struct RouterInfoCollector {
    cache: Arc<CachedSnapshot<RouterData>>,
    interval: Duration,
    timeout: Duration,
}

impl RouterInfoCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, RouterInfoRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            RouterInfoRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct RouterInfoRender {
    cache: Arc<CachedSnapshot<RouterData>>,
    max_age: Duration,
}

impl PromCollector for RouterInfoRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;

        if let (Some(version), Some(release)) = (&data.version, &data.release) {
            let fam = prometheus_client::metrics::family::Family::<VersionLabels, Gauge>::default();
            fam.get_or_create(&VersionLabels {
                version: version.clone(),
                release: release.clone(),
            })
            .set(1);
            let m = encoder.encode_descriptor(
                "vyos_system_info",
                "VyOS version metadata (value always 1)",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if let Some(bt) = data.boot_time_seconds {
            let g = Gauge::<i64>::default();
            g.set(bt);
            let m = encoder.encode_descriptor(
                "vyos_system_boot_time_seconds",
                "Unix time of system boot",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }

        if let Some(rev) = &data.config_revision {
            let fam =
                prometheus_client::metrics::family::Family::<RevisionLabels, Gauge>::default();
            fam.get_or_create(&RevisionLabels {
                revision: rev.clone(),
            })
            .set(1);
            let m = encoder.encode_descriptor(
                "vyos_config_revision_info",
                "Configuration revision hash (value always 1)",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

/// version.json fields we consume.
#[derive(serde::Deserialize)]
struct VersionJson {
    version: Option<String>,
    #[serde(default)]
    release_train: Option<String>,
}

fn parse_version(bytes: &[u8]) -> Result<(String, String), CollectorError> {
    let v: VersionJson = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("version.json: {e}")))?;
    let version = v
        .version
        .ok_or_else(|| CollectorError::VersionUnsupported("version.json missing version".into()))?;
    let release = v.release_train.unwrap_or_else(|| "unknown".to_string());
    Ok((version, release))
}

fn parse_uptime_seconds(bytes: &[u8]) -> Result<f64, CollectorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("uptime non-utf8: {e}")))?;
    text.split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| CollectorError::Parse("uptime missing first field".to_string()))
}

/// 16-hex sha256 prefix of the config bytes. The content is never retained.
fn config_revision(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let hash = hasher.finalize();
    hex::encode(hash)[..16].to_string()
}

/// Persisted state for revision-change derivation (hash only, never content).
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct RouterState {
    revision: String,
}

impl RouterInfoCollector {
    fn revision_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        prior: &str,
        new_rev: &str,
    ) -> ObservationRecord {
        let content_key = format!("{prior}->{new_rev}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            "router_configuration_revision_changed",
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("prior_revision".to_string(), serde_json::json!(prior));
        attributes.insert("new_revision".to_string(), serde_json::json!(new_rev));

        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some("router_configuration_revision_changed"),
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes,
        }
    }
}

#[async_trait]
impl Collector for RouterInfoCollector {
    fn name(&self) -> &'static str {
        "router_info"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn source_type(&self) -> Option<&'static str> {
        Some(SOURCE_TYPE)
    }

    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::OnEvents
    }

    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let mut data = RouterData::default();

        let version = ctx
            .runner
            .run(&operations::VYOS_VERSION_JSON, self.timeout())
            .await?;
        let (v, r) = parse_version(&version.bytes)?;
        data.version = Some(v);
        data.release = Some(r);

        let uptime = ctx
            .runner
            .run(&operations::PROC_UPTIME, self.timeout())
            .await?;
        let uptime_secs = parse_uptime_seconds(&uptime.bytes)?;
        let boot_time = ctx.clock.now().timestamp() - uptime_secs as i64;
        data.boot_time_seconds = Some(boot_time);

        let config = ctx
            .runner
            .run(&operations::CONFIG_BOOT, self.timeout())
            .await?;
        let revision = config_revision(&config.bytes);
        data.config_revision = Some(revision.clone());

        // Emit a revision-change event only when a prior complete state exists
        // and the revision differs (global transition rule).
        let prev = ctx.state.load::<RouterState>(self.name());
        let mut records_emitted = 0;
        let is_complete = meta.status == SnapshotStatus::Complete;

        if is_complete {
            let changed = prev
                .as_ref()
                .filter(|p| p.status == SnapshotStatus::Complete)
                .map(|p| p.data.revision.clone())
                .filter(|prior| *prior != revision);
            if let (Some(prior), Some(obs)) = (changed, &ctx.observations) {
                let now = ctx.clock.now();
                let record = Self::revision_event(meta, now, &prior, &revision);
                obs.write_snapshot(meta.clone(), vec![record], now).await?;
                records_emitted = 1;
            }

            // Persist the new revision only after a successful cycle.
            let _ = ctx.state.store(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: ctx.clock.now(),
                    status: SnapshotStatus::Complete,
                    data: RouterState {
                        revision: revision.clone(),
                    },
                },
            );
        }

        self.cache.store(data);
        Ok(CycleReport { records_emitted })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::outputs::prometheus::{SelfMetrics, render};
    use crate::outputs::state_store::StateStore;
    use crate::sources::fixtures::FixtureRunner;
    use prometheus_client::registry::Registry;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use ulid::Ulid;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn make_ctx(runner: Arc<FixtureRunner>, state_dir: PathBuf) -> (CollectorCtx, Registry) {
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner,
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: None,
            state: Arc::new(StateStore::new(state_dir)),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::new(),
            collector: "router_info",
            source_type: SOURCE_TYPE,
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn test_router_info_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = make_ctx(runner, tmp.path().to_path_buf());
        let (collector, render_col) =
            RouterInfoCollector::new(Duration::from_secs(60), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_system_info"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains(
            "vyos_system_info{version=\"1.5-rolling-202607100023\",release=\"current\"} 1"
        ));
        assert!(out.contains("vyos_system_boot_time_seconds"));
        // 16-hex revision label present
        assert!(out.contains("vyos_config_revision_info{revision=\""));
    }

    #[tokio::test]
    async fn test_router_info_revision_change_event() {
        // First cycle stores revision; second cycle with different config
        // payload must derive a revision-change event.
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let state = Arc::new(StateStore::new(tmp.path().to_path_buf()));

        // Build a ctx with a real delivery handle to capture the event.
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner: runner.clone(),
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: Some(crate::outputs::observations::DeliveryHandle::new(
                tx,
                Duration::from_secs(5),
            )),
            state: state.clone(),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        let (collector, _render) =
            RouterInfoCollector::new(Duration::from_secs(60), Duration::from_secs(5));

        // Drain the delivery channel in the background, replying Ok and
        // recording how many records arrived.
        let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recv2 = received.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                recv2.store(req.records.len(), std::sync::atomic::Ordering::SeqCst);
                let _ = req.reply.send(Ok(()));
            }
        });

        // Cycle 1: baseline config, no prior state -> no event.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Cycle 2: mutate config payload so the revision changes.
        runner.with_payload("config_boot", b"system { host-name changed }\n".to_vec());
        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 1);
        assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(ctx);
        let _ = drainer.await;
    }

    #[tokio::test]
    async fn test_router_info_missing_version_is_version_unsupported() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload(
            "vyos_version_json",
            b"{\"release_train\":\"current\"}".to_vec(),
        );
        let (ctx, _registry) = make_ctx(runner, tmp.path().to_path_buf());
        let (collector, _render) =
            RouterInfoCollector::new(Duration::from_secs(60), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::VersionUnsupported(_)));
    }
}
