//! NTP/chrony collector (source_type `vyos_ntp`, collector name `time`).
//!
//! Metrics for chrony tracking and per-source reachability, plus an
//! `ntp_sync_changed` event when the synchronized flag flips. Follows the
//! cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use crate::sources::operations;

const SOURCE_TYPE: &str = "vyos_ntp";

type F64Gauge = Gauge<f64, std::sync::atomic::AtomicU64>;

/// Labels for per-source metrics.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct SourceLabels {
    source_slot: String,
    selected: &'static str,
}

/// Labels carrying only the source slot.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct SlotLabel {
    source_slot: String,
}

/// One parsed source row.
#[derive(Debug, Clone)]
struct Source {
    slot: usize,
    selected: bool,
    reachable: bool,
    last_rx_seconds: i64,
}

/// Parsed NTP snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct NtpData {
    synchronized: bool,
    stratum: Option<i64>,
    system_offset: Option<f64>,
    last_offset: Option<f64>,
    rms_offset: Option<f64>,
    root_delay: Option<f64>,
    root_dispersion: Option<f64>,
    frequency_ppm: Option<f64>,
    skew_ppm: Option<f64>,
    sources: Vec<Source>,
}

/// NTP collector with a lock-free cached snapshot.
pub struct NtpCollector {
    cache: Arc<CachedSnapshot<NtpData>>,
    interval: Duration,
    timeout: Duration,
}

impl NtpCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, NtpRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            NtpRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct NtpRender {
    cache: Arc<CachedSnapshot<NtpData>>,
    max_age: Duration,
}

fn encode_f64(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    value: Option<f64>,
) -> Result<(), std::fmt::Error> {
    let Some(v) = value else { return Ok(()) };
    let g = F64Gauge::default();
    g.set(v);
    let m = encoder.encode_descriptor(name, help, None, g.metric_type())?;
    g.encode(m)
}

impl PromCollector for NtpRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let d = &snap.1;

        let sync = Gauge::<i64>::default();
        sync.set(i64::from(d.synchronized));
        let m = encoder.encode_descriptor(
            "vyos_ntp_synchronized",
            "Whether the clock is synchronized (1) or not (0)",
            None,
            sync.metric_type(),
        )?;
        sync.encode(m)?;

        if let Some(stratum) = d.stratum {
            let g = Gauge::<i64>::default();
            g.set(stratum);
            let m = encoder.encode_descriptor(
                "vyos_ntp_stratum",
                "NTP stratum",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }

        encode_f64(
            &mut encoder,
            "vyos_ntp_system_offset_seconds",
            "System time offset",
            d.system_offset,
        )?;
        encode_f64(
            &mut encoder,
            "vyos_ntp_last_offset_seconds",
            "Last measured offset",
            d.last_offset,
        )?;
        encode_f64(
            &mut encoder,
            "vyos_ntp_rms_offset_seconds",
            "RMS offset",
            d.rms_offset,
        )?;
        encode_f64(
            &mut encoder,
            "vyos_ntp_root_delay_seconds",
            "Root delay",
            d.root_delay,
        )?;
        encode_f64(
            &mut encoder,
            "vyos_ntp_root_dispersion_seconds",
            "Root dispersion",
            d.root_dispersion,
        )?;
        encode_f64(
            &mut encoder,
            "vyos_ntp_frequency_error_ppm",
            "Frequency error (ppm)",
            d.frequency_ppm,
        )?;
        encode_f64(&mut encoder, "vyos_ntp_skew_ppm", "Skew (ppm)", d.skew_ppm)?;

        if !d.sources.is_empty() {
            let reachable = Family::<SourceLabels, Gauge>::default();
            let last_rx = Family::<SlotLabel, Gauge>::default();
            for s in &d.sources {
                let slot = s.slot.to_string();
                reachable
                    .get_or_create(&SourceLabels {
                        source_slot: slot.clone(),
                        selected: if s.selected { "true" } else { "false" },
                    })
                    .set(i64::from(s.reachable));
                last_rx
                    .get_or_create(&SlotLabel { source_slot: slot })
                    .set(s.last_rx_seconds);
            }
            let m = encoder.encode_descriptor(
                "vyos_ntp_source_reachable",
                "Whether an NTP source is reachable (reach register != 0)",
                None,
                reachable.metric_type(),
            )?;
            reachable.encode(m)?;
            let m = encoder.encode_descriptor(
                "vyos_ntp_source_last_rx_seconds",
                "Seconds since last sample from the source",
                None,
                last_rx.metric_type(),
            )?;
            last_rx.encode(m)?;
        }

        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum NumberValue {
    Number(f64),
    Text(String),
}

impl NumberValue {
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            Self::Text(value) => value.parse().ok(),
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(value) => Some(*value as i64),
            Self::Text(value) => value.parse().ok(),
        }
    }
}

