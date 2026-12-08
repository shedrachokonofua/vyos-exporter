//! NAT collector — source/destination NAT rule counters.
//!
//! Metrics only. Each direction op is independently optional: a missing or
//! `source_unavailable` op skips that type but the cycle still completes;
//! `permission` on both fails the cycle with `permission`. Follows the
//! cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use crate::sources::operations;
use crate::sources::{SourceError, SourceRunner};

/// Labels for NAT rule counters.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct RuleLabels {
    r#type: &'static str,
    rule: String,
}

/// One parsed NAT rule counter row.
#[derive(Debug, Clone)]
struct NatRule {
    kind: &'static str,
    rule: String,
    packets: u64,
    bytes: u64,
}

/// Parsed NAT snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct NatData {
    rules: Vec<NatRule>,
}

/// NAT collector with a lock-free cached snapshot.
pub struct NatCollector {
    cache: Arc<CachedSnapshot<NatData>>,
    interval: Duration,
    timeout: Duration,
}

impl NatCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, NatRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            NatRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct NatRender {
    cache: Arc<CachedSnapshot<NatData>>,
    max_age: Duration,
}

impl PromCollector for NatRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;
        if data.rules.is_empty() {
            return Ok(());
        }

        let packets = Family::<RuleLabels, Counter>::default();
        let bytes = Family::<RuleLabels, Counter>::default();
        for r in &data.rules {
            packets
                .get_or_create(&RuleLabels {
                    r#type: r.kind,
                    rule: r.rule.clone(),
                })
                .inc_by(r.packets);
            bytes
                .get_or_create(&RuleLabels {
                    r#type: r.kind,
                    rule: r.rule.clone(),
                })
                .inc_by(r.bytes);
        }

        let m = encoder.encode_descriptor(
            "vyos_nat_rule_packets",
            "Total packets matched per NAT rule",
            None,
            packets.metric_type(),
        )?;
        packets.encode(m)?;

        let m = encoder.encode_descriptor(
            "vyos_nat_rule_bytes",
            "Total bytes matched per NAT rule",
            None,
            bytes.metric_type(),
        )?;
        bytes.encode(m)?;

        Ok(())
    }
}

/// One NAT rule row from the VyOS `nat.py show_statistics --raw` JSON.
///
/// VyOS releases have emitted both a flat statistics row and an nftables JSON
/// rule wrapper. Keep both wire shapes supported: router upgrades must not
/// silently blind the collector.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RawRule {
    Flat {
        rule: String,
        #[serde(default)]
        packets: u64,
        #[serde(default)]
        bytes: u64,
    },
    Nft {
        rule: NftRule,
    },
}

#[derive(serde::Deserialize)]
struct NftRule {
    #[serde(default)]
    comment: Option<String>,
    handle: u64,
    #[serde(default)]
    expr: Vec<NftExpression>,
}

#[derive(serde::Deserialize)]
struct NftExpression {
    #[serde(default)]
    counter: Option<NftCounter>,
}

#[derive(serde::Deserialize)]
struct NftCounter {
    packets: u64,
    bytes: u64,
}

fn rule_number(comment: Option<String>, handle: u64) -> String {
    comment
        .and_then(|value| {
            value
                .strip_prefix("SRC-NAT-")
                .or_else(|| value.strip_prefix("DST-NAT-"))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| handle.to_string())
}

fn parse_rules(
    bytes: &[u8],
    kind: &'static str,
    out: &mut Vec<NatRule>,
) -> Result<(), CollectorError> {
    let rows: Vec<RawRule> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("nat {kind} stats JSON: {e}")))?;
    for row in rows {
        let (rule, packets, bytes) = match row {
            RawRule::Flat {
                rule,
                packets,
                bytes,
            } => (rule, packets, bytes),
            RawRule::Nft { rule } => {
                let counter = rule.expr.into_iter().find_map(|expr| expr.counter);
                let (packets, bytes) = counter
                    .map(|value| (value.packets, value.bytes))
                    .unwrap_or_default();
                (rule_number(rule.comment, rule.handle), packets, bytes)
            }
        };
        out.push(NatRule {
            kind,
            rule,
            packets,
            bytes,
        });
    }
    Ok(())
}

