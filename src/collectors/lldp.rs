//! LLDP collector (source_type `vyos_lldp`, default disabled).
//!
//! Metric `vyos_lldp_neighbors{interface}` is a count only — neighbor
//! identifiers live in observations (REQ §8.13). Emits `kind="topology"`
//! observations and appeared/changed/disappeared events. Follows the
//! cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::collections::BTreeMap;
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

const SOURCE_TYPE: &str = "vyos_lldp";

/// Label carrying the local interface.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct IfaceLabel {
    interface: String,
}

/// One parsed LLDP neighbor.
#[derive(Debug, Clone)]
struct Neighbor {
    interface: String,
    system_name: String,
    chassis_id: String,
    chassis_id_type: String,
    port_id: String,
    port_id_type: String,
    mgmt_address: Option<String>,
}

impl Neighbor {
    fn key(&self) -> String {
        format!("{}|{}|{}", self.interface, self.chassis_id, self.port_id)
    }

    /// Content signature for change detection (system_name/port changes).
    fn content(&self) -> String {
        format!("{}|{}", self.system_name, self.port_id)
    }
}

/// Parsed LLDP snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct LldpData {
    /// interface -> neighbor count
    counts: BTreeMap<String, u64>,
}

/// LLDP collector with a lock-free cached snapshot.
pub struct LldpCollector {
    cache: Arc<CachedSnapshot<LldpData>>,
    interval: Duration,
    timeout: Duration,
}

impl LldpCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, LldpRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            LldpRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct LldpRender {
    cache: Arc<CachedSnapshot<LldpData>>,
    max_age: Duration,
}

impl PromCollector for LldpRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;
        if data.counts.is_empty() {
            return Ok(());
        }

        let fam = Family::<IfaceLabel, Gauge>::default();
        for (iface, count) in &data.counts {
            fam.get_or_create(&IfaceLabel {
                interface: iface.clone(),
            })
            .set(*count as i64);
        }
        let m = encoder.encode_descriptor(
            "vyos_lldp_neighbors",
            "LLDP neighbor count per interface",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
        Ok(())
    }
}

fn str_field(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

/// Parses lldpcli `-f json show neighbors details`.
///
/// Shape: `{"lldp":{"interface":[{name, chassis:{<sysname>:{id:{type,value},
/// name, mgmt-ip}}, port:{id:{type,value}}}]}}`. The absence of the top-level
/// `lldp` key in otherwise-valid JSON is treated as version drift.
fn parse_neighbors(bytes: &[u8]) -> Result<Vec<Neighbor>, CollectorError> {
    let root: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("lldp JSON: {e}")))?;
    let lldp = root
        .get("lldp")
        .ok_or_else(|| CollectorError::VersionUnsupported("lldp: missing top-level key".into()))?;

    let mut out = Vec::new();
    // `interface` may be an array or a single object depending on lldpd version.
    let interfaces = match lldp.get("interface") {
        Some(serde_json::Value::Array(a)) => a.clone(),
        Some(obj @ serde_json::Value::Object(_)) => vec![obj.clone()],
        _ => return Ok(out),
    };

    for iface in &interfaces {
        let Some(ifname) = str_field(iface, "name") else {
            continue;
        };
        // chassis is a map keyed by system name.
        let Some(chassis_map) = iface.get("chassis").and_then(|c| c.as_object()) else {
            continue;
        };
        for (sysname, chassis) in chassis_map {
            let id = chassis.get("id");
            let chassis_id = id.and_then(|i| str_field(i, "value")).unwrap_or_default();
            let chassis_id_type = id.and_then(|i| str_field(i, "type")).unwrap_or_default();
            let system_name = str_field(chassis, "name").unwrap_or_else(|| sysname.clone());
            let mgmt_address = str_field(chassis, "mgmt-ip");

            let port = iface.get("port");
            let port_id = port
                .and_then(|p| p.get("id"))
                .and_then(|i| str_field(i, "value"))
                .unwrap_or_default();
            let port_id_type = port
                .and_then(|p| p.get("id"))
                .and_then(|i| str_field(i, "type"))
                .unwrap_or_default();

            out.push(Neighbor {
                interface: ifname.clone(),
                system_name,
                chassis_id,
                chassis_id_type,
                port_id,
                port_id_type,
                mgmt_address,
            });
        }
    }
    Ok(out)
}

impl LldpCollector {
    fn topology_record(meta: &SnapshotMeta, now: DateTime<Utc>, n: &Neighbor) -> ObservationRecord {
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "topology",
            &meta.snapshot_id.to_string(),
            &n.key(),
            &n.content(),
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("system_name".to_string(), serde_json::json!(n.system_name));
        attributes.insert("chassis_id".to_string(), serde_json::json!(n.chassis_id));
        attributes.insert(
            "chassis_id_type".to_string(),
            serde_json::json!(n.chassis_id_type),
        );
        attributes.insert("port_id".to_string(), serde_json::json!(n.port_id));
        attributes.insert(
            "port_id_type".to_string(),
            serde_json::json!(n.port_id_type),
        );
        if let Some(m) = &n.mgmt_address {
            attributes.insert("mgmt_address".to_string(), serde_json::json!(m));
        }
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "topology",
            event: None,
            ip_address: n.mgmt_address.clone(),
            mac_address: None,
            hostname: None,
            interface: Some(n.interface.clone()),
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "strong".to_string(),
            attributes,
        }
    }

    fn event_record(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        event: &'static str,
        key: &str,
        interface: &str,
    ) -> ObservationRecord {
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            key,
            event,
        );
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some(event),
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: Some(interface.to_string()),
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes: serde_json::Map::new(),
        }
    }
}

