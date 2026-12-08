//! DHCP collector (source_type `vyos_dhcp`).
//!
//! Pools, leases, static mappings from VyOS `dhcp.py --raw`, plus Kea protocol
//! statistics via the root-owned `kea-helper`. Emits `kind="lease"` observations
//! per active lease and dhcp_lease_started/renewed/released/expired/disappeared
//! transition events keyed `ip|mac`. Follows the cached-snapshot render pattern.

use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, Utc};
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
use crate::sources::SourceError;
use crate::sources::operations;

const SOURCE_TYPE: &str = "vyos_dhcp";

type F64Gauge = Gauge<f64, std::sync::atomic::AtomicU64>;

// --- Labels ---

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PoolStateLabels {
    pool: String,
    state: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PoolLabel {
    pool: String,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct PacketLabels {
    message: &'static str,
    direction: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct ReasonLabel {
    reason: &'static str,
}

// --- Kea statistic mapping ---

/// A mapped Kea statistic: metric family + optional bounded label values.
enum KeaMetric {
    Packets {
        message: &'static str,
        direction: &'static str,
    },
    ReceiveDrops,
    ParseFailures,
    AllocationFailures {
        reason: &'static str,
    },
    ReservationConflicts,
    Declined,
    LeaseReuses,
    Reclaimed,
}

/// Kea statistic-name -> metric mapping. Unmapped stats are ignored.
fn map_kea_stat(name: &str) -> Option<KeaMetric> {
    Some(match name {
        "pkt4-discover-received" => KeaMetric::Packets {
            message: "discover",
            direction: "received",
        },
        "pkt4-offer-sent" => KeaMetric::Packets {
            message: "offer",
            direction: "sent",
        },
        "pkt4-request-received" => KeaMetric::Packets {
            message: "request",
            direction: "received",
        },
        "pkt4-ack-sent" => KeaMetric::Packets {
            message: "ack",
            direction: "sent",
        },
        "pkt4-nak-sent" => KeaMetric::Packets {
            message: "nak",
            direction: "sent",
        },
        "pkt4-release-received" => KeaMetric::Packets {
            message: "release",
            direction: "received",
        },
        "pkt4-decline-received" => KeaMetric::Packets {
            message: "decline",
            direction: "received",
        },
        "pkt4-parse-failed" => KeaMetric::ParseFailures,
        "pkt4-receive-drop" => KeaMetric::ReceiveDrops,
        "v4-allocation-fail" => KeaMetric::AllocationFailures { reason: "total" },
        "v4-allocation-fail-shared-network" => KeaMetric::AllocationFailures {
            reason: "shared_network",
        },
        "v4-allocation-fail-subnet" => KeaMetric::AllocationFailures { reason: "subnet" },
        "v4-reservation-conflicts" => KeaMetric::ReservationConflicts,
        "declined-addresses" => KeaMetric::Declined,
        "v4-lease-reuses" => KeaMetric::LeaseReuses,
        "reclaimed-leases" => KeaMetric::Reclaimed,
        _ => return None,
    })
}

// --- Domain ---

#[derive(Debug, Clone)]
struct Pool {
    name: String,
    size: u64,
    active: u64,
    available: u64,
    utilization: f64,
}

#[derive(Debug, Clone)]
struct Lease {
    ip: String,
    mac: String,
    hostname: Option<String>,
    pool: String,
    state: String,
    start: Option<DateTime<Utc>>,
    expiry: Option<DateTime<Utc>>,
    origin: String,
    valid_mac: bool,
}

#[derive(Debug, Clone, Default)]
struct KeaStats {
    packets: Vec<(&'static str, &'static str, u64)>,
    receive_drops: Option<u64>,
    parse_failures: Option<u64>,
    allocation_failures: Vec<(&'static str, u64)>,
    reservation_conflicts: Option<u64>,
    declined: Option<u64>,
    lease_reuses: Option<u64>,
    reclaimed: Option<u64>,
}

/// Parsed DHCP snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct DhcpData {
    pools: Vec<Pool>,
    /// per pool -> counts by lease state
    lease_states: Vec<(String, &'static str, u64)>,
    with_hostname: u64,
    without_hostname: u64,
    with_valid_mac: u64,
    identity_coverage: Option<f64>,
    kea: Option<KeaStats>,
}

/// DHCP collector with a lock-free cached snapshot.
pub struct DhcpCollector {
    cache: Arc<CachedSnapshot<DhcpData>>,
    interval: Duration,
    timeout: Duration,
}

impl DhcpCollector {
    /// Creates a new collector and its scrape-time renderer.
    pub fn new(interval: Duration, timeout: Duration) -> (Self, DhcpRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                interval,
                timeout,
            },
            DhcpRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct DhcpRender {
    cache: Arc<CachedSnapshot<DhcpData>>,
    max_age: Duration,
}

impl PromCollector for DhcpRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let d = &snap.1;

        if !d.pools.is_empty() {
            let addrs = Family::<PoolStateLabels, Gauge>::default();
            let util = Family::<PoolLabel, F64Gauge>::default();
            for p in &d.pools {
                for (state, val) in [
                    ("total", p.size),
                    ("active", p.active),
                    ("available", p.available),
                ] {
                    addrs
                        .get_or_create(&PoolStateLabels {
                            pool: p.name.clone(),
                            state,
                        })
                        .set(val as i64);
                }
                util.get_or_create(&PoolLabel {
                    pool: p.name.clone(),
                })
                .set(p.utilization);
            }
            let m = encoder.encode_descriptor(
                "vyos_dhcp_pool_addresses",
                "DHCP pool address counts by state",
                None,
                addrs.metric_type(),
            )?;
            addrs.encode(m)?;
            let m = encoder.encode_descriptor(
                "vyos_dhcp_pool_utilization_ratio",
                "DHCP pool utilization ratio",
                None,
                util.metric_type(),
            )?;
            util.encode(m)?;
        }

        if !d.lease_states.is_empty() {
            let leases = Family::<PoolStateLabels, Gauge>::default();
            for (pool, state, val) in &d.lease_states {
                leases
                    .get_or_create(&PoolStateLabels {
                        pool: pool.clone(),
                        state,
                    })
                    .set(*val as i64);
            }
            let m = encoder.encode_descriptor(
                "vyos_dhcp_leases",
                "DHCP leases by pool and state",
                None,
                leases.metric_type(),
            )?;
            leases.encode(m)?;
        }

        // Identity coverage gauges.
        let with_host = Gauge::<i64>::default();
        with_host.set(d.with_hostname as i64);
        let m = encoder.encode_descriptor(
            "vyos_dhcp_leases_with_hostname",
            "Active leases with a hostname",
            None,
            with_host.metric_type(),
        )?;
        with_host.encode(m)?;

        let without_host = Gauge::<i64>::default();
        without_host.set(d.without_hostname as i64);
        let m = encoder.encode_descriptor(
            "vyos_dhcp_leases_without_hostname",
            "Active leases without a hostname",
            None,
            without_host.metric_type(),
        )?;
        without_host.encode(m)?;

        let valid_mac = Gauge::<i64>::default();
        valid_mac.set(d.with_valid_mac as i64);
        let m = encoder.encode_descriptor(
            "vyos_dhcp_leases_with_valid_mac",
            "Active leases with a valid MAC",
            None,
            valid_mac.metric_type(),
        )?;
        valid_mac.encode(m)?;

        if let Some(cov) = d.identity_coverage {
            let g = F64Gauge::default();
            g.set(cov);
            let m = encoder.encode_descriptor(
                "vyos_dhcp_identity_coverage_ratio",
                "Active leases with valid MAC and hostname / active",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }

        if let Some(kea) = &d.kea {
            render_kea(&mut encoder, kea)?;
        }

        Ok(())
    }
}

fn render_counter(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    value: Option<u64>,
) -> Result<(), std::fmt::Error> {
    let Some(v) = value else { return Ok(()) };
    let c = Counter::<u64>::default();
    c.inc_by(v);
    let m = encoder.encode_descriptor(name, help, None, c.metric_type())?;
    c.encode(m)
}

fn render_kea(encoder: &mut DescriptorEncoder, kea: &KeaStats) -> Result<(), std::fmt::Error> {
    if !kea.packets.is_empty() {
        let fam = Family::<PacketLabels, Counter>::default();
        for (message, direction, val) in &kea.packets {
            fam.get_or_create(&PacketLabels { message, direction })
                .inc_by(*val);
        }
        let m = encoder.encode_descriptor(
            "vyos_dhcp_packets",
            "Kea DHCPv4 packets by message and direction",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
    }

    render_counter(
        encoder,
        "vyos_dhcp_receive_drops",
        "Kea receive drops",
        kea.receive_drops,
    )?;
    render_counter(
        encoder,
        "vyos_dhcp_parse_failures",
        "Kea parse failures",
        kea.parse_failures,
    )?;
    render_counter(
        encoder,
        "vyos_dhcp_lease_reuses",
        "Kea lease reuses",
        kea.lease_reuses,
    )?;
    render_counter(
        encoder,
        "vyos_dhcp_leases_reclaimed",
        "Kea reclaimed leases",
        kea.reclaimed,
    )?;

    if !kea.allocation_failures.is_empty() {
        let fam = Family::<ReasonLabel, Counter>::default();
        for (reason, val) in &kea.allocation_failures {
            fam.get_or_create(&ReasonLabel { reason }).inc_by(*val);
        }
        let m = encoder.encode_descriptor(
            "vyos_dhcp_allocation_failures",
            "Kea allocation failures by reason",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
    }

    if let Some(v) = kea.reservation_conflicts {
        let fam = Family::<PoolLabel, Counter>::default();
        fam.get_or_create(&PoolLabel {
            pool: "unknown".to_string(),
        })
        .inc_by(v);
        let m = encoder.encode_descriptor(
            "vyos_dhcp_reservation_conflicts",
            "Kea reservation conflicts by pool",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
    }

    if let Some(v) = kea.declined {
        let fam = Family::<PoolLabel, Gauge>::default();
        fam.get_or_create(&PoolLabel {
            pool: "unknown".to_string(),
        })
        .set(v as i64);
        let m = encoder.encode_descriptor(
            "vyos_dhcp_declined_addresses",
            "Kea declined addresses by pool",
            None,
            fam.metric_type(),
        )?;
        fam.encode(m)?;
    }

    Ok(())
}

// --- Parsing ---

fn is_valid_mac(mac: &str) -> bool {
    let octets: Vec<&str> = mac.split(':').collect();
    octets.len() == 6
        && octets
            .iter()
            .all(|o| o.len() == 2 && o.chars().all(|c| c.is_ascii_hexdigit()))
}

fn sanitize_hostname(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).take(253).collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn parse_dhcp_time(s: &str) -> Option<DateTime<Utc>> {
    // Older VyOS releases emit "YYYY/MM/DD HH:MM:SS".
    NaiveDateTime::parse_from_str(s, "%Y/%m/%d %H:%M:%S")
        .ok()
        .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum LeaseTime {
    Text(String),
    UnixSeconds(f64),
}

impl LeaseTime {
    fn as_datetime(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Text(value) => parse_dhcp_time(value),
            Self::UnixSeconds(value) if value.is_finite() => {
                DateTime::<Utc>::from_timestamp(*value as i64, 0)
            }
            Self::UnixSeconds(_) => None,
        }
    }
}

#[derive(serde::Deserialize)]
struct RawPool {
    pool: String,
    #[serde(default)]
    size: u64,
    #[serde(default, alias = "leases")]
    active: u64,
    #[serde(default)]
    available: u64,
    #[serde(default, alias = "use_percentage")]
    utilization: f64,
}

#[derive(serde::Deserialize)]
struct RawLease {
    #[serde(alias = "ip")]
    ip_address: String,
    #[serde(default, alias = "mac")]
    mac_address: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    pool: String,
    #[serde(default)]
    state: String,
    start: Option<LeaseTime>,
    end: Option<LeaseTime>,
    #[serde(default)]
    origin: String,
}

fn parse_pools(bytes: &[u8]) -> Result<Vec<Pool>, CollectorError> {
    let raw: Vec<RawPool> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("dhcp pools JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|p| Pool {
            name: p.pool,
            size: p.size,
            active: p.active,
            available: p.available,
            utilization: p.utilization / 100.0,
        })
        .collect())
}

fn parse_leases(bytes: &[u8]) -> Result<Vec<Lease>, CollectorError> {
    let raw: Vec<RawLease> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("dhcp leases JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|l| {
            let valid_mac = is_valid_mac(&l.mac_address);
            Lease {
                valid_mac,
                hostname: sanitize_hostname(&l.hostname),
                start: l.start.as_ref().and_then(LeaseTime::as_datetime),
                expiry: l.end.as_ref().and_then(LeaseTime::as_datetime),
                ip: l.ip_address,
                mac: l.mac_address,
                pool: l.pool,
                state: l.state,
                origin: l.origin,
            }
        })
        .collect())
}

fn normalize_lease_state(state: &str) -> &'static str {
    match state {
        "active" => "active",
        "expired" => "expired",
        "free" => "free",
        "backup" => "backup",
        _ => "other",
    }
}

fn parse_kea(bytes: &[u8]) -> Result<KeaStats, CollectorError> {
    // Kea `statistic-get-all` response shape:
    //   {"result":0,"arguments":{"<stat>":[[value,"timestamp"],...], ...}}
    // Each statistic is a list of [value, timestamp] samples, most-recent first.
    #[derive(serde::Deserialize)]
    struct KeaResponse {
        result: i64,
        #[serde(default)]
        arguments: BTreeMap<String, Vec<(serde_json::Value, serde_json::Value)>>,
    }

    let resp: KeaResponse = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("kea stats JSON: {e}")))?;
    if resp.result != 0 {
        return Err(CollectorError::VersionUnsupported(format!(
            "kea statistic-get-all returned result={}",
            resp.result
        )));
    }

    let mut stats = KeaStats::default();
    for (name, samples) in &resp.arguments {
        let Some(metric) = map_kea_stat(name) else {
            continue;
        };
        // Take the most recent sample (first element); value is samples[0].0.
        let v = samples
            .first()
            .and_then(|(value, _ts)| value.as_u64())
            .unwrap_or(0);
        match metric {
            KeaMetric::Packets { message, direction } => {
                stats.packets.push((message, direction, v))
            }
            KeaMetric::ReceiveDrops => stats.receive_drops = Some(v),
            KeaMetric::ParseFailures => stats.parse_failures = Some(v),
            KeaMetric::AllocationFailures { reason } => stats.allocation_failures.push((reason, v)),
            KeaMetric::ReservationConflicts => stats.reservation_conflicts = Some(v),
            KeaMetric::Declined => stats.declined = Some(v),
            KeaMetric::LeaseReuses => stats.lease_reuses = Some(v),
            KeaMetric::Reclaimed => stats.reclaimed = Some(v),
        }
    }
    Ok(stats)
}

