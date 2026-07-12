//! Prometheus metrics infrastructure.

use arc_swap::ArcSwapOption;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

// --- Metric Labels ---

/// Labels for build info metric.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct BuildInfoLabels {
    pub version: &'static str,
    pub revision: &'static str,
}

/// Labels for collector run status metrics.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct CollectorRunLabels {
    pub collector: &'static str,
    pub result: &'static str,
}

/// Labels identifying a single collector.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct CollectorLabels {
    pub collector: &'static str,
}

/// Labels for observations counts.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ObservationLabels {
    pub collector: &'static str,
    pub kind: &'static str,
    pub result: &'static str,
}

/// Labels for observation record writing.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct ObservationWriteLabels {
    pub kind: &'static str,
    pub result: &'static str,
}

/// Labels for rotation/sealing outcomes.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
pub struct RotationLabels {
    pub result: &'static str,
}

// --- SelfMetrics Struct ---

/// The set of all self-monitoring metrics for the exporter itself.
#[derive(Clone)]
pub struct SelfMetrics {
    pub build_info: Family<BuildInfoLabels, Gauge>,
    pub collector_runs: Family<CollectorRunLabels, Counter>,
    pub collector_duration: Family<CollectorLabels, Histogram>,
    pub collector_last_success: Family<CollectorLabels, Gauge>,
    pub collector_consecutive_failures: Family<CollectorLabels, Gauge>,
    pub observations: Family<ObservationLabels, Counter>,
    pub observation_file_bytes: Gauge,
    pub observation_records_written: Family<ObservationWriteLabels, Counter>,
    pub observation_last_write: Gauge,
    pub observation_rotations: Family<RotationLabels, Counter>,
    pub observation_sealed_files: Gauge,
    pub observation_sealed_bytes: Gauge,
    pub observation_oldest_sealed_age: Gauge,
    pub observation_emergency_deletions: Counter,
    pub observation_data_loss_records: Counter,
    pub observation_staging_quarantined: Counter,
    pub observation_write_failures: Counter,
    pub observation_last_seal: Gauge,
    pub observation_staging_files: Gauge,
    pub state_store_failures: Family<CollectorLabels, Counter>,
}

impl SelfMetrics {
    /// Registers all self-metrics in the given registry and returns the handle.
    pub fn new(registry: &mut Registry) -> Self {
        let build_info = Family::<BuildInfoLabels, Gauge>::default();
        registry.register(
            "vyos_exporter_build_info",
            "Exporter build version metadata",
            build_info.clone(),
        );

        // Note: prometheus-client appends _total to Counter names during encoding.
        // Registering base name yields vyos_exporter_collector_runs_total in text.
        let collector_runs = Family::<CollectorRunLabels, Counter>::default();
        registry.register(
            "vyos_exporter_collector_runs",
            "Cumulative runs of exporter collectors by outcome",
            collector_runs.clone(),
        );

        let collector_duration = Family::<CollectorLabels, Histogram>::new_with_constructor(|| {
            let buckets = vec![0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];
            Histogram::new(buckets)
        });
        registry.register(
            "vyos_exporter_collector_duration_seconds",
            "Histogram of collector execution durations in seconds",
            collector_duration.clone(),
        );

        let collector_last_success = Family::<CollectorLabels, Gauge>::default();
        registry.register(
            "vyos_exporter_collector_last_success_timestamp_seconds",
            "Epoch timestamp of the last successful run of each collector",
            collector_last_success.clone(),
        );

        let collector_consecutive_failures = Family::<CollectorLabels, Gauge>::default();
        registry.register(
            "vyos_exporter_collector_consecutive_failures",
            "Current consecutive execution failures of each collector",
            collector_consecutive_failures.clone(),
        );

        let observations = Family::<ObservationLabels, Counter>::default();
        registry.register(
            "vyos_exporter_observations",
            "Total observation events logged by collector, kind, and result",
            observations.clone(),
        );

        let observation_file_bytes = Gauge::default();
        registry.register(
            "vyos_exporter_observation_file_bytes",
            "Byte size of the most recently sealed observation file",
            observation_file_bytes.clone(),
        );

        let observation_records_written = Family::<ObservationWriteLabels, Counter>::default();
        registry.register(
            "vyos_exporter_observation_records_written",
            "Total observation records successfully written by kind and result",
            observation_records_written.clone(),
        );

        let observation_last_write = Gauge::default();
        registry.register(
            "vyos_exporter_observation_last_write_timestamp_seconds",
            "Epoch timestamp of the last written observation record",
            observation_last_write.clone(),
        );

        let observation_rotations = Family::<RotationLabels, Counter>::default();
        registry.register(
            "vyos_exporter_observation_rotations",
            "Total runs of file rotation / sealing by result",
            observation_rotations.clone(),
        );

        let observation_sealed_files = Gauge::default();
        registry.register(
            "vyos_exporter_observation_sealed_files",
            "Current count of sealed observation files awaiting collection",
            observation_sealed_files.clone(),
        );

        let observation_sealed_bytes = Gauge::default();
        registry.register(
            "vyos_exporter_observation_sealed_bytes",
            "Current total bytes of sealed observation files",
            observation_sealed_bytes.clone(),
        );

        let observation_oldest_sealed_age = Gauge::default();
        registry.register(
            "vyos_exporter_observation_oldest_sealed_age_seconds",
            "Age of the oldest sealed observation file on disk",
            observation_oldest_sealed_age.clone(),
        );

        let observation_emergency_deletions = Counter::default();
        registry.register(
            "vyos_exporter_observation_emergency_deletions",
            "Cumulative emergency deletion events due to age/byte bounds",
            observation_emergency_deletions.clone(),
        );

        let observation_data_loss_records = Counter::default();
        registry.register(
            "vyos_exporter_observation_data_loss_records",
            "Total count of observation records lost due to emergency deletions",
            observation_data_loss_records.clone(),
        );

        let observation_staging_quarantined = Counter::default();
        registry.register(
            "vyos_exporter_observation_staging_quarantined",
            "Total count of leftover staging files moved to quarantine on startup",
            observation_staging_quarantined.clone(),
        );

        let observation_write_failures = Counter::default();
        registry.register(
            "vyos_exporter_observation_write_failures",
            "Total failures attempting to write/stage observation records",
            observation_write_failures.clone(),
        );

        let observation_last_seal = Gauge::default();
        registry.register(
            "vyos_exporter_observation_last_seal_timestamp_seconds",
            "Epoch timestamp of the last successfully sealed observation file",
            observation_last_seal.clone(),
        );

        let observation_staging_files = Gauge::default();
        registry.register(
            "vyos_exporter_observation_staging_files",
            "Current count of active staging (.tmp) files",
            observation_staging_files.clone(),
        );

        let state_store_failures = Family::<CollectorLabels, Counter>::default();
        registry.register(
            "vyos_exporter_state_store_failures",
            "Total failures persisting collector baseline state to disk",
            state_store_failures.clone(),
        );

        let metrics = SelfMetrics {
            build_info,
            collector_runs,
            collector_duration,
            collector_last_success,
            collector_consecutive_failures,
            observations,
            observation_file_bytes,
            observation_records_written,
            observation_last_write,
            observation_rotations,
            observation_sealed_files,
            observation_sealed_bytes,
            observation_oldest_sealed_age,
            observation_emergency_deletions,
            observation_data_loss_records,
            observation_staging_quarantined,
            observation_write_failures,
            observation_last_seal,
            observation_staging_files,
            state_store_failures,
        };

        // Initialize build info series in production registry
        metrics
            .build_info
            .get_or_create(&BuildInfoLabels {
                version: env!("VYOS_EXPORTER_BUILD_VERSION"),
                revision: env!("VYOS_EXPORTER_GIT_REV"),
            })
            .set(1);

        metrics
    }
}

