//! Services collector — systemd unit health (source_type `vyos_service`).
//!
//! The configured unit list (`services` + `optional_services`) is queried in a
//! single `systemctl show` invocation. Expectation is declared by configuration
//! (REQ §8.9): units under `services` get `vyos_service_expected 1`, units under
//! `optional_services` get `0`. Emits a `service_state_changed` event on
//! ActiveState transitions. Follows the cached-snapshot render pattern.

use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use crate::sources::operations;

const SOURCE_TYPE: &str = "vyos_service";

/// Label carrying a single service (unit) name.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct ServiceLabel {
    service: String,
}

/// One parsed unit's state.
#[derive(Debug, Clone)]
struct Unit {
    name: String,
    active: bool,
    failed: bool,
    active_state: String,
    restarts: u64,
    active_enter_monotonic_us: u64,
    expected: bool,
}

/// Parsed services snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct ServicesData {
    units: Vec<Unit>,
}

/// Services collector over a configured unit list, with a cached snapshot.
pub struct ServicesCollector {
    cache: Arc<CachedSnapshot<ServicesData>>,
    /// Expected units (feature configured); expected = 1.
    services: Vec<String>,
    /// Optional units (installed but not paged); expected = 0.
    optional_services: Vec<String>,
    interval: Duration,
    timeout: Duration,
}

impl ServicesCollector {
    /// Creates a new collector over the configured unit lists.
    pub fn new(
        interval: Duration,
        timeout: Duration,
        services: Vec<String>,
        optional_services: Vec<String>,
    ) -> (Self, ServicesRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                services,
                optional_services,
                interval,
                timeout,
            },
            ServicesRender {
                cache,
                max_age: interval * 3,
            },
        )
    }

    fn all_units(&self) -> Vec<String> {
        let mut v = Vec::with_capacity(self.services.len() + self.optional_services.len());
        v.extend(self.services.iter().cloned());
        v.extend(self.optional_services.iter().cloned());
        v
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct ServicesRender {
    cache: Arc<CachedSnapshot<ServicesData>>,
    max_age: Duration,
}

impl PromCollector for ServicesRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;
        if data.units.is_empty() {
            return Ok(());
        }

        let up = Family::<ServiceLabel, Gauge>::default();
        let failed = Family::<ServiceLabel, Gauge>::default();
        let restarts = Family::<ServiceLabel, Counter>::default();
        let ts = Family::<ServiceLabel, Gauge>::default();
        let expected = Family::<ServiceLabel, Gauge>::default();

        for u in &data.units {
            let label = ServiceLabel {
                service: u.name.clone(),
            };
            up.get_or_create(&label).set(i64::from(u.active));
            failed.get_or_create(&label).set(i64::from(u.failed));
            restarts.get_or_create(&label).inc_by(u.restarts);
            // ActiveEnterTimestampMonotonic is microseconds since boot; expose as
            // monotonic seconds since boot (resets on reboot, not wall-clock).
            let secs = (u.active_enter_monotonic_us / 1_000_000) as i64;
            ts.get_or_create(&label).set(secs);
            expected.get_or_create(&label).set(i64::from(u.expected));
        }

        let m = encoder.encode_descriptor(
            "vyos_service_up",
            "Service active (1) or not (0)",
            None,
            up.metric_type(),
        )?;
        up.encode(m)?;
        let m = encoder.encode_descriptor(
            "vyos_service_failed",
            "Service in failed state (1) or not (0)",
            None,
            failed.metric_type(),
        )?;
        failed.encode(m)?;
        let m = encoder.encode_descriptor(
            "vyos_service_restarts",
            "Service restart count",
            None,
            restarts.metric_type(),
        )?;
        restarts.encode(m)?;
        let m = encoder.encode_descriptor(
            "vyos_service_active_enter_monotonic_seconds",
            "Service last active-enter time (monotonic seconds since boot)",
            None,
            ts.metric_type(),
        )?;
        ts.encode(m)?;
        let m = encoder.encode_descriptor(
            "vyos_service_expected",
            "Service is configuration-expected (1) or optional (0)",
            None,
            expected.metric_type(),
        )?;
        expected.encode(m)?;

        Ok(())
    }
}