// --- Observations ---

impl DhcpCollector {
    fn lease_record(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        l: &Lease,
        is_static: bool,
    ) -> ObservationRecord {
        let identity_key = format!("{}|{}", l.ip, l.mac);
        let content_key = l
            .expiry
            .map(|e| e.timestamp().to_string())
            .unwrap_or_default();
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "lease",
            &meta.snapshot_id.to_string(),
            &identity_key,
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("origin".to_string(), serde_json::json!(l.origin));
        attributes.insert("static".to_string(), serde_json::json!(is_static));

        let (state, valid_until) = if is_static {
            ("static".to_string(), None)
        } else {
            (l.state.clone(), l.expiry)
        };

        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "lease",
            event: None,
            ip_address: Some(l.ip.clone()),
            mac_address: Some(l.mac.clone()),
            hostname: l.hostname.clone(),
            interface: None,
            network_segment: None,
            pool: Some(l.pool.clone()),
            state: Some(state),
            valid_from: l.start.unwrap_or(now),
            valid_until,
            confidence: "authoritative".to_string(),
            attributes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lease_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        event: &'static str,
        l: &LeaseKey,
        prev_snapshot: &str,
        prior_expiry: Option<i64>,
        new_expiry: Option<i64>,
    ) -> ObservationRecord {
        let identity_key = format!("{}|{}", l.ip, l.mac);
        let content_key = format!("{event}:{prev_snapshot}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            &identity_key,
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert(
            "prev_snapshot_id".to_string(),
            serde_json::json!(prev_snapshot),
        );
        if let Some(e) = prior_expiry {
            attributes.insert("prior_expiry".to_string(), serde_json::json!(e));
        }
        if let Some(e) = new_expiry {
            attributes.insert("new_expiry".to_string(), serde_json::json!(e));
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
            ip_address: Some(l.ip.clone()),
            mac_address: Some(l.mac.clone()),
            hostname: l.hostname.clone(),
            interface: None,
            network_segment: None,
            pool: l.pool.clone(),
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "authoritative".to_string(),
            attributes,
        }
    }
}

/// Identity/context carried across cycles for a lease key.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct LeaseKey {
    ip: String,
    mac: String,
    hostname: Option<String>,
    pool: Option<String>,
    expiry: Option<i64>,
    /// Source state at capture, e.g. "active" or "released".
    state: String,
}