/// Renders the registry metrics into an OpenMetrics text format string.
/// Leverages a pre-sized string buffer utilizing the provided size hint.
pub fn render(registry: &Registry, size_hint: &AtomicUsize) -> String {
    let mut buf = String::new();
    let hint = size_hint.load(Ordering::Relaxed);
    if hint > 0 {
        buf.reserve(hint);
    }

    if encode(&mut buf, registry).is_ok() {
        size_hint.store(buf.len(), Ordering::Relaxed);
    }
    buf
}

/// A cache holding the last successful typed result of a collector run.
/// Scrapes read this lock-free; collectors overwrite it via `store()`.
#[derive(Debug)]
pub struct CachedSnapshot<T> {
    inner: ArcSwapOption<(Instant, T)>,
}

impl<T> CachedSnapshot<T> {
    /// Creates a new empty `CachedSnapshot`.
    pub fn new() -> Self {
        Self {
            inner: ArcSwapOption::new(None),
        }
    }

    /// Stores a new result with the current monotonic timestamp.
    pub fn store(&self, data: T) {
        self.inner.store(Some(Arc::new((Instant::now(), data))));
    }

    /// Returns the cached snapshot, if present.
    pub fn load(&self) -> Option<Arc<(Instant, T)>> {
        self.inner.load_full()
    }

    /// Returns the cached snapshot only if it is younger than `max_age`.
    /// A collector that stops producing snapshots (dead/failing) stops
    /// exporting series once its last snapshot ages out — metrics never go
    /// permanently stale.
    pub fn load_fresh(&self, max_age: Duration) -> Option<Arc<(Instant, T)>> {
        let snap = self.inner.load_full()?;
        if snap.0.elapsed() <= max_age {
            Some(snap)
        } else {
            None
        }
    }

    /// Clears the cached snapshot.
    pub fn clear(&self) {
        self.inner.store(None);
    }
}

impl<T> Default for CachedSnapshot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_self_metrics_registration() {
        let mut registry = Registry::default();
        let _metrics = SelfMetrics::new(&mut registry);

        let size_hint = AtomicUsize::new(0);
        let rendered = render(&registry, &size_hint);
        assert!(rendered.contains("vyos_exporter_build_info"));
        assert!(rendered.contains("version="));
        assert!(size_hint.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn test_cached_snapshot() {
        let cache = CachedSnapshot::new();
        assert!(cache.load().is_none());

        cache.store(42);
        let loaded = cache.load().unwrap();
        assert_eq!(loaded.1, 42);

        cache.clear();
        assert!(cache.load().is_none());
    }
}