#[derive(serde::Deserialize)]
struct RawTracking {
    stratum: Option<NumberValue>,
    leap_status: Option<String>,
    #[serde(alias = "system_time")]
    system_time_offset: Option<NumberValue>,
    last_offset: Option<NumberValue>,
    rms_offset: Option<NumberValue>,
    root_delay: Option<NumberValue>,
    root_dispersion: Option<NumberValue>,
    frequency: Option<NumberValue>,
    skew: Option<NumberValue>,
}

#[derive(serde::Deserialize)]
struct RawSource {
    #[serde(default)]
    state: String,
    reach: Option<NumberValue>,
    last_rx: Option<NumberValue>,
}

#[derive(serde::Deserialize)]
struct RawSourceColumns {
    #[serde(default)]
    s: Vec<String>,
    #[serde(default)]
    reach: Vec<String>,
    #[serde(default)]
    last_rx: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RawSources {
    Rows(Vec<RawSource>),
    Columns(RawSourceColumns),
}

fn parse_tracking(bytes: &[u8], data: &mut NtpData) -> Result<(), CollectorError> {
    let t: RawTracking = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ntp tracking JSON: {e}")))?;
    // Synchronized iff leap status is not the chrony "Not synchronised" state.
    let leap = t.leap_status.unwrap_or_default();
    data.synchronized = !leap.eq_ignore_ascii_case("Not synchronised") && !leap.is_empty();
    data.stratum = t.stratum.as_ref().and_then(NumberValue::as_i64);
    data.system_offset = t.system_time_offset.as_ref().and_then(NumberValue::as_f64);
    data.last_offset = t.last_offset.as_ref().and_then(NumberValue::as_f64);
    data.rms_offset = t.rms_offset.as_ref().and_then(NumberValue::as_f64);
    data.root_delay = t.root_delay.as_ref().and_then(NumberValue::as_f64);
    data.root_dispersion = t.root_dispersion.as_ref().and_then(NumberValue::as_f64);
    data.frequency_ppm = t.frequency.as_ref().and_then(NumberValue::as_f64);
    data.skew_ppm = t.skew.as_ref().and_then(NumberValue::as_f64);
    Ok(())
}

fn parse_sources(bytes: &[u8], data: &mut NtpData) -> Result<(), CollectorError> {
    let raw: RawSources = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ntp sources JSON: {e}")))?;
    match raw {
        RawSources::Rows(rows) => {
            for (slot, row) in rows.into_iter().enumerate() {
                data.sources.push(Source {
                    slot,
                    selected: row.state == "*",
                    reachable: row
                        .reach
                        .as_ref()
                        .and_then(NumberValue::as_i64)
                        .is_some_and(|value| value != 0),
                    last_rx_seconds: row
                        .last_rx
                        .as_ref()
                        .and_then(NumberValue::as_i64)
                        .unwrap_or(-1),
                });
            }
        }
        RawSources::Columns(columns) => {
            let len = columns
                .s
                .len()
                .max(columns.reach.len())
                .max(columns.last_rx.len());
            for slot in 0..len {
                data.sources.push(Source {
                    slot,
                    selected: columns.s.get(slot).is_some_and(|state| state == "*"),
                    reachable: columns
                        .reach
                        .get(slot)
                        .and_then(|value| value.parse::<u64>().ok())
                        .is_some_and(|value| value != 0),
                    last_rx_seconds: columns
                        .last_rx
                        .get(slot)
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(-1),
                });
            }
        }
    }
    Ok(())
}

impl NtpCollector {
    fn sync_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        prior: bool,
        new_sync: bool,
        stratum: Option<i64>,
    ) -> ObservationRecord {
        let content_key = format!("{prior}->{new_sync}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            "ntp_sync_changed",
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("prior_synchronized".to_string(), serde_json::json!(prior));
        attributes.insert("new_synchronized".to_string(), serde_json::json!(new_sync));
        if let Some(s) = stratum {
            attributes.insert("stratum".to_string(), serde_json::json!(s));
        }
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some("ntp_sync_changed"),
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

/// Persisted sync flag for flip detection.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct NtpState {
    synchronized: bool,
}

#[async_trait]
impl Collector for NtpCollector {
    fn name(&self) -> &'static str {
        "time"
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
        let mut data = NtpData::default();

        let tracking = ctx
            .runner
            .run(&operations::NTP_TRACKING, self.timeout())
            .await?;
        parse_tracking(&tracking.bytes, &mut data)?;

        let sources = ctx
            .runner
            .run(&operations::NTP_SOURCES, self.timeout())
            .await?;
        parse_sources(&sources.bytes, &mut data)?;

        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<NtpState>(self.name());
        let baseline = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| p.data.synchronized);

        let mut records = Vec::new();
        let flipped = baseline.filter(|prior| *prior != data.synchronized);
        if let Some(prior_sync) = flipped {
            records.push(Self::sync_event(
                meta,
                now,
                prior_sync,
                data.synchronized,
                data.stratum,
            ));
        }

        let synchronized = data.synchronized;
        self.cache.store(data);

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            obs.write_snapshot(meta.clone(), records, now).await?;
        }

