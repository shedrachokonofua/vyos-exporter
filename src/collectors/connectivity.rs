//! Connectivity collector (source_type `vyos_connectivity`).
//!
//! Interface state/counters, default-route presence, route-entry counts, and
//! kernel network-event counters from procfs. Emits a standing
//! `kind="address_change"` observation per WAN interface each complete cycle
//! plus wan_address_changed transition events. Follows
//! the cached-snapshot render pattern (see `conntrack.rs`).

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

const SOURCE_TYPE: &str = "vyos_connectivity";

// --- Labels ---

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct IfaceRoleLabels {
    interface: String,
    role: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct IfaceLabel {
    interface: String,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct IfaceDirLabels {
    interface: String,
    direction: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct RouteEntryLabels {
    family: &'static str,
    source: &'static str,
    plane: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct DefaultRouteLabels {
    family: &'static str,
    table: &'static str,
}

#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct KernelEventLabels {
    family: &'static str,
    event: &'static str,
}

// --- Domain ---

#[derive(Debug, Clone)]
struct Iface {
    name: String,
    role: &'static str,
    oper_up: bool,
    admin_up: bool,
    carrier_changes: u64,
    rx_packets: u64,
    tx_packets: u64,
    rx_bytes: u64,
    tx_bytes: u64,
    rx_errors: u64,
    tx_errors: u64,
    rx_dropped: u64,
    tx_dropped: u64,
}

#[derive(Debug, Clone, Default)]
struct ConnData {
    ifaces: Vec<Iface>,
    /// (family, present) for default route
    default_routes: Vec<(&'static str, bool)>,
    /// (family, source, count) route entries in the RIB
    route_entries: Vec<(&'static str, &'static str, u64)>,
    /// (family, event, value)
    kernel_events: Vec<(&'static str, &'static str, u64)>,
}

/// Connectivity collector over a configured WAN interface set.
pub struct ConnectivityCollector {
    cache: Arc<CachedSnapshot<ConnData>>,
    wan_interfaces: Vec<String>,
    interval: Duration,
    timeout: Duration,
}

impl ConnectivityCollector {
    /// Creates a new collector over the configured WAN interface list.
    pub fn new(
        interval: Duration,
        timeout: Duration,
        wan_interfaces: Vec<String>,
    ) -> (Self, ConnectivityRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                wan_interfaces,
                interval,
                timeout,
            },
            ConnectivityRender {
                cache,
                max_age: interval * 3,
            },
        )
    }

    fn role_of(&self, iface: &str) -> &'static str {
        if self.wan_interfaces.iter().any(|w| w == iface) {
            "wan"
        } else {
            "other"
        }
    }
}

/// Excludes virtual/loopback interfaces to bound cardinality.
fn is_scoped_interface(name: &str) -> bool {
    if name == "lo" {
        return false;
    }
    for prefix in ["dum", "veth", "docker", "podman"] {
        if name.starts_with(prefix) {
            return false;
        }
    }
    true
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct ConnectivityRender {
    cache: Arc<CachedSnapshot<ConnData>>,
    max_age: Duration,
}

impl PromCollector for ConnectivityRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let d = &snap.1;

        if !d.ifaces.is_empty() {
            render_interfaces(&mut encoder, &d.ifaces)?;
        }

        if !d.default_routes.is_empty() {
            let fam = Family::<DefaultRouteLabels, Gauge>::default();
            for (family, present) in &d.default_routes {
                fam.get_or_create(&DefaultRouteLabels {
                    family,
                    table: "main",
                })
                .set(i64::from(*present));
            }
            let m = encoder.encode_descriptor(
                "vyos_default_route_present",
                "Whether a default route exists in the main table",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if !d.route_entries.is_empty() {
            let fam = Family::<RouteEntryLabels, Gauge>::default();
            for (family, source, count) in &d.route_entries {
                fam.get_or_create(&RouteEntryLabels {
                    family,
                    source,
                    plane: "rib",
                })
                .set(*count as i64);
            }
            let m = encoder.encode_descriptor(
                "vyos_route_entries",
                "Route entries by family, source, and plane",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if !d.kernel_events.is_empty() {
            let fam = Family::<KernelEventLabels, Counter>::default();
            for (family, event, val) in &d.kernel_events {
                fam.get_or_create(&KernelEventLabels { family, event })
                    .inc_by(*val);
            }
            let m = encoder.encode_descriptor(
                "vyos_kernel_network_events",
                "Kernel network events by family and event",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

fn render_interfaces(
    encoder: &mut DescriptorEncoder,
    ifaces: &[Iface],
) -> Result<(), std::fmt::Error> {
    let up = Family::<IfaceRoleLabels, Gauge>::default();
    let admin = Family::<IfaceRoleLabels, Gauge>::default();
    let carrier = Family::<IfaceLabel, Counter>::default();
    let packets = Family::<IfaceDirLabels, Counter>::default();
    let bytes = Family::<IfaceDirLabels, Counter>::default();
    let errors = Family::<IfaceDirLabels, Counter>::default();
    let drops = Family::<IfaceDirLabels, Counter>::default();

    for i in ifaces {
        let role_label = IfaceRoleLabels {
            interface: i.name.clone(),
            role: i.role,
        };
        up.get_or_create(&role_label).set(i64::from(i.oper_up));
        admin.get_or_create(&role_label).set(i64::from(i.admin_up));
        carrier
            .get_or_create(&IfaceLabel {
                interface: i.name.clone(),
            })
            .inc_by(i.carrier_changes);
        for (direction, p, b, e, dr) in [
            ("rx", i.rx_packets, i.rx_bytes, i.rx_errors, i.rx_dropped),
            ("tx", i.tx_packets, i.tx_bytes, i.tx_errors, i.tx_dropped),
        ] {
            let label = IfaceDirLabels {
                interface: i.name.clone(),
                direction,
            };
            packets.get_or_create(&label).inc_by(p);
            bytes.get_or_create(&label).inc_by(b);
            errors.get_or_create(&label).inc_by(e);
            drops.get_or_create(&label).inc_by(dr);
        }
    }

    let m = encoder.encode_descriptor(
        "vyos_interface_up",
        "Interface oper state up",
        None,
        up.metric_type(),
    )?;
    up.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_admin_up",
        "Interface admin up",
        None,
        admin.metric_type(),
    )?;
    admin.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_carrier_changes",
        "Interface carrier changes",
        None,
        carrier.metric_type(),
    )?;
    carrier.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_packets",
        "Interface packets",
        None,
        packets.metric_type(),
    )?;
    packets.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_bytes",
        "Interface bytes",
        None,
        bytes.metric_type(),
    )?;
    bytes.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_errors",
        "Interface errors",
        None,
        errors.metric_type(),
    )?;
    errors.encode(m)?;
    let m = encoder.encode_descriptor(
        "vyos_interface_drops",
        "Interface drops",
        None,
        drops.metric_type(),
    )?;
    drops.encode(m)?;
    Ok(())
}

// --- Parsing ---

#[derive(serde::Deserialize)]
struct RawLinkStats {
    #[serde(default)]
    packets: u64,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    errors: u64,
    #[serde(default)]
    dropped: u64,
}

#[derive(serde::Deserialize)]
struct RawStats64 {
    rx: RawLinkStats,
    tx: RawLinkStats,
}

#[derive(serde::Deserialize)]
struct RawLink {
    ifname: String,
    #[serde(default)]
    operstate: String,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    carrier_changes: u64,
    stats64: Option<RawStats64>,
}

fn parse_links(
    bytes: &[u8],
    role_of: impl Fn(&str) -> &'static str,
) -> Result<Vec<Iface>, CollectorError> {
    let raw: Vec<RawLink> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ip link JSON: {e}")))?;
    let mut out = Vec::new();
    for l in raw {
        if !is_scoped_interface(&l.ifname) {
            continue;
        }
        let admin_up = l.flags.iter().any(|f| f == "UP");
        let stats = l.stats64;
        let (rx, tx) = match &stats {
            Some(s) => (&s.rx, &s.tx),
            None => {
                out.push(Iface {
                    role: role_of(&l.ifname),
                    oper_up: l.operstate == "UP",
                    admin_up,
                    carrier_changes: l.carrier_changes,
                    rx_packets: 0,
                    tx_packets: 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    rx_errors: 0,
                    tx_errors: 0,
                    rx_dropped: 0,
                    tx_dropped: 0,
                    name: l.ifname,
                });
                continue;
            }
        };
        out.push(Iface {
            role: role_of(&l.ifname),
            oper_up: l.operstate == "UP",
            admin_up,
            carrier_changes: l.carrier_changes,
            rx_packets: rx.packets,
            tx_packets: tx.packets,
            rx_bytes: rx.bytes,
            tx_bytes: tx.bytes,
            rx_errors: rx.errors,
            tx_errors: tx.errors,
            rx_dropped: rx.dropped,
            tx_dropped: tx.dropped,
            name: l.ifname,
        });
    }
    Ok(out)
}

/// Maps an `ip route` protocol string to the bounded source label.
fn route_source(proto: &str) -> &'static str {
    match proto {
        "kernel" => "kernel",
        "connected" => "connected",
        "static" => "static",
        "ospf" => "ospf",
        "bgp" => "bgp",
        _ => "other",
    }
}

#[derive(serde::Deserialize)]
struct RawRoute {
    dst: String,
    #[serde(default)]
    protocol: String,
}

/// Returns (default_present, per-source counts).
fn parse_routes(bytes: &[u8]) -> Result<(bool, BTreeMap<&'static str, u64>), CollectorError> {
    let raw: Vec<RawRoute> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ip route JSON: {e}")))?;
    let mut default_present = false;
    let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    for r in &raw {
        if r.dst == "default" {
            default_present = true;
        }
        *counts.entry(route_source(&r.protocol)).or_insert(0) += 1;
    }
    Ok((default_present, counts))
}

/// Extracts a numeric field from a `/proc/net/snmp`-style paired-line block.
/// `prefix` is e.g. "Tcp", `field` the header name.
fn snmp_field(text: &str, prefix: &str, field: &str) -> Option<u64> {
    let header_prefix = format!("{prefix}: ");
    let mut header: Option<Vec<&str>> = None;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(&header_prefix) else {
            continue;
        };
        let cols: Vec<&str> = rest.split_whitespace().collect();
        match &header {
            None => header = Some(cols),
            Some(hdr) => {
                let idx = hdr.iter().position(|h| *h == field)?;
                return cols.get(idx).and_then(|v| v.parse::<u64>().ok());
            }
        }
    }
    None
}

/// Parses `/proc/net/snmp6` single-column `Name<ws>Value` lines.
fn snmp6_field(text: &str, name: &str) -> Option<u64> {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some(name) {
            return it.next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    None
}

/// Sums a hex column across CPUs in `/proc/net/softnet_stat`.
fn softnet_sum(text: &str, col: usize) -> u64 {
    let mut sum = 0u64;
    for line in text.lines() {
        if let Some(v) = line.split_whitespace().nth(col) {
            sum = sum.saturating_add(u64::from_str_radix(v, 16).unwrap_or(0));
        }
    }
    sum
}

// --- Observation records ---

impl ConnectivityCollector {
    fn address_observation(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        interface: &str,
        family: &str,
        address: &str,
    ) -> ObservationRecord {
        let identity_key = format!("{interface}|{family}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "address_change",
            &meta.snapshot_id.to_string(),
            &identity_key,
            address,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("family".to_string(), serde_json::json!(family));
        attributes.insert("address".to_string(), serde_json::json!(address));
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "address_change",
            event: None,
            ip_address: Some(address.to_string()),
            mac_address: None,
            hostname: None,
            interface: Some(interface.to_string()),
            network_segment: None,
            pool: None,
            state: None,
            valid_from: now,
            valid_until: None,
            confidence: "strong".to_string(),
            attributes,
        }
    }

    fn address_event(
        meta: &SnapshotMeta,
        now: DateTime<Utc>,
        interface: &str,
        family: &str,
        prior: &str,
        new_addr: &str,
    ) -> ObservationRecord {
        let identity_key = format!("{interface}|{family}");
        let content_key = format!("{prior}->{new_addr}");
        let observation_id = crate::domain::identity::derive_observation_id(
            &meta.source_instance,
            SOURCE_TYPE,
            "event",
            &meta.snapshot_id.to_string(),
            &identity_key,
            &content_key,
        );
        let mut attributes = serde_json::Map::new();
        attributes.insert("family".to_string(), serde_json::json!(family));
        attributes.insert("prior_address".to_string(), serde_json::json!(prior));
        attributes.insert("new_address".to_string(), serde_json::json!(new_addr));
        ObservationRecord {
            timestamp: now,
            schema_version: 1,
            observation_id,
            snapshot_id: meta.snapshot_id.to_string(),
            source_instance: meta.source_instance.clone(),
            source_type: SOURCE_TYPE,
            kind: "event",
            event: Some("wan_address_changed"),
            ip_address: Some(new_addr.to_string()),
            mac_address: None,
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

/// Persisted WAN addresses keyed `interface|family`.
type ConnState = BTreeMap<String, String>;

#[derive(serde::Deserialize)]
struct RawAddrInfo {
    #[serde(default)]
    family: String,
    #[serde(default)]
    local: String,
    /// iproute2 address scope: "global", "link" (fe80::/link-local), "host".
    #[serde(default)]
    scope: String,
}

#[derive(serde::Deserialize)]
struct RawAddr {
    ifname: String,
    #[serde(default)]
    addr_info: Vec<RawAddrInfo>,
}

/// Extracts WAN interface addresses keyed `interface|family` -> address.
fn parse_wan_addresses(
    bytes: &[u8],
    wan: &[String],
) -> Result<BTreeMap<String, String>, CollectorError> {
    let raw: Vec<RawAddr> = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("ip addr JSON: {e}")))?;
    let mut out = BTreeMap::new();
    for a in &raw {
        if !wan.iter().any(|w| w == &a.ifname) {
            continue;
        }
        for info in &a.addr_info {
            // Only global-scope addresses are meaningful WAN addresses; skip
            // link-local (fe80::/10, scope "link") and host scope, which churn
            // and are not routable.
            if !info.scope.is_empty() && info.scope != "global" {
                continue;
            }
            let fam = match info.family.as_str() {
                "inet6" => "ipv6",
                "inet" => "ipv4",
                // Unknown/link-layer family: not a WAN IP address.
                _ => continue,
            };
            // First global address per family wins.
            out.entry(format!("{}|{}", a.ifname, fam))
                .or_insert_with(|| info.local.clone());
        }
    }
    Ok(out)
}

#[async_trait]
impl Collector for ConnectivityCollector {
    fn name(&self) -> &'static str {
        "connectivity"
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
        ObservationPolicy::EveryCycle
    }

    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let link = ctx.runner.run(&operations::IP_LINK, self.timeout()).await?;
        let ifaces = parse_links(&link.bytes, |n| self.role_of(n))?;

        let mut data = ConnData {
            ifaces,
            ..Default::default()
        };

        // Routes (v4 + v6).
        let r4 = ctx
            .runner
            .run(&operations::IP_ROUTE_V4, self.timeout())
            .await?;
        let (def4, counts4) = parse_routes(&r4.bytes)?;
        data.default_routes.push(("ipv4", def4));
        for (source, c) in counts4 {
            data.route_entries.push(("ipv4", source, c));
        }
        if let Ok(r6) = ctx
            .runner
            .run(&operations::IP_ROUTE_V6, self.timeout())
            .await
        {
            let (def6, counts6) = parse_routes(&r6.bytes)?;
            data.default_routes.push(("ipv6", def6));
            for (source, c) in counts6 {
                data.route_entries.push(("ipv6", source, c));
            }
        }

        // Kernel network events (procfs; each optional).
        collect_kernel_events(ctx, &mut data, self.timeout()).await;

        // WAN address observations + change events.
        let now = ctx.clock.now();
        let is_complete = meta.status == SnapshotStatus::Complete;
        let (addrs, addr_ok) = match ctx.runner.run(&operations::IP_ADDR, self.timeout()).await {
            Ok(p) => (parse_wan_addresses(&p.bytes, &self.wan_interfaces)?, true),
            Err(_) => (BTreeMap::new(), false),
        };

        let prev = ctx.state.load::<ConnState>(self.name());
        let baseline: Option<&ConnState> = prev
            .as_ref()
            .filter(|p| is_complete && p.status == SnapshotStatus::Complete)
            .map(|p| &p.data);

        let mut records = Vec::new();
        for (key, addr) in &addrs {
            let Some((iface, family)) = key.split_once('|') else {
                continue;
            };
            records.push(Self::address_observation(meta, now, iface, family, addr));
            let changed = baseline
                .and_then(|b| b.get(key))
                .filter(|prior| *prior != addr);
            if let Some(prior) = changed {
                records.push(Self::address_event(meta, now, iface, family, prior, addr));
            }
        }

        // Family disappearance: a global address present in the prior baseline
        // but absent now (with a successful probe) is a WAN address loss. Emit a
        // change event to an empty new-address so consumers see the transition;
        // the baseline is replaced below, dropping the stale entry.
        if let (true, Some(base)) = (addr_ok, baseline) {
            for (key, prior) in base {
                if addrs.contains_key(key) {
                    continue;
                }
                let Some((iface, family)) = key.split_once('|') else {
                    continue;
                };
                records.push(Self::address_event(meta, now, iface, family, prior, ""));
            }
        }

        self.cache.store(data);

        let mut records_emitted = 0;
        if let (false, Some(obs)) = (records.is_empty(), &ctx.observations) {
            records_emitted = records.len();
            obs.write_snapshot(meta.clone(), records, now).await?;
        }

        // Only persist the baseline when ip addr succeeded; a transient failure
        // must not erase the prior complete baseline (global rule).
        if is_complete && addr_ok {
            ctx.store_state(
                self.name(),
                &PrevState {
                    snapshot_id: meta.snapshot_id.to_string(),
                    completed_at: now,
                    status: SnapshotStatus::Complete,
                    data: addrs,
                },
            );
        }

        Ok(CycleReport { records_emitted })
    }
}

/// Collects kernel network-event counters from procfs, tolerating missing files.
async fn collect_kernel_events(ctx: &CollectorCtx, data: &mut ConnData, timeout: Duration) {
    async fn read_text(
        ctx: &CollectorCtx,
        op: &'static operations::Operation,
        timeout: Duration,
    ) -> Option<String> {
        let payload = ctx.runner.run(op, timeout).await.ok()?;
        String::from_utf8(payload.bytes).ok()
    }

    if let Some(text) = read_text(ctx, &operations::PROC_NET_SNMP, timeout).await {
        push_opt(
            data,
            "ipv4",
            "ip_in_discards",
            snmp_field(&text, "Ip", "InDiscards"),
        );
        push_opt(
            data,
            "ipv4",
            "ip_frag_fails",
            snmp_field(&text, "Ip", "FragFails"),
        );
        push_opt(
            data,
            "ipv4",
            "tcp_retrans_segs",
            snmp_field(&text, "Tcp", "RetransSegs"),
        );
        push_opt(
            data,
            "ipv4",
            "udp_rcvbuf_errors",
            snmp_field(&text, "Udp", "RcvbufErrors"),
        );
        push_opt(
            data,
            "ipv4",
            "udp_sndbuf_errors",
            snmp_field(&text, "Udp", "SndbufErrors"),
        );
    }
    if let Some(text) = read_text(ctx, &operations::PROC_NET_NETSTAT, timeout).await {
        push_opt(
            data,
            "ipv4",
            "tcp_timeouts",
            snmp_field(&text, "TcpExt", "TCPTimeouts"),
        );
        push_opt(
            data,
            "ipv4",
            "tcp_listen_overflows",
            snmp_field(&text, "TcpExt", "ListenOverflows"),
        );
        push_opt(
            data,
            "ipv4",
            "tcp_listen_drops",
            snmp_field(&text, "TcpExt", "ListenDrops"),
        );
    }
    if let Some(text) = read_text(ctx, &operations::PROC_NET_SNMP6, timeout).await {
        push_opt(
            data,
            "ipv6",
            "ip_in_discards",
            snmp6_field(&text, "Ip6InDiscards"),
        );
        push_opt(
            data,
            "ipv6",
            "ip_frag_fails",
            snmp6_field(&text, "Ip6FragFails"),
        );
        push_opt(
            data,
            "ipv6",
            "udp_rcvbuf_errors",
            snmp6_field(&text, "Udp6RcvbufErrors"),
        );
        push_opt(
            data,
            "ipv6",
            "udp_sndbuf_errors",
            snmp6_field(&text, "Udp6SndbufErrors"),
        );
    }
    if let Some(text) = read_text(ctx, &operations::PROC_SOFTNET, timeout).await {
        data.kernel_events
            .push(("all", "softnet_dropped", softnet_sum(&text, 1)));
        data.kernel_events
            .push(("all", "softnet_time_squeeze", softnet_sum(&text, 2)));
    }
}

fn push_opt(data: &mut ConnData, family: &'static str, event: &'static str, value: Option<u64>) {
    if let Some(v) = value {
        data.kernel_events.push((family, event, v));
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
            collector: "connectivity",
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
    async fn test_connectivity_cycle_and_render() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, render_col) = ConnectivityCollector::new(
            Duration::from_secs(15),
            Duration::from_secs(5),
            vec!["eth0".to_string()],
        );
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_interface_up"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        // eth0 wan, up; eth1 other, down; lo and veth excluded.
        assert!(out.contains("vyos_interface_up{interface=\"eth0\",role=\"wan\"} 1"));
        assert!(out.contains("vyos_interface_up{interface=\"eth1\",role=\"other\"} 0"));
        assert!(!out.contains("interface=\"lo\""));
        assert!(!out.contains("veth1234"));
        // counters
        assert!(
            out.contains(
                "vyos_interface_packets_total{interface=\"eth0\",direction=\"rx\"} 152340"
            )
        );
        // default route present ipv4
        assert!(out.contains("vyos_default_route_present{family=\"ipv4\",table=\"main\"} 1"));
        // route entries by source
        assert!(out.contains("vyos_route_entries{family=\"ipv4\",source=\"bgp\",plane=\"rib\"} 1"));
        // kernel events: snmp InDiscards=42, softnet dropped summed hex 0x67+0x10.
        assert!(out.contains(
            "vyos_kernel_network_events_total{family=\"ipv4\",event=\"ip_in_discards\"} 42"
        ));
        assert!(out.contains(
            "vyos_kernel_network_events_total{family=\"ipv4\",event=\"tcp_timeouts\"} 512"
        ));
        // softnet_dropped = 0x67 + 0x10 = 103 + 16 = 119
        assert!(out.contains(
            "vyos_kernel_network_events_total{family=\"all\",event=\"softnet_dropped\"} 119"
        ));
        // ipv6 snmp6
        assert!(out.contains(
            "vyos_kernel_network_events_total{family=\"ipv6\",event=\"ip_in_discards\"} 7"
        ));
    }

    #[tokio::test]
    async fn test_connectivity_wan_address_observation() {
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
        let (collector, _render) = ConnectivityCollector::new(
            Duration::from_secs(15),
            Duration::from_secs(5),
            vec!["eth0".to_string()],
        );

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let recs = captured.lock().unwrap_or_else(|e| e.into_inner());
        // Standing address_change observation for eth0 ipv4 and ipv6.
        let addr = recs
            .iter()
            .find(|r| {
                r.kind == "address_change"
                    && r.attributes.get("family").and_then(|v| v.as_str()) == Some("ipv4")
            })
            .expect("ipv4 address observation");
        assert_eq!(addr.interface.as_deref(), Some("eth0"));
        assert_eq!(addr.ip_address.as_deref(), Some("203.0.113.7"));
    }

    #[tokio::test]
    async fn test_connectivity_bad_link_json_is_parse_error() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("ip_link", b"not json".to_vec());
        let (ctx, _registry) = ctx_with(runner, tmp.path().to_path_buf(), None);
        let (collector, _render) =
            ConnectivityCollector::new(Duration::from_secs(15), Duration::from_secs(5), vec![]);

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }

    #[test]
    fn test_interface_scope() {
        assert!(is_scoped_interface("eth0"));
        assert!(!is_scoped_interface("lo"));
        assert!(!is_scoped_interface("veth9a"));
        assert!(!is_scoped_interface("docker0"));
    }

    #[test]
    fn test_parse_wan_skips_link_local_and_unknown_family() {
        let json = br#"[{"ifname":"eth0","addr_info":[
            {"family":"inet6","local":"fe80::1","scope":"link"},
            {"family":"inet6","local":"2001:db8::7","scope":"global"},
            {"family":"inet","local":"203.0.113.7","scope":"global"},
            {"family":"link/ether","local":"aa:bb:cc:dd:ee:ff"}
        ]}]"#;
        let wan = vec!["eth0".to_string()];
        let out = parse_wan_addresses(json, &wan).unwrap();
        // Global IPv6 chosen over the link-local fe80:: that appears first.
        assert_eq!(
            out.get("eth0|ipv6").map(String::as_str),
            Some("2001:db8::7")
        );
        assert_eq!(
            out.get("eth0|ipv4").map(String::as_str),
            Some("203.0.113.7")
        );
        // No key for the link-layer family.
        assert_eq!(out.len(), 2);
    }

    #[tokio::test]
    async fn test_connectivity_family_disappearance_event() {
        // eth0 has ipv4+ipv6 in cycle 1; ipv6 disappears in cycle 2 -> event.
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<crate::outputs::delivery_files::WriteRequest>(16);
        let events = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let ev2 = events.clone();
        let drainer = tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                let mut g = ev2.lock().unwrap_or_else(|e| e.into_inner());
                for r in &req.records {
                    if let Some(e) = r.event {
                        let fam = r
                            .attributes
                            .get("family")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let new = r
                            .attributes
                            .get("new_address")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        g.push((format!("{e}|{fam}"), new));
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
        let (collector, _render) = ConnectivityCollector::new(
            Duration::from_secs(15),
            Duration::from_secs(5),
            vec!["eth0".to_string()],
        );

        // Cycle 1: baseline with ipv4 + ipv6 on eth0.
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        // Cycle 2: ipv6 gone from eth0.
        runner.with_payload(
            "ip_addr",
            br#"[{"ifname":"eth0","addr_info":[{"family":"inet","local":"203.0.113.7","scope":"global"}]}]"#.to_vec(),
        );
        collector.run_cycle(&ctx, &meta()).await.unwrap();
        drop(ctx);
        let _ = drainer.await;

        let evs = events.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            evs.iter()
                .any(|(k, new)| k == "wan_address_changed|ipv6" && new.is_empty()),
            "expected ipv6 disappearance event, got: {evs:?}"
        );
    }
}
