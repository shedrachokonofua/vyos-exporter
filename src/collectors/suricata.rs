//! Suricata IDS collector (source_type `vyos_suricata`).
//!
//! Each suricatasc op is independently optional: a missing one leaves its
//! metrics absent and marks the cycle partial (handled by the runtime via the
//! returned error only when ALL fail; a single missing op is tolerated here).
//! A `return != "OK"` is a `command_failed`. Missing counter paths are omitted,
//! never zero. Emits a `suricata_ruleset_reloaded` event on rule-count change.
//! Follows the cached-snapshot render pattern (see `conntrack.rs`).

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

const SOURCE_TYPE: &str = "vyos_suricata";

/// Label carrying an interface name.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct IfaceLabel {
    interface: String,
}

/// Parsed Suricata snapshot rendered on scrape. `None` fields are omitted.
#[derive(Debug, Clone, Default)]
struct SuricataData {
    capture_packets: Option<u64>,
    capture_drops: Option<u64>,
    decoder_packets: Option<u64>,
    decoder_invalid: Option<u64>,
    uptime_seconds: Option<u64>,
    rules_loaded: Option<u64>,
    rules_failed: Option<u64>,
    alerts: Option<u64>,
    alert_queue_overflow: Option<u64>,
    alerts_suppressed: Option<u64>,
    flow_memuse: Option<u64>,
    flow_memcap_events: Option<u64>,
    emergency_mode_entered: Option<u64>,
    eve_last_write_seconds: Option<i64>,
    rule_update_seconds: Option<i64>,
    /// (interface, packets, drops, invalid_checksums)
    iface: Vec<(String, u64, u64, u64)>,
}

/// Suricata collector; optional configured interface names for iface-stat.
pub struct SuricataCollector {
    cache: Arc<CachedSnapshot<SuricataData>>,
    interfaces: Vec<String>,
    interval: Duration,
    timeout: Duration,
}

impl SuricataCollector {
    /// Creates a new collector over the configured interface list.
    pub fn new(
        interval: Duration,
        timeout: Duration,
        interfaces: Vec<String>,
    ) -> (Self, SuricataRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interfaces,
                interval,
                timeout,
            },
            SuricataRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct SuricataRender {
    cache: Arc<CachedSnapshot<SuricataData>>,
    max_age: Duration,
}

fn encode_counter_opt(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    value: Option<u64>,
) -> Result<(), std::fmt::Error> {
    let Some(v) = value else { return Ok(()) };
    let c = prometheus_client::metrics::counter::Counter::<u64>::default();
    c.inc_by(v);
    let m = encoder.encode_descriptor(name, help, None, c.metric_type())?;
    c.encode(m)
}

fn encode_gauge_opt(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    value: Option<i64>,
) -> Result<(), std::fmt::Error> {
    let Some(v) = value else { return Ok(()) };
    let g = Gauge::<i64>::default();
    g.set(v);
    let m = encoder.encode_descriptor(name, help, None, g.metric_type())?;
    g.encode(m)
}

impl PromCollector for SuricataRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let d = &snap.1;

        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_capture_packets",
            "Capture kernel packets",
            d.capture_packets,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_capture_drops",
            "Capture kernel drops",
            d.capture_drops,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_decoder_packets",
            "Decoder packets",
            d.decoder_packets,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_decoder_invalid",
            "Decoder invalid packets",
            d.decoder_invalid,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_alerts",
            "Detection alerts",
            d.alerts,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_alert_queue_overflow",
            "Alert queue overflows",
            d.alert_queue_overflow,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_alerts_suppressed",
            "Alerts suppressed",
            d.alerts_suppressed,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_flow_memcap_events",
            "Flow memcap events",
            d.flow_memcap_events,
        )?;
        encode_counter_opt(
            &mut encoder,
            "vyos_suricata_emergency_mode_entered",
            "Emergency mode entries",
            d.emergency_mode_entered,
        )?;

        // Gauges (not counters).
        if let Some(v) = d.uptime_seconds {
            encode_gauge_opt(
                &mut encoder,
                "vyos_suricata_uptime_seconds",
                "Engine uptime",
                Some(v as i64),
            )?;
        }
        if let Some(v) = d.rules_loaded {
            encode_gauge_opt(
                &mut encoder,
                "vyos_suricata_rules_loaded",
                "Rules loaded",
                Some(v as i64),
            )?;
        }
        if let Some(v) = d.rules_failed {
            encode_gauge_opt(
                &mut encoder,
                "vyos_suricata_rules_failed",
                "Rules failed",
                Some(v as i64),
            )?;
        }
        if let Some(v) = d.flow_memuse {
            encode_gauge_opt(
                &mut encoder,
                "vyos_suricata_flow_memuse_bytes",
                "Flow memory in use",
                Some(v as i64),
            )?;
        }
        encode_gauge_opt(
            &mut encoder,
            "vyos_suricata_eve_last_write_timestamp_seconds",
            "eve.json last write time",
            d.eve_last_write_seconds,
        )?;
        encode_gauge_opt(
            &mut encoder,
            "vyos_suricata_rule_update_timestamp_seconds",
            "Ruleset last reload time",
            d.rule_update_seconds,
        )?;

        if !d.iface.is_empty() {
            let pkts =
                Family::<IfaceLabel, prometheus_client::metrics::counter::Counter>::default();
            let drops =
                Family::<IfaceLabel, prometheus_client::metrics::counter::Counter>::default();
            let invalid =
                Family::<IfaceLabel, prometheus_client::metrics::counter::Counter>::default();
            for (iface, p, dr, inv) in &d.iface {
                let label = IfaceLabel {
                    interface: iface.clone(),
                };
                pkts.get_or_create(&label).inc_by(*p);
                drops.get_or_create(&label).inc_by(*dr);
                invalid.get_or_create(&label).inc_by(*inv);
            }
            let m = encoder.encode_descriptor(
                "vyos_suricata_iface_packets",
                "Per-interface packets",
                None,
                pkts.metric_type(),
            )?;
            pkts.encode(m)?;
            let m = encoder.encode_descriptor(
                "vyos_suricata_iface_drops",
                "Per-interface drops",
                None,
                drops.metric_type(),
            )?;
            drops.encode(m)?;
            let m = encoder.encode_descriptor(
                "vyos_suricata_iface_invalid_checksums",
                "Per-interface invalid checksums",
                None,
                invalid.metric_type(),
            )?;
            invalid.encode(m)?;
        }

        Ok(())
    }
}