/// Persisted state keyed `ip|mac`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct DhcpState {
    leases: BTreeMap<String, LeaseKey>,
    snapshot_id: String,
}

#[async_trait]
impl Collector for DhcpCollector {
    fn name(&self) -> &'static str {
        "dhcp"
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
        // Required ops (failure fails the cycle).
        let pools_payload = ctx
            .runner
            .run(&operations::DHCP_POOLS_V4, self.timeout())
            .await?;
        let pools = parse_pools(&pools_payload.bytes)?;

        let leases_payload = ctx
            .runner
            .run(&operations::DHCP_LEASES_V4, self.timeout())
            .await?;
        let leases = parse_leases(&leases_payload.bytes)?;

        let statics_payload = ctx
            .runner
            .run(&operations::DHCP_STATIC_V4, self.timeout())
            .await?;
        let statics = parse_leases(&statics_payload.bytes)?;

        // Kea stats: permission/source_unavailable degrades gracefully (protocol
        // metrics absent, cycle still complete); other Kea errors -> partial.
        let mut partial = false;
        let kea = match ctx
            .runner
            .run(&operations::KEA_STATS_V4, self.timeout())
            .await
        {
            Ok(p) => Some(parse_kea(&p.bytes)?),
            Err(SourceError::Permission(_)) | Err(SourceError::NotFound(_)) => None,
            Err(_) => {
                partial = true;
                None
            }
        };