/// Persisted state: neighbor key -> content signature.
type LldpState = BTreeMap<String, String>;

#[async_trait]
impl Collector for LldpCollector {
    fn name(&self) -> &'static str {
        "lldp"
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
        let payload = ctx
            .runner
            .run(&operations::LLDP_NEIGHBORS, self.timeout())
            .await?;
        let neighbors = parse_neighbors(&payload.bytes)?;

        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for n in &neighbors {
            *counts.entry(n.interface.clone()).or_insert(0) += 1;
        }

        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<LldpState>(self.name());
        let baseline: Option<&LldpState> = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut records = Vec::new();
        let mut current: LldpState = BTreeMap::new();

        for n in &neighbors {
            let key = n.key();
            let content = n.content();
            current.insert(key.clone(), content.clone());
            records.push(Self::topology_record(meta, now, n));

            let prior = baseline.and_then(|b| b.get(&key));
            match prior {
                None if baseline.is_some() => records.push(Self::event_record(
                    meta,
                    now,
                    "lldp_neighbor_appeared",
                    &key,
                    &n.interface,
                )),
                Some(old) if *old != content => records.push(Self::event_record(
                    meta,
                    now,
                    "lldp_neighbor_changed",
                    &key,
                    &n.interface,
                )),
                _ => {}
            }
        }

        // Disappearances.
        if let Some(base) = baseline {
            for key in base.keys() {
                if current.contains_key(key) {
                    continue;
                }
                let iface = key.split('|').next().unwrap_or("");
                records.push(Self::event_record(
                    meta,
                    now,
                    "lldp_neighbor_disappeared",
                    key,
                    iface,
                ));
            }
        }

        self.cache.store(LldpData { counts });

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            obs.write_snapshot(meta.clone(), records, now).await?;
        }

        if is_complete {
            let _ = ctx.state.store(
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
            snapshot_id: Ulid::new(),
            collector: "lldp",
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
    async fn test_lldp_metrics_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            LldpCollector::new(Duration::from_secs(60), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_lldp_neighbors"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_lldp_neighbors{interface=\"eth0\"} 1"));
        assert!(out.contains("vyos_lldp_neighbors{interface=\"eth1\"} 1"));
    }

    #[tokio::test]
    async fn test_lldp_missing_key_is_version_unsupported() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("lldp_neighbors", b"{\"other\":{}}".to_vec());
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            LldpCollector::new(Duration::from_secs(60), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::VersionUnsupported(_)));
    }

    #[tokio::test]
    async fn test_lldp_topology_and_mgmt_address() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(4);
        let captured = Arc::new(std::sync::Mutex::new(Vec::<ObservationRecord>::new()));
        let cap2 = captured.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let mut g = cap2.lock().unwrap_or_else(|e| e.into_inner());
                g.extend(req.records.iter().cloned());
                let _ = req.reply.send(Ok(()));
            }
        });
        let (ctx, _registry) = ctx_with(
            runner,
            tmp.path().to_path_buf(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(5))),
        );
        let (collector, _render) =
            LldpCollector::new(Duration::from_secs(60), Duration::from_secs(5));

        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        // 2 topology records; no prior state -> no appeared events on first cycle.
        assert_eq!(report.records_emitted, 2);
        drop(ctx);
        let _ = drainer.await;

        let recs = captured.lock().unwrap_or_else(|e| e.into_inner());
        let eth0 = recs
            .iter()
            .find(|r| r.interface.as_deref() == Some("eth0"))
            .expect("eth0 topology record");
        assert_eq!(eth0.kind, "topology");
        assert_eq!(eth0.confidence, "strong");
        // mgmt-ip mirrored to ip_address.
        assert_eq!(eth0.ip_address.as_deref(), Some("192.168.1.2"));
        assert_eq!(
            eth0.attributes.get("chassis_id").and_then(|v| v.as_str()),
            Some("00:11:22:33:44:55")
        );
    }

    #[tokio::test]
    async fn test_lldp_appeared_then_disappeared() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(8);
        let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let ev2 = events.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let mut g = ev2.lock().unwrap_or_else(|e| e.into_inner());
                for r in &req.records {
                    if let Some(e) = r.event {
                        g.push(e.to_string());
                    }
                }
                let _ = req.reply.send(Ok(()));
            }
        });
        let (ctx, _registry) = ctx_with(
            runner.clone(),
            tmp.path().to_path_buf(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(5))),
        );
        let (collector, _render) =
            LldpCollector::new(Duration::from_secs(60), Duration::from_secs(5));

        // Cycle 1: baseline (2 neighbors).
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        // Cycle 2: only eth0 neighbor remains -> eth1 neighbor disappeared.
        runner.with_payload(
            "lldp_neighbors",
            br#"{"lldp":{"interface":[{"name":"eth0","chassis":{"sw1.example.net":{"id":{"type":"mac","value":"00:11:22:33:44:55"},"name":"sw1.example.net","mgmt-ip":"192.168.1.2"}},"port":{"id":{"type":"ifname","value":"GigabitEthernet0/1"}}}]}}"#.to_vec(),
        );
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let evs = events.lock().unwrap_or_else(|e| e.into_inner());
        assert!(evs.iter().any(|e| e == "lldp_neighbor_disappeared"));
    }
}