/// Runs one direction op. A missing/unqueryable chain (`NotFound`, or a
/// non-zero `Exit` — `nft list chain` returns exit 1 when the NAT chain is
/// unconfigured) skips silently and counts as available so the other direction
/// still produces metrics. A `Permission` failure returns `Ok(false)` so the
/// caller can tolerate it when the other direction works. Only timeouts,
/// oversize output, I/O, and parse errors propagate.
async fn collect_direction(
    runner: &Arc<dyn SourceRunner>,
    op: &'static operations::Operation,
    kind: &'static str,
    out: &mut Vec<NatRule>,
    timeout: Duration,
) -> Result<bool, CollectorError> {
    match runner.run(op, timeout).await {
        Ok(payload) => {
            parse_rules(&payload.bytes, kind, out)?;
            Ok(true)
        }
        // Chain absent: nft reports NotFound or a non-zero exit -> degrade.
        Err(SourceError::NotFound(_)) | Err(SourceError::Exit { .. }) => Ok(true),
        Err(SourceError::Permission(_)) => Ok(false),
        Err(e) => Err(CollectorError::Source(e)),
    }
}

#[async_trait]
impl Collector for NatCollector {
    fn name(&self) -> &'static str {
        "nat"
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
        let mut rules = Vec::new();

        let src = collect_direction(
            &ctx.runner,
            &operations::NAT_SOURCE_STATS,
            "source",
            &mut rules,
            self.timeout(),
        )
        .await;
        let dst = collect_direction(
            &ctx.runner,
            &operations::NAT_DEST_STATS,
            "destination",
            &mut rules,
            self.timeout(),
        )
        .await;

        // Permission is tolerated on one direction; only when BOTH directions
        // are permission-blocked does the cycle fail. An empty ruleset or a
        // single usable direction completes normally.
        if !src? && !dst? {
            return Err(CollectorError::Source(SourceError::Permission(
                "both NAT directions permission-denied".to_string(),
            )));
        }

        self.cache.store(NatData { rules });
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
            state: Arc::new(StateStore::new(PathBuf::from("/tmp/vyos-test-state-nat"))),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "nat",
            source_type: "",
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn test_nat_cycle_and_render() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_nat_rule_packets"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_nat_rule_packets_total{type=\"source\",rule=\"100\"} 15234"));
        assert!(out.contains("vyos_nat_rule_bytes_total{type=\"source\",rule=\"110\"} 71360"));
        assert!(out.contains("vyos_nat_rule_packets_total{type=\"destination\",rule=\"10\"} 4501"));
    }

    #[test]
    fn test_nat_live_nft_shape_parse() {
        let payload = br#"[
          {"rule":{
            "family":"ip",
            "table":"vyos_nat",
            "chain":"POSTROUTING",
            "handle":7,
            "comment":"SRC-NAT-100",
            "expr":[
              {"match":{"op":"==","left":{"meta":{"key":"oifname"}},"right":"pppoe0"}},
              {"counter":{"packets":13703020,"bytes":2181569248}},
              {"masquerade":null}
            ]
          }}
        ]"#;
        let mut rules = Vec::new();
        parse_rules(payload, "source", &mut rules).unwrap();

        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].rule, "100");
        assert_eq!(rules[0].packets, 13_703_020);
        assert_eq!(rules[0].bytes, 2_181_569_248);
    }

    #[tokio::test]
    async fn test_nat_empty_ruleset_no_series() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("nat_source_stats", b"[]".to_vec());
        runner.with_payload("nat_dest_stats", b"[]".to_vec());
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_nat_rule_packets"));
    }

    #[tokio::test]
    async fn test_nat_source_unavailable_still_completes() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error(
            "nat_dest_stats",
            SourceError::NotFound("destination nat unconfigured".to_string()),
        );
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        // Source rules present, destination skipped.
        assert!(out.contains("vyos_nat_rule_packets_total{type=\"source\",rule=\"100\"}"));
        assert!(!out.contains("type=\"destination\""));
    }

    #[tokio::test]
    async fn test_nat_missing_chain_exit_degrades() {
        // nft returns a non-zero Exit when the destination NAT chain is absent.
        // The cycle must still complete with source metrics, not fail.
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error("nat_dest_stats", SourceError::Exit { code: 1 });
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_nat_rule_packets_total{type=\"source\",rule=\"100\"}"));
        assert!(!out.contains("type=\"destination\""));
    }

    #[tokio::test]
    async fn test_nat_permission_both_fails() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error(
            "nat_source_stats",
            SourceError::Permission("no sudo".to_string()),
        );
        runner.with_error(
            "nat_dest_stats",
            SourceError::Permission("no sudo".to_string()),
        );
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert_eq!(err.class(), crate::error::ErrorClass::Permission);
    }

    #[tokio::test]
    async fn test_nat_malformed_document_fails_cycle() {
        // A malformed document in a single direction fails the whole cycle,
        // even though the other direction parses cleanly.
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("nat_source_stats", b"not json".to_vec());
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            NatCollector::new(Duration::from_secs(15), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }
}
