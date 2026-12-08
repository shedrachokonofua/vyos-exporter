//! Firewall collector — nftables `vyos_filter` rule counters + revision event.
//!
//! Parses the nftables JSON (`{"nftables":[...]}`) for both ip and ip6 tables
//! (each independently optional). Per rule: chain/ruleset name, the VyOS comment
//! (rule identity; trailing integer = rule number), counter packets/bytes, and
//! verdict mapped to a bounded action. Emits a
//! `firewall_policy_revision_changed` event when the rule-identity set changes.
//! Follows the cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use sha2::{Digest, Sha256};

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::observation::ObservationRecord;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::outputs::prometheus::CachedSnapshot;
use crate::outputs::state_store::PrevState;
use crate::sources::operations;
use crate::sources::{SourceError, SourceRunner};

const SOURCE_TYPE: &str = "vyos_firewall";

/// Labels for per-rule counters.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct RuleLabels {
    family: &'static str,
    ruleset: String,
    rule: String,
    action: &'static str,
}

/// Labels for the drops aggregate.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct FamilyLabel {
    family: &'static str,
}

/// One parsed firewall rule with counters.
#[derive(Debug, Clone)]
struct Rule {
    family: &'static str,
    ruleset: String,
    rule: String,
    action: &'static str,
    packets: u64,
    bytes: u64,
}

/// Parsed firewall snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct FirewallData {
    rules: Vec<Rule>,
    /// family -> summed drop+reject packets
    drops: Vec<(&'static str, u64)>,
}

/// Firewall collector with a lock-free cached snapshot.
pub struct FirewallCollector {
    cache: Arc<CachedSnapshot<FirewallData>>,
    interval: Duration,
    timeout: Duration,
}

impl FirewallCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, FirewallRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            FirewallRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct FirewallRender {
    cache: Arc<CachedSnapshot<FirewallData>>,
    max_age: Duration,
}

impl PromCollector for FirewallRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;

        if !data.rules.is_empty() {
            let packets = Family::<RuleLabels, Counter>::default();
            let bytes = Family::<RuleLabels, Counter>::default();
            for r in &data.rules {
                let label = RuleLabels {
                    family: r.family,
                    ruleset: r.ruleset.clone(),
                    rule: r.rule.clone(),
                    action: r.action,
                };
                packets.get_or_create(&label).inc_by(r.packets);
                bytes.get_or_create(&label).inc_by(r.bytes);
            }
            let m = encoder.encode_descriptor(
                "vyos_firewall_rule_packets",
                "Firewall rule matched packets",
                None,
                packets.metric_type(),
            )?;
            packets.encode(m)?;
            let m = encoder.encode_descriptor(
                "vyos_firewall_rule_bytes",
                "Firewall rule matched bytes",
                None,
                bytes.metric_type(),
            )?;
            bytes.encode(m)?;
        }

        if !data.drops.is_empty() {
            let fam = Family::<FamilyLabel, Counter>::default();
            for (family, val) in &data.drops {
                fam.get_or_create(&FamilyLabel { family }).inc_by(*val);
            }
            let m = encoder.encode_descriptor(
                "vyos_firewall_drops",
                "Firewall drop+reject packets by family (convenience aggregate)",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

/// Maps an nftables verdict expr to the bounded action label.
fn verdict_action(expr: &serde_json::Value) -> Option<&'static str> {
    for key in ["accept", "drop", "reject"] {
        if expr.get(key).is_some() {
            return Some(key);
        }
    }
    if expr.get("jump").is_some() || expr.get("return").is_some() || expr.get("goto").is_some() {
        return Some("other");
    }
    None
}

/// Trailing integer of a VyOS rule comment is the rule number.
fn rule_number(comment: &str) -> Option<String> {
    let digits: String = comment
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits.chars().rev().collect())
    }
}