        if is_complete {
            ctx.store_state(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: NtpState { synchronized },
                },
            );
        }

        Ok(CycleReport { records_emitted })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::outputs::observations::DeliveryHandle;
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

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "time",
            source_type: SOURCE_TYPE,
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        }
    }

    fn ctx_with(
        runner: Arc<FixtureRunner>,
        state_dir: PathBuf,
        obs: Option<DeliveryHandle>,
    ) -> (CollectorCtx, Registry) {
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner,
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: obs,
            state: Arc::new(StateStore::new(state_dir)),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    #[tokio::test]
    async fn test_ntp_name_is_time() {
        let (collector, _r) = NtpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        assert_eq!(collector.name(), "time");
    }

    #[tokio::test]
    async fn test_ntp_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            NtpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_ntp_synchronized"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_ntp_synchronized 1"));
        assert!(out.contains("vyos_ntp_stratum 2"));
        assert!(out.contains("vyos_ntp_source_reachable{source_slot=\"0\",selected=\"true\"} 1"));
        // slot 2 has reach 0 -> not reachable
        assert!(out.contains("vyos_ntp_source_reachable{source_slot=\"2\",selected=\"false\"} 0"));
    }

    #[test]
    fn test_ntp_live_column_shape_parse() {
        let tracking = br#"{
          "stratum":"3",
          "system_time":"0.000084307",
          "last_offset":"-0.000028270",
          "rms_offset":"0.000137313",
          "frequency":"-67.946",
          "skew":"0.051",
          "root_delay":"0.027988996",
          "root_dispersion":"0.028326174",
          "leap_status":"Normal"
        }"#;
        let sources = br#"{
          "m":["^","^","^"],
          "s":["*","+","-"],
          "name_ip_address":["192.0.2.1","192.0.2.2","192.0.2.3"],
          "stratum":["2","3","2"],
          "poll":["10","10","10"],
          "reach":["377","377","0"],
          "last_rx":["935","838","729"]
        }"#;
        let mut data = NtpData::default();

        parse_tracking(tracking, &mut data).unwrap();
        parse_sources(sources, &mut data).unwrap();

        assert!(data.synchronized);
        assert_eq!(data.stratum, Some(3));
        assert_eq!(data.system_offset, Some(0.000084307));
        assert_eq!(data.sources.len(), 3);
        assert!(data.sources[0].selected);
        assert!(data.sources[0].reachable);
        assert!(!data.sources[2].reachable);
        assert_eq!(data.sources[2].last_rx_seconds, 729);
    }

    #[tokio::test]
    async fn test_ntp_sync_flip_event() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(4);
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                c2.fetch_add(req.records.len(), std::sync::atomic::Ordering::SeqCst);
                let _ = req.reply.send(Ok(()));
            }
        });
        let (ctx, _registry) = ctx_with(
            runner.clone(),
            tmp.path().to_path_buf(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(5))),
        );
        let (collector, _render) =
            NtpCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        // Cycle 1: synchronized (Normal leap), no prior -> no event.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Cycle 2: flip to not synchronised.
        runner.with_payload(
            "ntp_tracking",
            br#"{"stratum":0,"leap_status":"Not synchronised"}"#.to_vec(),
        );
        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(ctx);
        let _ = drainer.await;
    }

    #[tokio::test]
    async fn test_ntp_bad_json_is_parse_error() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("ntp_tracking", b"not json".to_vec());
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            NtpCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }
}
