//! Conntrack collector — connection-tracking table metrics.
//!
//! Metrics only (no observations). Establishes the cached-snapshot render
//! pattern shared by every `vyos_*` collector: the collector owns a
//! `CachedSnapshot<T>` written on each successful cycle, and a
//! `prometheus_client::collector::Collector` impl renders `vyos_*` families
//! per-scrape from that snapshot. Absence semantics are preserved by never
//! registering regular metrics for these families — a collector that has not
//! yet produced a snapshot emits no series at all.

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use crate::sources::operations;

/// Label for conntrack drop reasons.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct ReasonLabel {
    reason: &'static str,
}

/// Parsed conntrack table snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct ConntrackData {
    entries: Option<u64>,
    limit: Option<u64>,
    insert_failed: u64,
    found: u64,
    // reason -> value
    drops: Vec<(&'static str, u64)>,
    errors: Vec<(&'static str, u64)>,
}

/// Conntrack collector with a lock-free cached snapshot for rendering.
pub struct ConntrackCollector {
    cache: Arc<CachedSnapshot<ConntrackData>>,
    interval: Duration,
    timeout: Duration,
}

impl ConntrackCollector {
    /// Creates a new collector and returns it alongside the scrape-time
    /// Prometheus collector to register in the registry. Metrics render only
    /// while the last snapshot is younger than `3 * interval` (staleness gate).
    pub fn new(interval: Duration, timeout: Duration) -> (Self, ConntrackRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            ConntrackRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct ConntrackRender {
    cache: Arc<CachedSnapshot<ConntrackData>>,
    max_age: Duration,
}

impl PromCollector for ConntrackRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;

        if let Some(entries) = data.entries {
            let g = Gauge::<i64>::default();
            g.set(entries as i64);
            let m = encoder.encode_descriptor(
                "vyos_conntrack_entries",
                "Current connection-tracking table entries",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }

        if let Some(limit) = data.limit {
            let g = Gauge::<i64>::default();
            g.set(limit as i64);
            let m = encoder.encode_descriptor(
                "vyos_conntrack_limit",
                "Maximum connection-tracking table size",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;

            if let (true, Some(entries)) = (limit > 0, data.entries) {
                let ratio = Gauge::<f64, std::sync::atomic::AtomicU64>::default();
                ratio.set(entries as f64 / limit as f64);
                let m = encoder.encode_descriptor(
                    "vyos_conntrack_utilization_ratio",
                    "Conntrack table utilization (entries/limit)",
                    None,
                    ratio.metric_type(),
                )?;
                ratio.encode(m)?;
            }
        }

        let insert_failed = Counter::<u64>::default();
        insert_failed.inc_by(data.insert_failed);
        let m = encoder.encode_descriptor(
            "vyos_conntrack_insert_failed",
            "Total conntrack insert failures",
            None,
            insert_failed.metric_type(),
        )?;
        insert_failed.encode(m)?;

        let found = Counter::<u64>::default();
        found.inc_by(data.found);
        let m = encoder.encode_descriptor(
            "vyos_conntrack_found",
            "Total conntrack found entries",
            None,
            found.metric_type(),
        )?;
        found.encode(m)?;

        if !data.drops.is_empty() {
            let fam = Family::<ReasonLabel, Counter>::default();
            for (reason, val) in &data.drops {
                fam.get_or_create(&ReasonLabel { reason }).inc_by(*val);
            }
            let m = encoder.encode_descriptor(
                "vyos_conntrack_drops",
                "Total conntrack drops by reason",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if !data.errors.is_empty() {
            let fam = Family::<ReasonLabel, Counter>::default();
            for (reason, val) in &data.errors {
                fam.get_or_create(&ReasonLabel { reason }).inc_by(*val);
            }
            let m = encoder.encode_descriptor(
                "vyos_conntrack_errors",
                "Total conntrack errors by reason",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

fn parse_u64_trimmed(bytes: &[u8]) -> Result<u64, CollectorError> {
    let s = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("non-utf8 conntrack value: {e}")))?;
    s.trim().parse::<u64>().map_err(|e| {
        CollectorError::Parse(format!("invalid conntrack integer '{}': {e}", s.trim()))
    })
}

/// One per-CPU conntrack statistics row (only fields we map are read).
#[derive(Default, serde::Deserialize)]
struct StatRow {
    #[serde(default)]
    found: u64,
    #[serde(default)]
    invalid: u64,
    #[serde(default)]
    insert_failed: u64,
    #[serde(default)]
    drop: u64,
    #[serde(default)]
    early_drop: u64,
    #[serde(default)]
    error: u64,
    #[serde(default)]
    search_restart: u64,
    #[serde(default)]
    clash_resolve: u64,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RawStats {
    Rows(Vec<StatRow>),
    KeyValueRows(Vec<Vec<String>>),
}

fn parse_key_value_row(fields: &[String]) -> Result<StatRow, CollectorError> {
    let mut row = StatRow::default();
    for field in fields {
        let Some((key, raw_value)) = field.split_once('=') else {
            continue;
        };
        let target = match key {
            "found" => Some(&mut row.found),
            "invalid" => Some(&mut row.invalid),
            "insert_failed" => Some(&mut row.insert_failed),
            "drop" => Some(&mut row.drop),
            "early_drop" => Some(&mut row.early_drop),
            "error" => Some(&mut row.error),
            "search_restart" => Some(&mut row.search_restart),
            "clash_resolve" => Some(&mut row.clash_resolve),
            _ => None,
        };
        if let Some(target) = target {
            *target = raw_value.parse().map_err(|error| {
                CollectorError::Parse(format!(
                    "conntrack stats field {key} has invalid value {raw_value:?}: {error}"
                ))
            })?;
        }
    }
    Ok(row)
}

fn parse_stats(bytes: &[u8], data: &mut ConntrackData) -> Result<(), CollectorError> {
    let raw: RawStats = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("conntrack stats JSON: {e}")))?;
    let rows = match raw {
        RawStats::Rows(rows) => rows,
        RawStats::KeyValueRows(rows) => rows
            .iter()
            .map(|row| parse_key_value_row(row))
            .collect::<Result<Vec<_>, _>>()?,
    };

    let mut found = 0u64;
    let mut insert_failed = 0u64;
    let (mut invalid, mut error, mut search_restart, mut clash_resolve) = (0u64, 0u64, 0u64, 0u64);
    let (mut drop, mut early_drop) = (0u64, 0u64);

    for row in &rows {
        found = found.saturating_add(row.found);
        insert_failed = insert_failed.saturating_add(row.insert_failed);
        invalid = invalid.saturating_add(row.invalid);
        error = error.saturating_add(row.error);
        search_restart = search_restart.saturating_add(row.search_restart);
        clash_resolve = clash_resolve.saturating_add(row.clash_resolve);
        drop = drop.saturating_add(row.drop);
        early_drop = early_drop.saturating_add(row.early_drop);
    }

    data.found = found;
    data.insert_failed = insert_failed;

    // Only include reasons that are present (any non-zero across CPUs).
    let mut drops = Vec::new();
    if drop > 0 {
        drops.push(("drop", drop));
    }
    if early_drop > 0 {
        drops.push(("early_drop", early_drop));
    }
    data.drops = drops;

    let mut errors = Vec::new();
    for (name, val) in [
        ("invalid", invalid),
        ("error", error),
        ("search_restart", search_restart),
        ("clash_resolve", clash_resolve),
    ] {
        if val > 0 {
            errors.push((name, val));
        }
    }
    data.errors = errors;

    Ok(())
}

#[async_trait]
impl Collector for ConntrackCollector {
    fn name(&self) -> &'static str {
        "conntrack"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn source_type(&self) -> Option<&'static str> {
        None
    }

    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::MetricsOnly
    }

    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        _meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let mut data = ConntrackData::default();

        let count = ctx
            .runner
            .run(&operations::CONNTRACK_COUNT, self.timeout())
            .await?;
        data.entries = Some(parse_u64_trimmed(&count.bytes)?);

        let max = ctx
            .runner
            .run(&operations::CONNTRACK_MAX, self.timeout())
            .await?;
        data.limit = Some(parse_u64_trimmed(&max.bytes)?);

        let stats = ctx
            .runner
            .run(&operations::CONNTRACK_STATS, self.timeout())
            .await?;
        parse_stats(&stats.bytes, &mut data)?;

        self.cache.store(data);
        Ok(CycleReport { records_emitted: 0 })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::outputs::prometheus::{SelfMetrics, render};
    use crate::sources::fixtures::FixtureRunner;
    use prometheus_client::registry::Registry;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use ulid::Ulid;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn make_ctx(runner: Arc<FixtureRunner>) -> (CollectorCtx, Registry) {
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner,
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: None,
            state: Arc::new(crate::outputs::state_store::StateStore::new(PathBuf::from(
                "/tmp/vyos-test-state",
            ))),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "conntrack",
            source_type: "",
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn test_conntrack_cycle_and_render() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            ConntrackCollector::new(Duration::from_secs(15), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        // Before any cycle: no series rendered.
        let hint = AtomicUsize::new(0);
        let before = render(&registry, &hint);
        assert!(!before.contains("vyos_conntrack_entries"));

        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 0);

        let after = render(&registry, &hint);
        assert!(after.contains("vyos_conntrack_entries 12345"));
        assert!(after.contains("vyos_conntrack_limit 262144"));
        // 1024 + 2048 = 3072 found
        assert!(after.contains("vyos_conntrack_found_total 3072"));
        // insert_failed 3 + 2 = 5
        assert!(after.contains("vyos_conntrack_insert_failed_total 5"));
        // drops present with reasons
        assert!(after.contains("vyos_conntrack_drops_total{reason=\"drop\"} 9"));
        assert!(after.contains("vyos_conntrack_drops_total{reason=\"early_drop\"} 1"));
        // errors present with reasons (invalid 20, search_restart 16, clash_resolve 3, error 1)
        assert!(after.contains("vyos_conntrack_errors_total{reason=\"invalid\"} 20"));
        assert!(after.contains("vyos_conntrack_errors_total{reason=\"search_restart\"} 16"));
    }

    #[test]
    fn test_conntrack_live_key_value_shape_parse() {
        let payload = br#"[
          ["cpu=0","found=9","invalid=70","insert_failed=3","drop=1","early_drop=0","error=15","search_restart=2","clash_resolve=1","chaintoolong=0"],
          ["cpu=1","found=11","invalid=30","insert_failed=2","drop=4","early_drop=1","error=5","search_restart=3","clash_resolve=0","chaintoolong=0"]
        ]"#;
        let mut data = ConntrackData::default();

        parse_stats(payload, &mut data).unwrap();

        assert_eq!(data.found, 20);
        assert_eq!(data.insert_failed, 5);
        assert_eq!(data.drops, vec![("drop", 5), ("early_drop", 1)]);
        assert!(data.errors.contains(&("invalid", 100)));
        assert!(data.errors.contains(&("search_restart", 5)));
    }

    #[tokio::test]
    async fn test_conntrack_bad_count_is_parse_error() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("conntrack_count", b"not-a-number".to_vec());
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            ConntrackCollector::new(Duration::from_secs(15), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }
}
