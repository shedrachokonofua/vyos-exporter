//! Neighbors collector — ARP/NDP neighbor table (source_type `vyos_neighbor`).
//!
//! Emits `vyos_neighbor_entries{interface,family,state}` metrics plus
//! `kind="neighbor"` observations (entries with an lladdr in a trusted state)
//! and appeared/changed/disappeared transition events. FAILED/INCOMPLETE rows
//! count in metrics only, never identity (REQ §24.2). Follows the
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

const SOURCE_TYPE: &str = "vyos_neighbor";

/// Bounded neighbor states.
const KNOWN_STATES: &[&str] = &[
    "reachable",
    "stale",
    "delay",
    "probe",
    "permanent",
    "failed",
    "incomplete",
    "noarp",
];

/// States whose entries (with an lladdr) become identity observations.
fn is_trusted_state(state: &str) -> bool {
    matches!(state, "reachable" | "stale" | "delay" | "permanent")
}

fn normalize_state(raw: &str) -> &'static str {
    let lower = raw.to_ascii_lowercase();
    for s in KNOWN_STATES {
        if *s == lower {
            return s;
        }
    }
    "other"
}

/// Labels for the neighbor entries metric.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct EntryLabels {
    interface: String,
    family: &'static str,
    state: &'static str,
}

/// One parsed neighbor entry.
#[derive(Debug, Clone)]
struct Neigh {
    ip: String,
    lladdr: Option<String>,
    dev: String,
    family: &'static str,
    state: &'static str,
}

/// Parsed neighbor snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct NeighborData {
    /// Aggregated counts keyed by (interface, family, state).
    counts: Vec<(EntryLabels, u64)>,
}

/// Neighbors collector with a lock-free cached snapshot.
pub struct NeighborsCollector {
    cache: Arc<CachedSnapshot<NeighborData>>,
    interval: Duration,
    timeout: Duration,
}

impl NeighborsCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, NeighborsRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            NeighborsRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct NeighborsRender {
    cache: Arc<CachedSnapshot<NeighborData>>,
    max_age: Duration,
}

impl PromCollector for NeighborsRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;
        if data.counts.is_empty() {
            return Ok(());
        }

        let fam = Family::<EntryLabels, Gauge>::default();
        for (labels, count) in &data.counts {
            fam.get_or_create(labels).set(*count as i64);
        }
        let m = encoder.encode_descriptor(
            "vyos_neighbor_entries",
            "Neighbor table entries by interface, family, and state",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
        Ok(())
    }
}

/// One raw `ip -j neigh` row.
#[derive(serde::Deserialize)]
struct RawNeigh {
    dst: String,
    #[serde(default)]
    lladdr: Option<String>,
    #[serde(default)]
    dev: String,
    #[serde(default)]
    state: Vec<String>,
}

fn family_of(ip: &str) -> &'static str {
    if ip.contains(':') { "ipv6" } else { "ipv4" }
}

fn parse_neighbors(bytes: &[u8]) -> Result<Vec<Neigh>, CollectorError> {
    let rows: Vec<RawNeigh> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ip neigh JSON: {e}")))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let state = normalize_state(row.state.first().map(|s| s.as_str()).unwrap_or(""));
        out.push(Neigh {
            family: family_of(&row.dst),
            ip: row.dst,
            lladdr: row.lladdr,
            dev: row.dev,
            state,
        });
    }
    Ok(out)
}

/// Persisted identity state: key `interface|ip` -> lladdr.
type NeighState = BTreeMap<String, String>;