/// Parses one nftables document for a given family, appending rules and
/// extracting rule identities for revision hashing. Drop aggregates are
/// computed in run_cycle from the parsed rules.
fn parse_table(
    bytes: &[u8],
    family: &'static str,
    rules: &mut Vec<Rule>,
    identities: &mut Vec<String>,
) -> Result<(), CollectorError> {
    let root: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("nft {family} JSON: {e}")))?;
    let items = root
        .get("nftables")
        .and_then(|n| n.as_array())
        .ok_or_else(|| CollectorError::VersionUnsupported("nft: missing nftables key".into()))?;

    for item in items {
        let Some(rule) = item.get("rule") else {
            continue;
        };
        let Some(chain) = rule.get("chain").and_then(|c| c.as_str()) else {
            continue;
        };
        let comment = rule.get("comment").and_then(|c| c.as_str()).unwrap_or("");
        let Some(number) = rule_number(comment) else {
            // No parseable rule number: skip (counted only in a log field).
            continue;
        };
        let exprs = rule.get("expr").and_then(|e| e.as_array());
        let Some(exprs) = exprs else { continue };

        let mut counter: Option<(u64, u64)> = None;
        let mut action: Option<&'static str> = None;
        for expr in exprs {
            if let Some(c) = expr.get("counter") {
                let p = c.get("packets").and_then(|x| x.as_u64()).unwrap_or(0);
                let b = c.get("bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                counter = Some((p, b));
            }
            if action.is_none() {
                action = verdict_action(expr);
            }
        }

        // A rule without a counter expr is a non-counting rule: skip it.
        let Some((packets, bytes_count)) = counter else {
            continue;
        };
        let action = action.unwrap_or("other");

        identities.push(format!("{chain}|{comment}"));
        rules.push(Rule {
            family,
            ruleset: chain.to_string(),
            rule: number,
            action,
            packets,
            bytes: bytes_count,
        });
    }

    Ok(())
}

impl FirewallCollector {
    fn revision_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        family: &str,
        prior: &str,
        new_rev: &str,
    ) -> ObservationRecord {
        let content_key = format!("{prior}->{new_rev}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            family,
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
            event: Some("firewall_policy_revision_changed"),
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: Some(family.to_string()),
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes,
        }
    }
}