        // --- Metrics aggregation ---
        let mut lease_states: BTreeMap<(String, &'static str), u64> = BTreeMap::new();
        let mut active = 0u64;
        let mut with_hostname = 0u64;
        let mut without_hostname = 0u64;
        let mut with_valid_mac = 0u64;
        let mut coverage_hits = 0u64;

        for l in &leases {
            let state = normalize_lease_state(&l.state);
            *lease_states.entry((l.pool.clone(), state)).or_insert(0) += 1;
            if state != "active" {
                continue;
            }
            active += 1;
            if l.valid_mac {
                with_valid_mac += 1;
            }
            if l.hostname.is_some() {
                with_hostname += 1;
            } else {
                without_hostname += 1;
            }
            if l.valid_mac && l.hostname.is_some() {
                coverage_hits += 1;
            }
        }

        let identity_coverage = if active > 0 {
            Some(coverage_hits as f64 / active as f64)
        } else {
            None
        };

        let data = DhcpData {
            pools,
            lease_states: lease_states
                .into_iter()
                .map(|((pool, state), c)| (pool, state, c))
                .collect(),
            with_hostname,
            without_hostname,
            with_valid_mac,
            identity_coverage,
            kea,
        };

        // --- Observations + transition events ---
        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete && !partial;
        let prev = ctx.state.load::<DhcpState>(self.name());
        let baseline = prev
            .as_ref()
            .filter(|p| p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut records = Vec::new();
        let mut current: BTreeMap<String, LeaseKey> = BTreeMap::new();
        // Keys (ip|mac) that are present this cycle in the explicit "released"
        // state. A key that was active in the prior baseline and is released now
        // is a genuine lease release (see derive_lease_events).
        let mut released_now: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();

        // Active-lease observations (dynamic). Invalid-MAC leases are excluded.
        for l in &leases {
            let norm = normalize_lease_state(&l.state);
            if !l.valid_mac {
                continue;
            }
            let key = format!("{}|{}", l.ip, l.mac);
            // A lease explicitly in the "released" state is recorded so the next
            // cycle can emit dhcp_lease_released; it is not an active observation.
            if l.state.eq_ignore_ascii_case("released") {
                released_now.insert(key);
                continue;
            }
            if norm != "active" {
                continue;
            }
            records.push(Self::lease_record(meta, now, l, false));
            current.insert(
                key,
                LeaseKey {
                    ip: l.ip.clone(),
                    mac: l.mac.clone(),
                    hostname: l.hostname.clone(),
                    pool: Some(l.pool.clone()),
                    expiry: l.expiry.map(|e| e.timestamp()),
                    state: l.state.clone(),
                },
            );
        }

        // Static mappings as lease observations.
        for s in &statics {
            records.push(Self::lease_record(meta, now, s, true));
        }

        // Derive transition events against the prior complete baseline.
        if let Some(base) = baseline.filter(|_| is_complete) {
            let prev_snap = prev
                .as_ref()
                .map(|p| p.data.snapshot_id.clone())
                .unwrap_or_default();
            derive_lease_events(
                meta,
                now,
                &prev_snap,
                &base.leases,
                &current,
                &released_now,
                now,
                &mut records,
            );
        }

        self.cache.store(data);

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            // When Kea stats degraded unexpectedly the snapshot is Partial, so the
            // sealed control record reflects that instead of claiming Complete.
            let emit_meta = if partial {
                meta.partial()
            } else {
                meta.clone()
            };
            obs.write_snapshot(emit_meta, records, now).await?;
        }

        // Persist state only after a successful complete (non-partial) cycle.
        if is_complete {
            ctx.store_state(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: DhcpState {
                        leases: current,
                        snapshot_id: meta.snapshot_id.to_string(),
                    },
                },
            );
        }