/// Parses `systemctl show` blank-line-separated `key=value` blocks.
fn parse_units(bytes: &[u8], services: &[String]) -> Result<Vec<Unit>, CollectorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("systemctl show non-utf8: {e}")))?;

    let mut units = Vec::new();
    for block in text.split("\n\n") {
        if block.trim().is_empty() {
            continue;
        }
        let mut id = None;
        let mut active_state = String::new();
        let mut nrestarts = 0u64;
        let mut active_enter = 0u64;
        for line in block.lines() {
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            match key {
                "Id" => id = Some(val.to_string()),
                "ActiveState" => active_state = val.to_string(),
                "NRestarts" => nrestarts = val.trim().parse().unwrap_or(0),
                "ActiveEnterTimestampMonotonic" => active_enter = val.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        let Some(name) = id else { continue };
        units.push(Unit {
            active: active_state == "active",
            failed: active_state == "failed",
            active_state,
            restarts: nrestarts,
            active_enter_monotonic_us: active_enter,
            expected: services.contains(&name),
            name,
        });
    }
    Ok(units)
}

impl ServicesCollector {
    fn event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        service: &str,
        prior: &str,
        new_state: &str,
    ) -> ObservationRecord {
        let content_key = format!("{prior}->{new_state}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            service,
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("prior_state".to_string(), serde_json::json!(prior));
        attributes.insert("new_state".to_string(), serde_json::json!(new_state));
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some("service_state_changed"),
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: Some(new_state.to_string()),
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes,
        }
    }
}

/// Persisted state: unit name -> last ActiveState.
type ServiceState = BTreeMap<String, String>;

#[async_trait]
impl Collector for ServicesCollector {
    fn name(&self) -> &'static str {
        "services"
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
        let units_arg = self.all_units();
        let payload = ctx
            .runner
            .run_with_args(&operations::SYSTEMCTL_SHOW, &units_arg, self.timeout())
            .await?;
        let units = parse_units(&payload.bytes, &self.services)?;

        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<ServiceState>(self.name());
        let baseline: Option<&ServiceState> = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut records = Vec::new();
        let mut current: ServiceState = BTreeMap::new();
        for u in &units {
            current.insert(u.name.clone(), u.active_state.clone());
            let changed = baseline
                .and_then(|base| base.get(&u.name))
                .filter(|prior| *prior != &u.active_state);
            if let Some(prior) = changed {
                records.push(Self::event(meta, now, &u.name, prior, &u.active_state));
            }
        }

        self.cache.store(ServicesData { units });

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
                    data: current,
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
            collector: "services",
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
    async fn test_services_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) = ServicesCollector::new(
            Duration::from_secs(30),
            Duration::from_secs(5),
            vec![
                "vyos-firewall.service".to_string(),
                "vyos-dhcp.service".to_string(),
            ],
            vec!["vyos-suricata.service".to_string()],
        );
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_service_up"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_service_up{service=\"vyos-firewall.service\"} 1"));
        assert!(out.contains("vyos_service_failed{service=\"vyos-suricata.service\"} 1"));
        assert!(out.contains("vyos_service_restarts_total{service=\"vyos-suricata.service\"} 3"));
        // Monotonic active-enter exposed honestly (15234567us -> 15s), not as a
        // wall-clock timestamp.
        assert!(out.contains(
            "vyos_service_active_enter_monotonic_seconds{service=\"vyos-firewall.service\"} 15"
        ));
        assert!(!out.contains("vyos_service_state_change_timestamp_seconds"));
        // firewall + dhcp expected (in services), suricata optional -> 0
        assert!(out.contains("vyos_service_expected{service=\"vyos-firewall.service\"} 1"));
        assert!(out.contains("vyos_service_expected{service=\"vyos-suricata.service\"} 0"));
    }

    #[tokio::test]
    async fn test_services_state_change_event() {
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
        let (collector, _render) = ServicesCollector::new(
            Duration::from_secs(30),
            Duration::from_secs(5),
            vec!["vyos-firewall.service".to_string()],
            vec![],
        );

        // Cycle 1: baseline, no events.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Cycle 2: firewall flips active -> failed.
        runner.with_payload(
            "systemctl_show",
            b"Id=vyos-firewall.service\nActiveState=failed\nNRestarts=1\nActiveEnterTimestampMonotonic=0\n".to_vec(),
        );
        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(ctx);
        let _ = drainer.await;
    }
}
