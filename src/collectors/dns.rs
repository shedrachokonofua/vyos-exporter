//! DNS forwarding collector — resolver cache and query outcome metrics.
//!
//! Metrics only. When DNS forwarding is unconfigured the op reports
//! `source_unavailable`; the cycle then resolves to that class (no metrics) and
//! logs at debug — an expected steady state, not an error. Follows the
//! cached-snapshot render pattern (see `conntrack.rs`).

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

/// Label for DNS query outcome.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct OutcomeLabel {
    outcome: &'static str,
}

/// Parsed DNS snapshot rendered on scrape. Absent fields stay `None` and are
/// omitted from the render (never emitted as zero).
#[derive(Debug, Clone, Default)]
struct DnsData {
    cache_entries: Option<u64>,
    cache_limit: Option<u64>,
    cache_bytes: Option<u64>,
    /// (outcome, count) for answered|servfail|timeout — only present fields.
    queries: Vec<(&'static str, u64)>,
}

/// DNS collector with a lock-free cached snapshot.
pub struct DnsCollector {
    cache: Arc<CachedSnapshot<DnsData>>,
    interval: Duration,
    timeout: Duration,
}

impl DnsCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, DnsRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            DnsRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct DnsRender {
    cache: Arc<CachedSnapshot<DnsData>>,
    max_age: Duration,
}

impl PromCollector for DnsRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;