        Ok(CycleReport { records_emitted })
    }
}

#[allow(clippy::too_many_arguments)]
/// Emits started/renewed/released/expired/disappeared events by diffing the
/// prior and current lease sets keyed `ip|mac`.
fn derive_lease_events(
    meta: &SnapshotMeta,
    now: DateTime<Utc>,
    prev_snap: &str,
    prior: &BTreeMap<String, LeaseKey>,
    current: &BTreeMap<String, LeaseKey>,
    released_now: &std::collections::BTreeSet<String>,
    clock_now: DateTime<Utc>,
    out: &mut Vec<ObservationRecord>,
) {
    // Appearances / renewals.
    for (key, cur) in current {
        match prior.get(key) {
            None => out.push(DhcpCollector::lease_event(
                meta,
                now,
                "dhcp_lease_started",
                cur,
                prev_snap,
                None,
                cur.expiry,
            )),
            Some(old) => {
                let renewed = matches!(
                    (old.expiry, cur.expiry),
                    (Some(o), Some(n)) if n > o
                );
                if renewed {
                    out.push(DhcpCollector::lease_event(
                        meta,
                        now,
                        "dhcp_lease_renewed",
                        cur,
                        prev_snap,
                        old.expiry,
                        cur.expiry,
                    ));
                }
            }
        }
    }

    // Disappearances -> released/expired/disappeared.
    let now_ts = clock_now.timestamp();
    for (key, old) in prior {
        if current.contains_key(key) {
            continue;
        }
        // A key that was active and is now explicitly in the "released" state is a
        // genuine release; otherwise classify by expiry vs disappearance.
        let event = if released_now.contains(key) {
            "dhcp_lease_released"
        } else if old.expiry.map(|e| e <= now_ts).unwrap_or(false) {
            "dhcp_lease_expired"
        } else {
            "dhcp_lease_disappeared"
        };
        out.push(DhcpCollector::lease_event(
            meta, now, event, old, prev_snap, old.expiry, None,
        ));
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

    #[test]
    fn dhcp_time_retains_leap_seconds_and_unix_seconds() {
        let leap = parse_dhcp_time("2016/12/31 23:59:60").unwrap();
        assert_eq!(leap.to_rfc3339(), "2016-12-31T23:59:60+00:00");
        assert_eq!(
            LeaseTime::UnixSeconds(1_483_228_800.75)
                .as_datetime()
                .unwrap()
                .timestamp(),
            1_483_228_800
        );
        assert!(
            LeaseTime::UnixSeconds(f64::INFINITY)
                .as_datetime()
                .is_none()
        );
        assert!(parse_dhcp_time("2024/02/30 00:00:00").is_none());
    }

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "dhcp",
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
    async fn test_dhcp_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_dhcp_pool_addresses"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_dhcp_pool_addresses{pool=\"LAN\",state=\"total\"} 100"));
        assert!(out.contains("vyos_dhcp_pool_addresses{pool=\"LAN\",state=\"active\"} 3"));
        // Kea packets mapping.
        assert!(
            out.contains(
                "vyos_dhcp_packets_total{message=\"discover\",direction=\"received\"} 1520"
            )
        );
        assert!(out.contains("vyos_dhcp_parse_failures_total 3"));
        assert!(out.contains("vyos_dhcp_allocation_failures_total{reason=\"shared_network\"} 1"));
        // 3 active leases (incl invalid-mac); valid-mac active = 2; hostnames:
        // laptop-1 has host, .101 empty, invalid-mac excluded from valid_mac.
        assert!(out.contains("vyos_dhcp_leases_with_valid_mac 2"));
    }

    #[test]
    fn test_dhcp_live_field_and_epoch_shape_parse() {
        let pools = br#"[{
          "pool":"INFRA",
          "size":253,
          "leases":29,
          "available":224,
          "use_percentage":11.46
        }]"#;
        let leases = br#"[{
          "ip":"192.0.2.10",
          "state":"active",
          "pool":"INFRA",
          "end":1783961872.0,
          "origin":"local",
          "hostname":"router",
          "mac":"02:00:00:00:00:01",
          "start":1783875472.0,
          "remaining":"14:49:35"
        }]"#;

        let pools = parse_pools(pools).unwrap();
        let leases = parse_leases(leases).unwrap();

        assert_eq!(pools.len(), 1);
        assert_eq!(pools[0].active, 29);
        assert!((pools[0].utilization - 0.1146).abs() < 1e-12);
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].ip, "192.0.2.10");
        assert_eq!(leases[0].mac, "02:00:00:00:00:01");
        assert!(leases[0].start.is_some());
        assert!(leases[0].expiry.is_some());
    }

    #[tokio::test]
    async fn test_dhcp_lease_observations_exclude_invalid_mac() {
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
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let recs = captured.lock().unwrap_or_else(|e| e.into_inner());
        let leases: Vec<&ObservationRecord> = recs.iter().filter(|r| r.kind == "lease").collect();
        // 2 valid-mac active dynamic leases + 1 static = 3 lease records.
        assert_eq!(leases.len(), 3);
        // invalid-mac lease excluded.
        assert!(
            !leases
                .iter()
                .any(|r| r.ip_address.as_deref() == Some("192.168.1.150"))
        );
        // static mapping present with state=static.
        assert!(
            leases
                .iter()
                .any(|r| r.ip_address.as_deref() == Some("192.168.1.10")
                    && r.state.as_deref() == Some("static"))
        );
    }

    #[tokio::test]
    async fn test_dhcp_lease_disappeared_event() {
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
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        // Cycle 1: baseline.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        // Cycle 2: remove the .100 lease -> disappeared (expiry in future).
        runner.with_payload(
            "dhcp_leases_v4",
            br#"[{"ip_address":"192.168.1.101","mac_address":"aa:bb:cc:dd:ee:02","hostname":"","pool":"LAN","state":"active","start":"2026/07/11 09:00:00","end":"2026/07/11 21:00:00","origin":"dynamic"}]"#.to_vec(),
        );
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let evs = events.lock().unwrap_or_else(|e| e.into_inner());
        assert!(evs.iter().any(|e| e.starts_with("dhcp_lease_")));
    }

    #[tokio::test]
    async fn test_dhcp_lease_released_event() {
        // A lease active in the baseline that reappears in the explicit "released"
        // state must emit dhcp_lease_released (previously unreachable).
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
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));

        // Cycle 1: baseline includes the .100 active lease.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        // Cycle 2: .100 is now released (still present, explicit released state).
        runner.with_payload(
            "dhcp_leases_v4",
            br#"[{"ip_address":"192.168.1.100","mac_address":"aa:bb:cc:dd:ee:01","hostname":"host-a","pool":"LAN","state":"released","start":"2026/07/11 09:00:00","end":"2026/07/11 21:00:00","origin":"dynamic"}]"#.to_vec(),
        );
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let evs = events.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            evs.iter().any(|e| e == "dhcp_lease_released"),
            "expected dhcp_lease_released, got: {evs:?}"
        );
    }

    #[tokio::test]
    async fn test_dhcp_zero_pools_no_series() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("dhcp_pools_v4", b"[]".to_vec());
        runner.with_payload("dhcp_leases_v4", b"[]".to_vec());
        runner.with_payload("dhcp_static_v4", b"[]".to_vec());
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        assert!(!out.contains("vyos_dhcp_pool_addresses"));
        // identity coverage absent when 0 active.
        assert!(!out.contains("vyos_dhcp_identity_coverage_ratio"));
    }

    #[tokio::test]
    async fn test_dhcp_kea_permission_still_completes() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_error(
            "kea_stats_v4",
            SourceError::Permission("no sudo".to_string()),
        );
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) =
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        // Pool metrics present, Kea protocol metrics absent.
        assert!(out.contains("vyos_dhcp_pool_addresses"));
        assert!(!out.contains("vyos_dhcp_packets_total"));
    }

    #[tokio::test]
    async fn test_dhcp_kea_unexpected_error_emits_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        // A non-permission, non-notfound Kea failure degrades to a Partial snapshot.
        runner.with_error("kea_stats_v4", SourceError::Timeout(Duration::from_secs(5)));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(4);
        let statuses = Arc::new(std::sync::Mutex::new(Vec::<SnapshotStatus>::new()));
        let s2 = statuses.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                s2.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(req.meta.status);
                let _ = req.reply.send(Ok(()));
            }
        });
        let (ctx, _registry) = ctx_with(
            runner,
            tmp.path().to_path_buf(),
            Some(DeliveryHandle::new(tx, Duration::from_secs(5))),
        );
        let (collector, _render) =
            DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let seen = statuses.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.as_slice(), &[SnapshotStatus::Partial]);
    }
}