/// Extracts the `message` object from a suricatasc reply, erroring on
/// `return != "OK"`.
fn suricata_message(bytes: &[u8], op: &str) -> Result<serde_json::Value, CollectorError> {
    let root: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("suricata {op} JSON: {e}")))?;
    let ret = root.get("return").and_then(|r| r.as_str()).unwrap_or("");
    if ret != "OK" {
        return Err(CollectorError::Internal(format!(
            "suricata {op} returned {ret}"
        )));
    }
    Ok(root
        .get("message")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

fn u64_at(v: &serde_json::Value, path: &[&str]) -> Option<u64> {
    let mut cur = v;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_u64()
}

fn parse_counters(msg: &serde_json::Value, d: &mut SuricataData) {
    d.uptime_seconds = u64_at(msg, &["uptime"]);
    d.capture_packets = u64_at(msg, &["capture", "kernel_packets"]);
    d.capture_drops = u64_at(msg, &["capture", "kernel_drops"]);
    d.decoder_packets = u64_at(msg, &["decoder", "pkts"]);
    d.decoder_invalid = u64_at(msg, &["decoder", "invalid"]);
    d.alerts = u64_at(msg, &["detect", "alert"]);
    d.alert_queue_overflow = u64_at(msg, &["detect", "alert_queue_overflow"]);
    d.alerts_suppressed = u64_at(msg, &["detect", "alerts_suppressed"]);
    d.flow_memuse = u64_at(msg, &["flow", "memuse"]);
    d.flow_memcap_events = u64_at(msg, &["flow", "memcap"]);
    d.emergency_mode_entered = u64_at(msg, &["flow", "emerg_mode_entered"]);
    // detect.engines[0].rules_loaded fallback for dump-counters.
    if d.rules_loaded.is_none() {
        d.rules_loaded = msg
            .get("detect")
            .and_then(|de| de.get("engines"))
            .and_then(|e| e.as_array())
            .and_then(|a| a.first())
            .and_then(|e0| e0.get("rules_loaded"))
            .and_then(|r| r.as_u64());
    }
}

fn parse_ruleset(msg: &serde_json::Value, d: &mut SuricataData) {
    // Authoritative rules_loaded/failed from ruleset-stats.
    if let Some(v) = u64_at(msg, &["rules_loaded"]) {
        d.rules_loaded = Some(v);
    }
    if let Some(v) = u64_at(msg, &["rules_failed"]) {
        d.rules_failed = Some(v);
    }
    if let Some(v) = u64_at(msg, &["last_reload"]) {
        d.rule_update_seconds = Some(v as i64);
    }
}

impl SuricataCollector {
    fn reload_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        prior: u64,
        new_loaded: u64,
    ) -> ObservationRecord {
        let content_key = format!("{prior}->{new_loaded}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            "suricata_ruleset_reloaded",
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("prior_rules_loaded".to_string(), serde_json::json!(prior));
        attributes.insert(
            "new_rules_loaded".to_string(),
            serde_json::json!(new_loaded),
        );
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some("suricata_ruleset_reloaded"),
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

/// Persisted rule count for reload detection.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct SuricataState {
    rules_loaded: u64,
}

#[async_trait]
impl Collector for SuricataCollector {
    fn name(&self) -> &'static str {
        "suricata"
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
        let mut data = SuricataData::default();
        let mut any_ok = false;

        // counters (independently optional)
        if let Ok(payload) = ctx
            .runner
            .run(&operations::SURICATA_COUNTERS, self.timeout())
            .await
        {
            let msg = suricata_message(&payload.bytes, "counters")?;
            parse_counters(&msg, &mut data);
            any_ok = true;
        }

        // ruleset-stats (authoritative rule counts)
        if let Ok(payload) = ctx
            .runner
            .run(&operations::SURICATA_RULESET_STATS, self.timeout())
            .await
        {
            let msg = suricata_message(&payload.bytes, "ruleset")?;
            parse_ruleset(&msg, &mut data);
            any_ok = true;
        }

        // eve.json freshness (FileStat)
        if let Ok(payload) = ctx
            .runner
            .run(&operations::SURICATA_EVE_STAT, self.timeout())
            .await
        {
            let stat: serde_json::Value =
                serde_json::from_slice(&payload.bytes).unwrap_or(serde_json::Value::Null);
            if let Some(ms) = u64_at(&stat, &["mtime_unix_ms"]) {
                data.eve_last_write_seconds = Some((ms / 1000) as i64);
                any_ok = true;
            }
        }

        // per-interface stats (independently optional)
        for iface in &self.interfaces {
            let args = [
                format!("iface-stat {iface}"),
                "/run/suricata/suricata.socket".to_string(),
            ];
            if let Ok(payload) = ctx
                .runner
                .run_with_args(&operations::SURICATA_IFACE_STAT, &args, self.timeout())
                .await
            {
                let msg = suricata_message(&payload.bytes, "iface")?;
                let pkts = u64_at(&msg, &["pkts"]).unwrap_or(0);
                let drops = u64_at(&msg, &["drop"]).unwrap_or(0);
                let invalid = u64_at(&msg, &["invalid-checksums"]).unwrap_or(0);
                data.iface.push((iface.clone(), pkts, drops, invalid));
                any_ok = true;
            }
        }

        if !any_ok {
            return Err(CollectorError::Source(
                crate::sources::SourceError::NotFound("no suricata op succeeded".to_string()),
            ));
        }

        // Ruleset-reload event on rules_loaded change.
        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<SuricataState>(self.name());
        let baseline = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| p.data.rules_loaded);

        let mut records = Vec::new();
        let reload = baseline
            .zip(data.rules_loaded)
            .filter(|(prior, new)| prior != new);
        if let Some((prior, new_loaded)) = reload {
            records.push(Self::reload_event(meta, now, prior, new_loaded));
        }

        let rules_loaded = data.rules_loaded;
        self.cache.store(data);

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            obs.write_snapshot(meta.clone(), records, now).await?;
        }

        if let (true, Some(loaded)) = (is_complete, rules_loaded) {
            let _ = ctx.state.store(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: SuricataState {
                        rules_loaded: loaded,
                    },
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
    use crate::sources::SourceError;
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
            snapshot_id: Ulid::new(),
            collector: "suricata",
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
    async fn test_suricata_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) = SuricataCollector::new(
            Duration::from_secs(30),
            Duration::from_secs(5),
            vec!["eth0".to_string()],
        );
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_suricata_capture_packets"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_suricata_capture_packets_total 15234567"));
        assert!(out.contains("vyos_suricata_alerts_total 892"));
        assert!(out.contains("vyos_suricata_rules_loaded 28451"));
        assert!(out.contains("vyos_suricata_iface_packets_total{interface=\"eth0\"} 15234567"));
    }

    #[tokio::test]
    async fn test_suricata_missing_op_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        // counters op unavailable; ruleset still succeeds.
        runner.with_error(
            "suricata_counters",
            SourceError::NotFound("socket down".to_string()),
        );
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            SuricataCollector::new(Duration::from_secs(30), Duration::from_secs(5), vec![]);
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        // capture metrics absent (counters op failed), rules present.
        assert!(!out.contains("vyos_suricata_capture_packets"));
        assert!(out.contains("vyos_suricata_rules_loaded 28451"));
    }

    #[tokio::test]
    async fn test_suricata_return_not_ok_is_error() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload(
            "suricata_counters",
            br#"{"message":{},"return":"NOK"}"#.to_vec(),
        );
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            SuricataCollector::new(Duration::from_secs(30), Duration::from_secs(5), vec![]);

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Internal(_)));
    }

    #[tokio::test]
    async fn test_suricata_ruleset_reload_event() {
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
            SuricataCollector::new(Duration::from_secs(30), Duration::from_secs(5), vec![]);

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Rules reloaded (count changes).
        runner.with_payload(
            "suricata_ruleset_stats",
            br#"{"message":{"rules_loaded":29000,"rules_failed":0},"return":"OK"}"#.to_vec(),
        );
        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(ctx);
        let _ = drainer.await;
    }
}