        if let Some(v) = data.cache_entries {
            let g = Gauge::<i64>::default();
            g.set(v as i64);
            let m = encoder.encode_descriptor(
                "vyos_dns_cache_entries",
                "DNS resolver cache entries",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }
        if let Some(v) = data.cache_limit {
            let g = Gauge::<i64>::default();
            g.set(v as i64);
            let m = encoder.encode_descriptor(
                "vyos_dns_cache_limit",
                "DNS resolver cache capacity",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }
        if let Some(v) = data.cache_bytes {
            let g = Gauge::<i64>::default();
            g.set(v as i64);
            let m = encoder.encode_descriptor(
                "vyos_dns_cache_bytes",
                "DNS resolver cache size in bytes",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }
        if !data.queries.is_empty() {
            let fam = Family::<OutcomeLabel, Counter>::default();
            for (outcome, count) in &data.queries {
                fam.get_or_create(&OutcomeLabel { outcome }).inc_by(*count);
            }
            let m = encoder.encode_descriptor(
                "vyos_dns_queries",
                "DNS queries by outcome",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CounterValue {
    Number(u64),
    Text(String),
}

impl CounterValue {
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(value) => Some(*value),
            Self::Text(value) => value.parse().ok(),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum CacheSize {
    EntryLimit(u64),
    Bytes(String),
}

impl CacheSize {
    fn entry_limit(&self) -> Option<u64> {
        match self {
            Self::EntryLimit(value) => Some(*value),
            Self::Bytes(_) => None,
        }
    }

    fn bytes(&self) -> Option<u64> {
        let Self::Bytes(value) = self else {
            return None;
        };
        let mut parts = value.split_whitespace();
        let amount = parts.next()?.parse::<f64>().ok()?;
        let multiplier = match parts.next()?.to_ascii_lowercase().as_str() {
            "bytes" | "byte" | "b" => 1.0,
            "kbytes" | "kbyte" | "kb" | "kib" => 1024.0,
            "mbytes" | "mbyte" | "mb" | "mib" => 1024.0 * 1024.0,
            "gbytes" | "gbyte" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
            _ => return None,
        };
        Some((amount * multiplier).round() as u64)
    }
}

/// Query-outcome fields from the source (only present ones are mapped).
#[derive(serde::Deserialize)]
struct RawQueries {
    answered: Option<CounterValue>,
    servfail: Option<CounterValue>,
    timeout: Option<CounterValue>,
}

/// The DNS forwarding stats document. PowerDNS Recursor emits top-level
/// string counters; older VyOS fixtures expose numeric cache fields and a
/// nested query object. Support both shapes.
#[derive(serde::Deserialize)]
struct RawStats {
    cache_entries: Option<CounterValue>,
    cache_size: Option<CacheSize>,
    cache_bytes: Option<CounterValue>,
    max_cache_entries: Option<CounterValue>,
    queries: Option<RawQueries>,
    noerror_answers: Option<CounterValue>,
    servfail_answers: Option<CounterValue>,
    outgoing_timeouts: Option<CounterValue>,
}

fn push_query(data: &mut DnsData, outcome: &'static str, value: Option<&CounterValue>) {
    if let Some(value) = value.and_then(CounterValue::as_u64) {
        data.queries.push((outcome, value));
    }
}

fn parse_stats(bytes: &[u8]) -> Result<DnsData, CollectorError> {
    let raw: RawStats = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("dns forwarding stats JSON: {e}")))?;
    let mut data = DnsData {
        cache_entries: raw.cache_entries.as_ref().and_then(CounterValue::as_u64),
        cache_limit: raw
            .max_cache_entries
            .as_ref()
            .and_then(CounterValue::as_u64)
            .or_else(|| raw.cache_size.as_ref().and_then(CacheSize::entry_limit)),
        cache_bytes: raw
            .cache_bytes
            .as_ref()
            .and_then(CounterValue::as_u64)
            .or_else(|| raw.cache_size.as_ref().and_then(CacheSize::bytes)),
        queries: Vec::new(),
    };
    if let Some(queries) = raw.queries.as_ref() {
        push_query(&mut data, "answered", queries.answered.as_ref());
        push_query(&mut data, "servfail", queries.servfail.as_ref());
        push_query(&mut data, "timeout", queries.timeout.as_ref());
    } else {
        push_query(&mut data, "answered", raw.noerror_answers.as_ref());
        push_query(&mut data, "servfail", raw.servfail_answers.as_ref());
        push_query(&mut data, "timeout", raw.outgoing_timeouts.as_ref());
    }
    Ok(data)
}

#[async_trait]
impl Collector for DnsCollector {
    fn name(&self) -> &'static str {
        "dns"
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
        // DNS forwarding unconfigured surfaces as source_unavailable; propagate
        // it (the runtime records the class) and skip metrics. All source
        // errors auto-convert; the debug log documents the expected steady state.
        let payload = match ctx
            .runner
            .run(&operations::DNS_FORWARDING_STATS, self.timeout())
            .await
        {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!("dns forwarding stats unavailable: {e}");
                return Err(CollectorError::Source(e));
            }
        };

        let data = parse_stats(&payload.bytes)?;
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
    use crate::outputs::state_store::StateStore;
    use crate::sources::SourceError;
    use crate::sources::fixtures::FixtureRunner;
    use prometheus_client::registry::Registry;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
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
            state: Arc::new(StateStore::new(PathBuf::from("/tmp/vyos-test-state-dns"))),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "dns",
            source_type: "",
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn test_dns_cycle_and_render() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            DnsCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_dns_cache_entries"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_dns_cache_entries 4821"));
        assert!(out.contains("vyos_dns_cache_limit 10000"));
        assert!(out.contains("vyos_dns_queries_total{outcome=\"answered\"} 98213"));
        assert!(out.contains("vyos_dns_queries_total{outcome=\"servfail\"} 142"));
        // timeout absent from fixture -> not rendered
        assert!(!out.contains("outcome=\"timeout\""));
    }

    #[test]
    fn test_dns_live_powerdns_shape_parse() {
        let payload = br#"{
          "cache_entries":"318",
          "max_cache_entries":"50000",
          "cache_size":"94.10 kbytes",
          "noerror_answers":"10911555",
          "servfail_answers":"623",
          "outgoing_timeouts":"192"
        }"#;

        let data = parse_stats(payload).unwrap();

        assert_eq!(data.cache_entries, Some(318));
        assert_eq!(data.cache_limit, Some(50_000));
        assert_eq!(data.cache_bytes, Some(96_358));
        assert_eq!(
            data.queries,
            vec![
                ("answered", 10_911_555),
                ("servfail", 623),
                ("timeout", 192)
            ]
        );
    }

    #[tokio::test]
    async fn test_dns_source_unavailable_propagates() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error(
            "dns_forwarding_stats",
            SourceError::NotFound("dns forwarding not configured".to_string()),
        );
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            DnsCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert_eq!(err.class(), crate::error::ErrorClass::SourceUnavailable);
    }

    #[tokio::test]
    async fn test_dns_bad_json_is_parse_error() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("dns_forwarding_stats", b"not json".to_vec());
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            DnsCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }
}