impl NeighborsCollector {
    fn observation(meta: &SnapshotMeta, now: DateTime<Utc>, n: &Neigh) -> ObservationRecord {
        let mac = n.lladdr.clone().unwrap_or_default();
        let identity_key = format!("{}|{}", n.dev, n.ip);
        let confidence = if n.state == "permanent" {
            "strong"
        } else {
            "supporting"
        };
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "neighbor",
            &meta.snapshot_id.to_string(),
            &identity_key,
            &mac,
        );
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "neighbor",
            event: None,
            ip_address: Some(n.ip.clone()),
            mac_address: n.lladdr.clone(),
            hostname: None,
            interface: Some(n.dev.clone()),
            network_segment: None,
            pool: None,
            state: Some(n.state.to_string()),
            valid_from: now,
            valid_until: None,
            confidence: confidence.to_string(),
            attributes: serde_json::Map::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        event: &'static str,
        interface: &str,
        ip: &str,
        prior_mac: Option<&str>,
        new_mac: Option<&str>,
    ) -> ObservationRecord {
        let identity_key = format!("{interface}|{ip}");
        let content_key = format!(
            "{}:{}->{}",
            event,
            prior_mac.unwrap_or(""),
            new_mac.unwrap_or("")
        );
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            &identity_key,
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        if let Some(m) = prior_mac {
            attributes.insert("prior_mac".to_string(), serde_json::json!(m));
        }
        if let Some(m) = new_mac {
            attributes.insert("new_mac".to_string(), serde_json::json!(m));
        }
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some(event),
            ip_address: Some(ip.to_string()),
            mac_address: new_mac.or(prior_mac).map(|s| s.to_string()),
            hostname: None,
            interface: Some(interface.to_string()),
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
impl Collector for NeighborsCollector {
    fn name(&self) -> &'static str {
        "neighbors"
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
            .run(&operations::IP_NEIGH, self.timeout())
            .await?;
        let neighbors = parse_neighbors(&payload.bytes)?;

        // Aggregate metric counts over (interface, family, state).
        let mut agg: BTreeMap<(String, &'static str, &'static str), u64> = BTreeMap::new();
        for n in &neighbors {
            *agg.entry((n.dev.clone(), n.family, n.state)).or_insert(0) += 1;
        }
        let counts = agg
            .into_iter()
            .map(|((interface, family, state), c)| {
                (
                    EntryLabels {
                        interface,
                        family,
                        state,
                    },
                    c,
                )
            })
            .collect();

        // Build identity observations + transition events.
        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<NeighState>(self.name());
        // Transition events derive only against a prior *complete* snapshot on a
        // currently-complete cycle (global rule); otherwise there is no baseline.
        let baseline: Option<&NeighState> = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut records: Vec<ObservationRecord> = Vec::new();
        let mut current: NeighState = BTreeMap::new();

        for n in &neighbors {
            let Some(mac) = &n.lladdr else { continue };
            if !is_trusted_state(n.state) {
                continue;
            }
            let key = format!("{}|{}", n.dev, n.ip);
            current.insert(key.clone(), mac.clone());
            records.push(Self::observation(meta, now, n));

            // Derive appeared/changed against the prior-complete baseline.
            if let Some(base) = baseline {
                match base.get(&key) {
                    None => records.push(Self::event(
                        meta,
                        now,
                        "device_neighbor_appeared",
                        &n.dev,
                        &n.ip,
                        None,
                        Some(mac),
                    )),
                    Some(old) if old != mac => records.push(Self::event(
                        meta,
                        now,
                        "device_neighbor_changed",
                        &n.dev,
                        &n.ip,
                        Some(old),
                        Some(mac),
                    )),
                    _ => {}
                }
            }
        }

        // Disappearances: keys present in the baseline but gone now.
        if let Some(base) = baseline {
            for (key, old_mac) in base {
                if current.contains_key(key) {
                    continue;
                }
                let Some((iface, ip)) = key.split_once('|') else {
                    continue;
                };
                records.push(Self::event(
                    meta,
                    now,
                    "device_neighbor_disappeared",
                    iface,
                    ip,
                    Some(old_mac),
                    None,
                ));
            }
        }

        self.cache.store(NeighborData { counts });

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            obs.write_snapshot(meta.clone(), records, now).await?;
        }

        // Persist identity state after a successful complete cycle.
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
            collector: "neighbors",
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
    async fn test_neighbors_metrics_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            NeighborsCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_neighbor_entries"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains(
            "vyos_neighbor_entries{interface=\"eth1\",family=\"ipv4\",state=\"reachable\"} 1"
        ));
        // FAILED and INCOMPLETE still counted in metrics.
        assert!(out.contains(
            "vyos_neighbor_entries{interface=\"eth1\",family=\"ipv4\",state=\"failed\"} 1"
        ));
        assert!(out.contains(
            "vyos_neighbor_entries{interface=\"eth0\",family=\"ipv6\",state=\"permanent\"} 1"
        ));
    }

    #[tokio::test]
    async fn test_neighbors_observations_exclude_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(4);
        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cap2 = captured.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let mut g = cap2.lock().unwrap_or_else(|e| e.into_inner());
                for r in &req.records {
                    g.push(format!(
                        "{}:{}",
                        r.kind,
                        r.ip_address.clone().unwrap_or_default()
                    ));
                }
                let _ = req.reply.send(Ok(()));
            }
        });
        let (ctx, _registry) = ctx_with(
            runner,
            tmp.path().to_path_buf(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(5))),
        );
        let (collector, _render) =
            NeighborsCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        // 3 trusted entries (reachable, stale, permanent) become neighbor
        // observations. No prior state exists, so no appeared events fire on the
        // first cycle (global transition rule) => 3 records.
        assert_eq!(report.records_emitted, 3);
        drop(ctx);
        let _ = drainer.await;

        let recs = captured.lock().unwrap_or_else(|e| e.into_inner());
        let neighbor_ips: Vec<&String> =
            recs.iter().filter(|s| s.starts_with("neighbor:")).collect();
        assert_eq!(neighbor_ips.len(), 3);
        // FAILED/INCOMPLETE addresses never appear as neighbor observations.
        assert!(!recs.iter().any(|s| s.contains("192.168.1.12")));
        assert!(!recs.iter().any(|s| s.contains("192.168.1.13")));
    }

    #[tokio::test]
    async fn test_neighbors_bad_json_is_parse_error() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("ip_neigh", b"not json".to_vec());
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            NeighborsCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }

    #[test]
    fn test_state_normalization() {
        assert_eq!(normalize_state("REACHABLE"), "reachable");
        assert_eq!(normalize_state("delay"), "delay");
        assert_eq!(normalize_state("weird"), "other");
    }
}