/// 16-hex revision of a sorted identity set.
fn revision_of(mut identities: Vec<String>) -> String {
    identities.sort();
    let mut hasher = Sha256::new();
    for id in &identities {
        hasher.update(id.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())[..16].to_string()
}

/// Runs one family op. A missing/unqueryable table (`NotFound`, or a non-zero
/// `Exit` — `nft list table` returns exit 1 when the table is absent) skips
/// silently and counts as available so the OTHER family still produces metrics;
/// `Permission` returns `Ok(false)` for the caller to weigh. Only timeouts,
/// oversize output, I/O, and parse errors fail the family.
async fn collect_family(
    runner: &Arc<dyn SourceRunner>,
    op: &'static operations::Operation,
    family: &'static str,
    rules: &mut Vec<Rule>,
    identities: &mut Vec<String>,
    timeout: Duration,
) -> Result<bool, CollectorError> {
    match runner.run(op, timeout).await {
        Ok(payload) => {
            parse_table(&payload.bytes, family, rules, identities)?;
            Ok(true)
        }
        // Table absent: nft reports either NotFound or a non-zero exit. Both mean
        // "this family's table isn't present" -> degrade gracefully, don't fail.
        Err(SourceError::NotFound(_)) | Err(SourceError::Exit { .. }) => Ok(true),
        Err(SourceError::Permission(_)) => Ok(false),
        Err(e) => Err(CollectorError::Source(e)),
    }
}

/// Persisted revision per family.
type FirewallState = std::collections::BTreeMap<String, String>;

#[async_trait]
impl Collector for FirewallCollector {
    fn name(&self) -> &'static str {
        "firewall"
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
        let mut rules = Vec::new();
        let mut ids_v4 = Vec::new();
        let mut ids_v6 = Vec::new();

        let v4 = collect_family(
            &ctx.runner,
            &operations::NFT_VYOS_FILTER,
            "ipv4",
            &mut rules,
            &mut ids_v4,
            self.timeout(),
        )
        .await;
        let v6 = collect_family(
            &ctx.runner,
            &operations::NFT_VYOS_FILTER6,
            "ipv6",
            &mut rules,
            &mut ids_v6,
            self.timeout(),
        )
        .await;

        // Permission on both families fails the cycle.
        if !v4? && !v6? {
            return Err(CollectorError::Source(SourceError::Permission(
                "both firewall families permission-denied".to_string(),
            )));
        }

        // Aggregate drops per family.
        let mut drop_v4 = 0u64;
        let mut drop_v6 = 0u64;
        for r in &rules {
            if r.action != "drop" && r.action != "reject" {
                continue;
            }
            if r.family == "ipv4" {
                drop_v4 = drop_v4.saturating_add(r.packets);
            } else {
                drop_v6 = drop_v6.saturating_add(r.packets);
            }
        }
        let mut drops = Vec::new();
        if !ids_v4.is_empty() {
            drops.push(("ipv4", drop_v4));
        }
        if !ids_v6.is_empty() {
            drops.push(("ipv6", drop_v6));
        }

        // Revision events per family.
        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let prev = ctx.state.load::<FirewallState>(self.name());
        let baseline: Option<&FirewallState> = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut new_state: FirewallState = FirewallState::new();
        let mut records = Vec::new();
        for (family, ids) in [("ipv4", ids_v4), ("ipv6", ids_v6)] {
            if ids.is_empty() {
                continue;
            }
            let rev = revision_of(ids);
            let prior = baseline.and_then(|b| b.get(family)).cloned();
            if let Some(prior) = prior.filter(|p| *p != rev) {
                records.push(Self::revision_event(meta, now, family, &prior, &rev));
            }
            new_state.insert(family.to_string(), rev);
        }

        self.cache.store(FirewallData { rules, drops });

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
                    data: new_state,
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
            collector: "firewall",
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
        // Both families read the same fixture unless overridden; v6 is absent by
        // default so inject NotFound for it.
        runner.with_error(
            "nft_vyos_filter6",
            SourceError::NotFound("no ip6 table".to_string()),
        );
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
    async fn test_firewall_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            FirewallCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_firewall_rule_packets"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        // rule 10 accept, rule 20 drop; rule 30 has no counter -> skipped.
        assert!(out.contains(
            "vyos_firewall_rule_packets_total{family=\"ipv4\",ruleset=\"VYOS_FW_FORWARD\",rule=\"10\",action=\"accept\"} 15000"
        ));
        assert!(out.contains(
            "vyos_firewall_rule_packets_total{family=\"ipv4\",ruleset=\"VYOS_FW_FORWARD\",rule=\"20\",action=\"drop\"} 342"
        ));
        // rule 30 (return, no counter) absent
        assert!(!out.contains("rule=\"30\""));
        // drops aggregate = 342
        assert!(out.contains("vyos_firewall_drops_total{family=\"ipv4\"} 342"));
    }

    #[tokio::test]
    async fn test_firewall_missing_table_exit_degrades() {
        // nft returns a non-zero Exit when the ip6 table is absent. The cycle
        // must still complete and emit ipv4 metrics (graceful degradation),
        // not fail outright.
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error("nft_vyos_filter6", SourceError::Exit { code: 1 });
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            FirewallCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_firewall_drops_total{family=\"ipv4\"}"));
        // No ipv6 series since that table was absent.
        assert!(!out.contains("family=\"ipv6\""));
    }

    #[tokio::test]
    async fn test_firewall_missing_nftables_key_version_unsupported() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("nft_vyos_filter", b"{\"other\":[]}".to_vec());
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            FirewallCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::VersionUnsupported(_)));
    }

    #[tokio::test]
    async fn test_firewall_revision_event() {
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
            FirewallCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Change the rule set (drop rule 20 comment) -> revision changes.
        runner.with_payload(
            "nft_vyos_filter",
            br#"{"nftables":[{"rule":{"chain":"VYOS_FW_FORWARD","comment":"WAN-LAN-10","expr":[{"counter":{"packets":1,"bytes":1}},{"accept":null}]}}]}"#.to_vec(),
        );
        let report = collector.run_cycle(&ctx, &meta()).await.unwrap();
        assert_eq!(report.records_emitted, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

        drop(ctx);
        let _ = drainer.await;
    }

    #[test]
    fn test_rule_number_parsing() {
        assert_eq!(rule_number("WAN-LAN-10"), Some("10".to_string()));
        assert_eq!(rule_number("no-number"), None);
        assert_eq!(rule_number("rule-005"), Some("005".to_string()));
    }
}
