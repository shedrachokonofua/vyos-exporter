# VyOS Exporter — Product Requirements

**Status:** Draft 1  
**Project:** `vyos-exporter`  
**Primary environment:** Aether homelab  
**Implementation language:** Rust

## 1. Product summary

`vyos-exporter` is a read-only telemetry and observation service for VyOS. It turns router-specific operational state into two useful data products:

1. **Prometheus metrics** for health, capacity, counters, alerting, and dashboards.
2. **Temporal network observations as append-only NDJSON** for the router-local OpenTelemetry Collector to tail, checkpoint, forward, and persist in ClickHouse.

The exporter will run directly on the VyOS router, where it can observe local operational state without a remote collection hop. It will expose a conventional `/metrics` endpoint to the router-local OpenTelemetry Collector and seal observations into persistent local NDJSON delivery files. The existing router-local Collector will scrape metrics, consume sealed files with durable receiver state, delete them after durable handoff, and forward their records over OTLP to the central Collector on `monitoring-stack`. The central Collector will route observation logs into ClickHouse. The exporter will hold no ClickHouse credentials and make no ClickHouse connection. Aether will own installation, file mounts, Collector configuration, delivery queues, storage, dashboards, and upgrades. Argos and Grafana will consume the stored data.

The project is broader than a DHCP lease exporter. DHCP is the first high-value identity source, while firewall, NAT, conntrack, WAN, service, neighbor, routing, and topology collectors make the exporter a general VyOS observability component.

## 2. Vision

The router is the point where network configuration, addressing, reachability, and policy converge. Aether should be able to observe that operational state without scraping human-oriented dashboards or relying on intermittent log events.

The desired end state is:

- Operators can see whether VyOS and its important subsystems are healthy.
- Capacity risks such as DHCP pool or conntrack exhaustion are visible before they cause an outage.
- Firewall and NAT activity can be trended and alerted on.
- WAN, PPPoE, default-route, and service failures are immediately visible.
- Every dynamically addressed device leaves an identity trail that can be queried historically.
- Argos findings can display the device identity that was valid at the time of the finding, even after an address has been reassigned.
- The same observation model can later incorporate data from switches, UniFi, Zeek, Suricata, DNS, and other network systems.

## 3. Product principles

### 3.1 Router-specific value

Prioritize state that only VyOS, or the router role, can authoritatively provide. Generic host CPU, memory, filesystem, and interface telemetry may remain in the existing host telemetry pipeline.

### 3.2 Metrics for aggregates, observations for identity

Prometheus is for bounded-cardinality numeric data. IP addresses, MAC addresses, hostnames, lease records, and topology records belong in structured observation logs and downstream ClickHouse tables rather than metric labels.

### 3.3 Historical truth

Dynamic addressing makes “current owner of this IP” insufficient. Observations must preserve when facts were seen and the time interval for which an association is believed to be valid.

### 3.4 Independent collectors

Each collector must fail, recover, and report health independently. A parser failure in a secondary collector must not take down DHCP collection or the metrics endpoint.

### 3.5 Read-only operation

The exporter observes VyOS. It does not modify configuration, renew leases, restart services, clear state, or apply remediations.

### 3.6 Useful when partially deployed

Prometheus collection and local observation production must remain useful without ClickHouse. OpenTelemetry owns checkpointed collection and delivery. Stored observations must remain queryable without Argos. Argos enrichment must be additive and must not change the identity or lifecycle of a finding.

### 3.7 Operational discipline learned from Argos

The exporter shall carry forward the parts of Argos that make a small infrastructure service trustworthy:

- One narrow, compiled long-running service rather than runtime plugins or a collection framework that executes arbitrary code.
- A `check` command that validates production contracts without changing router or database state.
- Explicit startup gates, systemd readiness notification, watchdog heartbeats, and graceful shutdown.
- Independent, non-overlapping work loops with bounded concurrency, deadlines, retry budgets, and queues.
- Fatal treatment for invalid configuration and incompatible contracts; visible retry for transient dependencies.
- Typed domain records and injected time rather than business logic reading the wall clock unpredictably.
- Coarse, bounded telemetry error categories; raw errors, identifiers, source output, and secrets never become metric attributes.
- Append-only observation files, OpenTelemetry-managed file offsets, a persistent sending queue, and idempotent downstream persistence.
- A strict repository boundary: this project owns its application and data contracts; Aether owns production deployment and policy.

## 4. System context

```text
                         +----------------------+
                         |        VyOS          |
                         | DHCP / firewall /    |
                         | NAT / routes / WAN   |
                         |  vyos-exporter       |
                         |  local Rust service  |
                         +----------+-----------+
                                    |
                         local scrape and file tail
                                    |
                    +---------------v----------------+
                    | router-local OTel Collector    |
                    | /metrics scrape + filelog      |
                    | durable offsets + send queue   |
                    +---------------+----------------+
                                    |
                              OTLP/HTTP push
                                    |
                    +---------------v----------------+
                    | central OTel on monitoring-stack|
                    | metrics routing + ClickHouse    |
                    +---------------+----------------+
                                    |
                    +---------------v----------+
                    | Grafana and Argos        |
                    | alerts, dashboards,      |
                    | finding enrichment       |
                    +--------------------------+
```

Zeek and Suricata remain responsible for rich network-flow and security-event telemetry. `vyos-exporter` supplies router state and identity context that complements those systems.

## 5. Users and use cases

### 5.1 Network operator

- See whether the router, WAN, default route, DHCP, DNS forwarding, firewall, and IDS services are operating normally.
- Alert on DHCP pool pressure, conntrack pressure, packet drops, collector staleness, and route loss.
- Compare current firewall and NAT activity with historical behavior.
- Diagnose when a service or interface changed state.

### 5.2 Security operator

- Resolve an IP address in a historical finding to the device that held it at that time.
- Search observations by IP, MAC address, hostname, interface, VLAN, or lease pool.
- Distinguish a reused IP from a continuously present device.
- Correlate firewall activity and Suricata health with security findings.

### 5.3 Aether platform maintainer

- Deploy one small, hardened service with declarative configuration.
- Scrape conventional Prometheus metrics.
- Install and supervise the service on VyOS through Aether.
- Keep the metrics listener router-local or restrict it to the local Collector/`monitoring-stack` at both bind and router-firewall layers.
- Mount only the dedicated observation directory into the router-local Collector, with permission to read and delete sealed delivery files.
- Manage filelog offsets, persistent delivery queues, ClickHouse credentials/schema, dashboards, alerts, and Collector lifecycle through Aether.
- Upgrade through a pinned, reproducible artifact.

## 6. Goals

1. Export high-value VyOS operational state using Prometheus conventions.
2. Produce a durable append-only history of DHCP leases and device presence observations for OpenTelemetry file collection.
3. Enable accurate as-of identity enrichment for Argos findings.
4. Provide a collector framework that can grow beyond DHCP without redesigning the service.
5. Make collection failures, parser drift, and output failures visible and diagnosable.
6. Ship as a reproducible Rust service suitable for long-running systemd deployment.
7. Establish a reusable versioned NDJSON and storage schema for future network-observation sources.

## 7. Scope

### 7.1 Initial product scope

- Exporter runtime, configuration, health endpoints, and self-observability.
- Read-only local VyOS source adapters.
- DHCP pool metrics and lease observations.
- ARP and IPv6 neighbor observations.
- Firewall rule counters.
- NAT and conntrack telemetry.
- WAN, PPPoE, default-route, and interface state.
- Selected router service health.
- Suricata operational telemetry and event-stream freshness.
- DNS forwarding, NTP synchronization, and kernel dataplane health.
- Router resource, filesystem, and time-synchronization health.
- VyOS version, boot, and configuration-state information.
- Prometheus output.
- Versioned append-only NDJSON observation output with safe rotation and retention.
- A router-local OpenTelemetry filelog contract with persistent offsets and delivery queues.
- A central OpenTelemetry routing contract for idempotent ClickHouse ingestion.
- Aether router deployment, systemd integration, firewalling, dashboards, alerts, and ClickHouse schema.
- Argos point-in-time device identity enrichment.

### 7.2 Expansion scope

- LLDP and router-visible topology observations.
- DNS forwarder health and useful aggregate statistics.
- Multiple VyOS routers.
- Switch forwarding-database observations.
- UniFi controller enrichment.
- A durable device/asset registry built from observations.
- IPv6 identity expansion and prefix-delegation history.

## 8. Functional requirements

### 8.1 Exporter runtime

The service shall:

- Run continuously under systemd on the VyOS router.
- Run as a dedicated unprivileged local account, with narrowly granted access to required router state.
- Load and validate a TOML configuration file at startup.
- Start collectors on independent schedules with configurable intervals, timeouts, and jitter.
- Expose Prometheus metrics and health endpoints over HTTP to the router-local OpenTelemetry Collector, with optional access from `monitoring-stack` only.
- Append structured observations and snapshot records as one JSON object per line to a persistent local file.
- Shut down gracefully, completing or cancelling in-flight work within a configured deadline.
- Emit structured logs suitable for the Aether logging pipeline.
- Expose build version, commit, and runtime self-metrics.
- Hold an exclusive local process lock so only one production instance uses the state and observation-output directories.
- Notify systemd of readiness only after configuration, local source access, listener binding, state ownership, and enabled output contracts validate.
- Send systemd watchdog heartbeats from the responsive outer supervisor loop rather than from individual collectors.

The production CLI shall remain deliberately small:

```text
vyos-exporter                 # run the service
vyos-exporter check           # read-only production preflight
vyos-exporter --version       # build and source compatibility metadata
```

`check` shall validate configuration, local data-source access, bind configuration, observation-directory readability/writability, record encoding, rotation configuration, and collector compatibility. It shall not start the HTTP listener, collect or append observations, modify router state, contact ClickHouse, or acquire the production process lock.

### 8.2 Collector framework

Every collector shall implement a common lifecycle:

1. Acquire source data through a typed local VyOS operation.
2. Parse the source into typed domain records.
3. Validate required fields and normalize timestamps and identifiers.
4. Publish bounded-cardinality metrics.
5. Produce zero or more temporal observations.
6. Record duration, success, error class, and last-success time.

Collectors shall be independently enabled and configured. One collector failure shall not prevent other collectors from publishing. Collector execution shall not overlap with itself unless explicitly permitted.

### 8.3 DHCP collector

The DHCP collector is the first authoritative source for dynamically assigned IPv4 identity.

It shall collect:

- Configured DHCP pools and their ranges.
- Pool capacity, active leases, available addresses, and utilization.
- Active lease IP address, MAC address, hostname when present, pool, state, start time, expiration time, and source server.
- Lease additions, renewals, expiration, release, and disappearance as derived state transitions.
- Static mappings visible in VyOS, distinguished from dynamic leases.
- DHCP service status and collection freshness.
- DHCP protocol counters including received, sent, discover, offer, request, acknowledgement, negative acknowledgement, release, decline, parse failure, and receive-drop counts.
- Allocation failures, reservation conflicts, declined addresses, reclaimed leases, and lease reuse counters globally and by bounded subnet or pool.
- Identity-quality gauges: active leases with and without hostname, active leases with valid MAC address, and the ratio of leases resolvable to a useful device identity.

The collector shall emit one normalized lease observation per lease per successful snapshot. It shall support a complete-snapshot marker so consumers can distinguish “record absent from a complete snapshot” from “collection failed.”

### 8.4 Neighbor collector

The neighbor collector shall turn router neighbor state into device-presence evidence.

It shall collect:

- IPv4 ARP entries.
- IPv6 neighbor-discovery entries.
- IP address, link-layer address, interface, address family, neighbor state, and observation time.
- Aggregate entry counts by interface, address family, and bounded state.

Neighbor observations shall carry a lower identity confidence than authoritative DHCP leases but may fill gaps for statically addressed or otherwise unleased devices.

Only entries containing a link-layer address shall produce identity observations. Incomplete, failed, probe, and other entries without a MAC address shall remain aggregate operational metrics; they shall not create phantom devices.

### 8.5 Firewall collector

The firewall collector shall export:

- Packet and byte counters for configured rules.
- Ruleset, address family, rule number, direction where available, and configured action.
- Default-action counters where VyOS exposes them.
- Counter reset detection or router-boot context sufficient to interpret resets.
- Aggregate drop and reject activity suitable for dashboards and alerts.
- An aggregate zone-to-zone traffic matrix derived from stable ruleset and jump topology, with packets, bytes, accepts, drops, and rejects by bounded source-zone, destination-zone, family, and action.

Rule descriptions may be exported only when they are configured, bounded, and stable. Free-form packet attributes and endpoint addresses shall not become metric labels.

### 8.6 NAT collector

The NAT collector shall export:

- Packet and byte counters for source, destination, and other supported NAT rule types.
- Rule number, ruleset/type, protocol class where bounded, and enabled state.
- Active NAT/session aggregates when VyOS exposes them efficiently.
- Counter reset context.

### 8.7 Conntrack collector

The conntrack collector shall export:

- Current entry count.
- Configured or kernel capacity limit.
- Utilization ratio.
- Insert failures, drops, early drops, invalid entries, table errors, search restarts, hash clashes, and overlong chains when exposed.
- Entry counts by bounded protocol and connection state where useful.
- Relevant table or subsystem errors.

The default metric set shall aggregate connections. Individual flows shall not be exported as metrics or observations by this collector.

### 8.8 WAN, PPPoE, routing, and interface collector

The connectivity collectors shall export:

- Administrative and operational state for selected interfaces.
- Carrier state and transition count when available.
- PPPoE session state, session uptime, address, and reconnection count.
- Presence and selected attributes of the default IPv4 and IPv6 routes.
- WAN address-change events as observations.
- Selected route counts and neighbor/session state needed to explain reachability.
- RX/TX error and drop counters where they provide router-specific value.
- Kernel IP discard, fragmentation failure, TCP retransmit and timeout, listen overflow/drop, UDP buffer error, and softnet drop/time-squeeze counters as bounded dataplane-health metrics.

Configuration shall identify which interfaces and routing tables represent WAN and other important roles.

### 8.9 Router service collector

The service collector shall report operational state for an allowlist of services, initially including:

- DHCP server
- DNS forwarder
- Suricata
- OpenTelemetry collector
- SSH

For each configured service it shall expose running state, failed state, restart count where available, and last state transition. Service names are configuration-bound and therefore acceptable labels.

The allowlist shall be configuration-aware: a service is expected only when the corresponding VyOS feature is configured or it is explicitly marked required. Installed-but-unused units and known optional companion units shall not page merely because systemd reports them failed.

### 8.10 Suricata operational collector

This collector shall report the health of Suricata as a router workload without duplicating its event feed.

It shall collect, where available:

- Capture, decoder, and processing packet counters.
- Kernel, capture, and internal drop counters.
- Engine uptime and reload state.
- Loaded rule count and rule-update age.
- Failed rule count, alert count, alert-queue overflow, suppressed alerts, emergency-mode transitions, flow-memcap pressure, and invalid or truncated decoder traffic.
- EVE output last-write time and age.
- Parse, output, and stream errors exposed by Suricata statistics.

### 8.11 Router information and configuration-state collector

This collector shall export:

- VyOS version and release information.
- Router boot time and uptime.
- Stable router identity.
- Whether the running configuration has uncommitted or unsaved changes, when detectable.
- A non-secret configuration revision or normalized hash suitable for change detection.
- Configuration-change observations containing time and revision, without storing secrets or full configuration content.

### 8.12 DNS, NTP, resource, and dataplane-health collectors

The exporter shall provide small, bounded collectors for router health that directly affects the trustworthiness or availability of network telemetry:

- DNS forwarding cache entries, configured maximum, cache bytes, service state, and query/error/cache-hit counters where the installed backend exposes them safely.
- NTP synchronization state, selected-source presence, stratum, system and last offset, RMS offset, root delay, root dispersion, frequency error, skew, source reachability, and last-receive age.
- Memory total and available bytes, filesystem capacity and free bytes for persistent writable filesystems, system load, and router uptime.
- Route counts by address family and bounded route source, including RIB/FIB divergence and offload/trap counts when exposed.
- Kernel and interface dataplane counters needed to distinguish upstream loss, forwarding pressure, and local telemetry blind spots.

Read-only filesystems that are intentionally full by construction, including the active VyOS squashfs image, shall be excluded from capacity alerts. Metrics shall focus on writable persistence and observation-delivery filesystems.

### 8.13 LLDP and topology collector

When enabled, this collector shall produce observations for router-visible LLDP neighbors:

- Local interface.
- Neighbor system name.
- Chassis and port identifiers.
- Management address when present.
- First-seen, last-seen, and current presence.

Topology identifiers shall remain in observation payloads and downstream ClickHouse rows rather than Prometheus labels except for low-cardinality aggregate counts.

## 9. Prometheus interface

### 9.1 HTTP endpoints

- `GET /metrics` — Prometheus/OpenMetrics exposition.
- `GET /healthz` — process liveness; succeeds while the service can run.
- `GET /readyz` — readiness; reports whether configuration is valid and required outputs have initialized.
- `GET /` — small human-readable service page with version and endpoint links; no sensitive state.

### 9.2 Exporter self-metrics

The baseline self-metric set shall include:

```text
vyos_exporter_build_info{version,revision}
vyos_exporter_collector_runs_total{collector,result}
vyos_exporter_collector_duration_seconds{collector}
vyos_exporter_collector_last_success_timestamp_seconds{collector}
vyos_exporter_collector_consecutive_failures{collector}
vyos_exporter_observations_total{collector,kind,result}
vyos_exporter_observation_file_bytes
vyos_exporter_observation_records_written_total{kind,result}
vyos_exporter_observation_last_write_timestamp_seconds
vyos_exporter_observation_rotations_total{result}
```

### 9.3 Domain metric examples

The exact set will be finalized against available VyOS output, but the public naming contract should converge on metrics such as:

```text
vyos_dhcp_pool_addresses{pool,state}
vyos_dhcp_pool_utilization_ratio{pool}
vyos_dhcp_leases{pool,state}
vyos_dhcp_packets_total{message,direction}
vyos_dhcp_receive_drops_total
vyos_dhcp_parse_failures_total
vyos_dhcp_allocation_failures_total{reason}
vyos_dhcp_reservation_conflicts_total{pool}
vyos_dhcp_declined_addresses{pool}
vyos_dhcp_identity_coverage_ratio

vyos_firewall_rule_packets_total{family,ruleset,rule,action}
vyos_firewall_rule_bytes_total{family,ruleset,rule,action}

vyos_nat_rule_packets_total{type,rule}
vyos_nat_rule_bytes_total{type,rule}

vyos_conntrack_entries
vyos_conntrack_limit
vyos_conntrack_utilization_ratio
vyos_conntrack_insert_failed_total
vyos_conntrack_drops_total{reason}
vyos_conntrack_errors_total{reason}

vyos_interface_up{interface,role}
vyos_pppoe_up{interface}
vyos_pppoe_session_uptime_seconds{interface}
vyos_default_route_present{family,table}
vyos_route_entries{family,source,plane}
vyos_interface_packets_total{interface,direction}
vyos_interface_drops_total{interface,direction}
vyos_interface_errors_total{interface,direction}
vyos_kernel_network_events_total{family,event}

vyos_service_up{service}
vyos_service_restarts_total{service}

vyos_suricata_capture_packets_total
vyos_suricata_capture_drops_total
vyos_suricata_eve_last_write_timestamp_seconds
vyos_suricata_rules_loaded
vyos_suricata_rules_failed
vyos_suricata_alert_queue_overflow_total
vyos_suricata_alerts_suppressed_total
vyos_suricata_flow_memuse_bytes
vyos_suricata_flow_memcap_events_total

vyos_dns_cache_entries
vyos_dns_cache_limit
vyos_dns_cache_bytes

vyos_ntp_synchronized
vyos_ntp_stratum
vyos_ntp_system_offset_seconds
vyos_ntp_root_dispersion_seconds
vyos_ntp_source_reachable{source_slot,selected}

vyos_memory_bytes{state}
vyos_filesystem_bytes{filesystem,state}

vyos_system_info{version,release}
vyos_config_unsaved_changes
```

### 9.4 Label policy

Metric labels may include controlled values such as collector, pool, interface, role, family, table, ruleset, rule number, action, service, protocol class, and bounded state.

The following shall not be metric labels:

- IP addresses
- MAC addresses
- Hostnames
- DHCP client identifiers
- Full route prefixes at unconstrained scale
- Flow tuples
- Error messages
- Arbitrary command output
- NTP source addresses or names

## 10. Network observations

### 10.1 Definition

An observation is a structured statement that a source reported a fact at a particular time. Examples include:

- VyOS reported MAC `aa:bb:...` leasing IP `192.168.7.42` with hostname `camera-1`.
- The router neighbor table associated an IP and MAC on interface `eth1.7`.
- LLDP reported a switch port adjacent to a router interface.
- The WAN address changed from one value to another.

The initial event vocabulary shall also support derived state transitions where both sides are known:

- `dhcp_lease_started`, `dhcp_lease_renewed`, `dhcp_lease_released`, `dhcp_lease_expired`, and `dhcp_lease_disappeared`
- `device_neighbor_appeared`, `device_neighbor_changed`, and `device_neighbor_disappeared`
- `wan_address_changed`, `default_route_changed`, and `pppoe_session_changed`
- `service_state_changed` and `ntp_sync_changed`
- `suricata_ruleset_reloaded` and `telemetry_blind_spot_started` or `telemetry_blind_spot_resolved`
- `firewall_policy_revision_changed` and `router_configuration_revision_changed`
- `lldp_neighbor_appeared`, `lldp_neighbor_changed`, and `lldp_neighbor_disappeared`
- `observation_delivery_gap`

Snapshot evidence remains the source of truth. Derived transition events are conveniences produced from consecutive complete snapshots and persisted exporter state; a restart, failed snapshot, or missing predecessor shall never invent a disappearance event. Events shall include the triggering source snapshot IDs and prior/new state needed for auditability.

Observations are append-oriented evidence. They are not immediately collapsed into a single permanent device identity. Consumers can resolve current or historical identity from the evidence and its confidence.

This follows a common temporal-data pattern: immutable facts, validity intervals, source precedence, and materialized current/as-of views.

### 10.2 OpenTelemetry file collection contract

The exporter shall write one complete JSON object per line into short-lived staging files and atomically publish them as sealed NDJSON delivery files. Records shall use UTF-8, UTC timestamps, stable field names, no multiline values, and no non-JSON preamble or footer.

Example:

```json
{"timestamp":"2026-07-11T18:42:00.000Z","schema_version":1,"observation_id":"01...","snapshot_id":"01...","source_instance":"gateway-1","source_type":"vyos_dhcp","kind":"lease","ip_address":"192.168.7.42","mac_address":"aa:bb:cc:dd:ee:ff","hostname":"camera-1","valid_from":"2026-07-11T18:42:00.000Z","valid_until":"2026-07-12T18:42:00.000Z","confidence":"authoritative","attributes":{}}
```

The file contract shall provide these semantics:

- Each line is independently parseable and represents exactly one observation or snapshot-control record.
- The exporter writes only to a `*.tmp` staging file that is excluded from OTel discovery.
- It writes complete lines, appends the snapshot-complete record, flushes and fsyncs the file, then atomically renames it to a unique `*.ndjson` name.
- A sealed `*.ndjson` file is immutable. The exporter never appends to, truncates, or reuses it.
- `schema_version`, `observation_id`, `snapshot_id`, `source_instance`, `source_type`, `kind`, and `timestamp` are required.
- Observation IDs are deterministic so replay after ambiguous delivery is harmless downstream.
- Snapshot rows precede their completion record in the file.
- Delivery filenames include a stable source instance, creation timestamp, and unique sequence or snapshot identifier.
- The normal cleanup owner is OTel, which deletes a sealed file after it has been successfully read and accepted by the downstream pipeline.
- Sealed files accumulate while OTel or its downstream pipeline cannot accept them, providing outage catch-up without a second exporter-owned queue.
- Stale `*.tmp` files from a crashed exporter are quarantined or removed on startup after validation; they are never ingested as complete snapshots.
- Records never contain raw VyOS output, credentials, or full configuration content.

The router-local OpenTelemetry Collector shall use a dedicated `filelog/vyos_observations` receiver configured with:

- A mount containing only the exporter observation directory, writable solely so OTel can remove fully consumed sealed files.
- An include pattern matching sealed `*.ndjson` files and excluding `*.tmp` and quarantine files.
- `storage: file_storage/vyos_observation_cursor` so file fingerprints and byte offsets survive Collector restarts.
- `start_at: beginning` for newly discovered observation files.
- `delete_after_read: true` with the required `filelog.allowFileDeletion` feature gate.
- Receiver `retry_on_failure` enabled with `max_elapsed_time: 0`, so downstream refusal pauses/retries the file rather than discarding its records.
- A JSON parser mapping the record timestamp and fields into an OpenTelemetry log record.
- Fixed resource attributes including `host.name`, `service.name=vyos-exporter`, `device.type=router`, and `log.source=vyos_observations`.
- An isolated log pipeline and OTLP/HTTP exporter with a persistent sending queue backed by a separate file-storage extension.

The central Collector on `monitoring-stack` shall route `log.source=vyos_observations` into a dedicated ClickHouse exporter and repo-owned ingest table. A synchronous materialized view shall normalize OTel resource/log attributes into the typed observation tables.

The receiver retry prevents deletion when the pipeline refuses a record. The file offset protects collection progress across receiver restarts. Once the exporter pipeline durably accepts the records, OTel may delete the sealed source file; its persistent sending queue then protects those records while the central Collector or ClickHouse is unavailable. All three behaviors are required for end-to-end recovery and shall be verified together.

### 10.3 Logical data model

The downstream ClickHouse model shall provide two logical tables.

#### `collector_snapshots`

One row per attempted collector snapshot:

```text
schema_version
snapshot_id
source_instance
collector
started_at
completed_at
status                 # complete | failed | partial
record_count
source_revision
error_class            # nullable, bounded
```

#### `network_observations`

One row per normalized fact:

```text
schema_version
observation_id
snapshot_id
source_type             # vyos_dhcp | vyos_neighbor | vyos_lldp | ...
source_instance
kind                    # lease | neighbor | topology | address_change | ...
observed_at
valid_from
valid_until             # nullable
ip_address              # nullable
mac_address             # nullable
hostname                # nullable
interface               # nullable
network_segment         # nullable
pool                    # nullable
state                   # nullable
confidence              # authoritative | strong | supporting | weak
attributes_json         # source-specific, bounded structured fields
```

The physical ClickHouse DDL may use typed address columns, low-cardinality strings, partitioning, and materialized views while preserving this logical contract.

### 10.4 Observation identity and idempotency

- `snapshot_id` shall identify one source/collector execution deterministically or by a persisted unique identifier.
- `observation_id` shall be deterministic for the normalized content and snapshot.
- Re-reading a file region or replaying a completed snapshot shall not create a semantically duplicated observation.
- OpenTelemetry delivery is at least once; observation IDs, materialized views, queries, and ClickHouse table engines shall produce idempotent results.
- Timestamp precision and UTC normalization shall be consistent across all sources.

### 10.5 Snapshot semantics

A successful complete snapshot asserts that all records visible to that collector were represented. A failed snapshot asserts nothing about absence. A partial snapshot is retained for diagnosis but shall not terminate prior validity intervals by absence alone.

For snapshot-style sources, current/as-of views may derive an interval from the first successful sighting through the last successful sighting or explicit lease expiry. For explicit event sources, the event’s own effective time should be used.

### 10.6 Retention and views

Aether shall provide:

- Undelivered sealed observation files on VyOS until OTel consumes them, bounded by a configured emergency age and byte cap.
- Raw observation retention sufficient for long-running identity history.
- A current-device view.
- An IP ownership as-of view or query helper.
- MAC history and IP history views.
- Collector freshness and coverage views.
- Optional rollups for operational events with much longer retention than raw high-volume data.

OTel normally deletes sealed files promptly after durable handoff. The exporter owns only staging recovery and emergency disk protection. OpenTelemetry owns receiver offsets and in-flight delivery durability. ClickHouse owns long-term history. Aether shall alert on accumulating sealed files, stale consumption, persistent-queue pressure, failed exports, and shrinking disk headroom before an emergency bound is reached.

## 11. Identity resolution

### 11.1 Source precedence

Identity resolution shall account for source authority and time. The initial precedence is:

1. Explicit static device mapping or operator declaration.
2. Active VyOS DHCP lease.
3. Other authoritative DHCP event source.
4. Router ARP/neighbor observation.
5. DNS-derived hostname or passive network evidence.

Precedence must not erase conflicting evidence. Conflicts shall remain queryable and may lower the resolved identity confidence.

### 11.2 Point-in-time lookup

Given an IP address and event timestamp, the resolver shall return:

- Best matching MAC address.
- Best matching hostname or display name.
- Network segment, interface, or lease pool when known.
- Evidence source.
- Validity interval.
- Confidence.
- Whether competing observations exist.

The lookup shall favor evidence valid at the event time, not the device currently holding the address.

### 11.3 Argos integration

Argos shall enrich findings at read/query time or during its enrichment pipeline with the best as-of identity. Initial enrichment shall be additive:

- Preserve existing finding IDs, fingerprints, lifecycle, and deduplication behavior.
- Add fields such as device name, MAC address, network segment, identity source, and confidence.
- Allow the UI to show the raw IP alongside resolved identity.
- Link to device/IP history when available.
- Continue to work when identity data is absent or stale.

## 12. Local VyOS collection

### 12.1 Deployment boundary

The exporter runs on the VyOS router. Collection therefore uses local operating-system, kernel, service, and VyOS operational interfaces rather than SSH. This removes remote authentication and network latency from every collection cycle and lets collectors use the most authoritative local representation available.

The exporter shall prefer sources in this order where they provide equivalent facts:

1. Stable kernel or service APIs such as netlink, procfs/sysfs, systemd D-Bus, and supported Unix sockets.
2. Stable structured local files or service control interfaces, including Kea and Suricata state intended for machine consumption.
3. VyOS operational commands with structured output.
4. Narrow, fixture-tested parsers for human-readable operational output when no structured source exists.

The initial source map is:

| Subsystem | Preferred local source | Compatibility fallback |
|---|---|---|
| Interfaces, addresses, routes, neighbors | Linux rtnetlink/netlink | Exact `ip -j` or VyOS operational query |
| Interface errors and link state | netlink plus procfs/sysfs counters | VyOS interface operational query |
| DHCP leases | VyOS raw DHCP operation backed by Kea, returning machine-readable JSON | Narrow read-only Kea adapter when additional fields are required |
| DHCP pools, statistics, and static mappings | VyOS raw DHCP operations plus a read-only Kea statistics adapter | Narrow parser around a scoped operational/configuration query |
| Firewall and NAT counters | nftables netlink or `nft --json` through a read-only adapter | VyOS firewall/NAT operational query for metadata not represented by nftables |
| Conntrack | netfilter conntrack interface plus procfs capacity/error counters | Exact local conntrack operational query |
| WAN, PPPoE, and default route | netlink plus the relevant local session/control interface | Narrow VyOS operational query |
| Service state | systemd D-Bus | Exact `systemctl show` property query |
| Suricata health | Supported Suricata Unix socket and statistics output | Bounded parser for the installed statistics file/output |
| VyOS version and configuration state | Scoped local VyOS operational/configuration query | Versioned parser for documented `show` output |
| DNS forwarding | VyOS raw operation where available, otherwise scoped backend statistics | Narrow parser for the bounded VyOS statistics table |
| NTP | VyOS raw NTP tracking and source operations | Chrony control output through a fixed adapter |
| Memory, filesystems, kernel network health | procfs/sysfs plus `statvfs` and netlink | Exact bounded local utilities returning machine-readable output |

The VyOS HTTPS API is not an initial runtime dependency. The exporter already runs locally, while the API supports configuration mutation and its keys are not scoped to a read-only subset. A future API adapter may be added for remote or multi-router deployment without changing collector domain contracts.

Source selection is per collector. The transport abstraction shall keep collectors independent of the underlying local source so a future VyOS API or improved structured interface does not change domain records, metrics, or observation contracts.

### 12.2 Local operation adapters

Local reads and commands shall be defined as compiled typed operations, never arbitrary configuration strings. Each adapter shall declare:

- Operation name and source class.
- Exact executable and argument vector, file, socket, or kernel interface.
- Required user/group/capability access.
- Expected output format.
- Supported VyOS and source-service version range.
- Timeout, maximum output size, and expected cost.
- Parser/schema version.

Where a source requires privilege, the service shall use the narrowest practical mechanism: read-only group membership, a specific capability, a root-owned helper exposing an enumerated operation, or an exact sudoers rule. The main HTTP and scheduling process shall not run as root.

The installed Kea control socket is not itself a read-only interface: it accepts lease mutation, configuration replacement, DHCP disable, and shutdown commands in addition to statistics queries. The exporter account shall not receive unrestricted access to that socket. If direct Kea statistics are needed, a root-owned adapter shall accept only fixed read operations such as statistics, status, version, configuration hash, and bounded lease enumeration, reject caller-supplied command names, and return a reduced schema. The same principle applies to the privileged nftables netlink interface and the Suricata command socket.

### 12.3 Collection behavior

- Concurrent local operations shall be bounded.
- Every command shall use an exact executable and argument vector without a shell.
- File and command reads shall have size bounds and deadlines.
- Retries shall use capped exponential backoff with jitter when retry is meaningful.
- Permission, parser, timeout, version, source-unavailable, and command-exit failures shall be distinguished using bounded error categories.
- Raw source output shall be suppressed by default and redacted before any diagnostic logging.
- Local collection must never invoke configuration-mode commands, mutate service state, or trigger operational actions.

### 12.4 Network exposure

The exporter HTTP listener is a metrics and health endpoint, not a general router API.

- It shall bind to loopback for router-local OTel scraping by default. If remote scraping is selected, it shall bind only to a configured internal router address, never a WAN address or all interfaces.
- Any remotely reachable listener shall be protected by a VyOS local-input firewall rule permitting only `monitoring-stack`.
- Application-level source allowlisting may provide defense in depth but does not replace the firewall rule.
- `/metrics`, `/healthz`, `/readyz`, and `/` share the same restricted listener.
- The exporter exposes no lease, neighbor, topology, raw source, configuration, query, debug, or administrative HTTP API.
- Observation delivery occurs through the local filesystem mount into OpenTelemetry, not over the network.
- The exporter requires no outbound network access for its normal data plane.

## 13. Configuration

Configuration shall be TOML with secrets referenced through files or environment-managed credentials rather than embedded in the main file.

Example:

```toml
[server]
listen = "127.0.0.1:9342"
shutdown_timeout = "15s"

[router]
instance = "gateway-1"
command_timeout = "15s"
max_concurrent_operations = 2
state_directory = "/var/lib/vyos-exporter"

[observations]
enabled = true
directory = "/config/vyos-exporter/observations"
staging_suffix = ".tmp"
sealed_suffix = ".ndjson"
max_records_per_file = 5000
max_open_duration = "30s"
emergency_max_age = "7d"
emergency_max_bytes = 268435456

[collectors.dhcp]
enabled = true
interval = "5m"

[collectors.neighbors]
enabled = true
interval = "1m"

[collectors.firewall]
enabled = true
interval = "30s"

[collectors.conntrack]
enabled = true
interval = "30s"

[collectors.connectivity]
enabled = true
interval = "30s"
wan_interfaces = ["pppoe0"]

[collectors.services]
enabled = true
interval = "30s"
services = ["kea-dhcp4-server", "dnsmasq", "suricata", "otelcol", "sshd"]

[collectors.time]
enabled = true
interval = "30s"

[collectors.system]
enabled = true
interval = "30s"
persistent_filesystems = ["/"]

[collectors.dns]
enabled = true
interval = "60s"

[collectors.suricata]
enabled = true
interval = "30s"
interface = "eth1"
```

Startup validation shall reject unknown required fields, invalid intervals, unwritable observation paths, unsafe suffixes, invalid sealing/emergency bounds, and incompatible collector combinations with actionable errors.

## 14. Reliability and failure behavior

### 14.1 Metrics continuity

- Exporter self-metrics shall always be exposed while the process is alive.
- On collector failure, `collector_last_success` shall retain its prior timestamp and failure metrics shall update.
- Metrics whose source has not completed successfully during the current process lifetime shall be absent rather than fabricated.
- Source-derived gauges may retain the last successful value for a bounded staleness window, accompanied by explicit freshness metrics.
- Counter reset context shall be visible after VyOS or the exporter restarts.

### 14.2 Observation delivery

- Observations shall be complete NDJSON lines before the corresponding complete-snapshot record is sealed.
- Source-instance identity, deterministic IDs, staging recovery, and sealed files shall survive exporter restarts and upgrades.
- Re-reading any line or sealed file shall be safe.
- Sealing, OTel deletion, and emergency bounds shall be deterministic and observable.
- Record count, staging/sealed file count and bytes, oldest sealed-file age, seal count, emergency deletion/drop count, write failures, and last successful seal shall be observable.
- Publication shall use fsync plus atomic rename from excluded `*.tmp` to discoverable `*.ndjson`. `copytruncate` is prohibited.
- The OTel file receiver shall persist fingerprints and byte offsets.
- The receiver shall retry indefinitely on downstream refusal and delete a sealed file only after successful pipeline acceptance.
- The observation pipeline shall use a dedicated OTel exporter with a persistent sending queue; an in-memory-only queue is insufficient.
- Central OTel, not the exporter, shall batch ClickHouse inserts and retry delivery.
- A ClickHouse outage shall not make the exporter unhealthy. It shall consume OTel persistent-queue and file-retention headroom until delivery resumes.
- If sealed files reach the emergency age or byte bound, the exporter shall protect router availability using a documented oldest-first policy, increment an explicit data-loss counter, emit a gap marker when writing can resume, and raise a critical alert. It shall never delete silently.

### 14.3 Parser and version drift

- Parsers shall return typed, diagnosable errors rather than panic.
- A malformed row shall not discard valid rows unless snapshot completeness can no longer be guaranteed.
- The exporter shall report detected VyOS version and parser compatibility.
- Unsupported source shapes shall fail the affected collector visibly.
- Sanitized fixtures from supported VyOS releases shall be retained in tests.

## 15. Security requirements

- Collection shall be read-only and run as a dedicated local router identity.
- The main exporter process shall not run as root.
- Local operations shall use exact argument vectors without invoking a shell.
- Router operations shall come from compiled adapters, not user-supplied command text.
- Credentials shall not appear in process arguments, configuration committed to Git, logs, metrics, or observation attributes.
- HTTP endpoints shall bind only to a configured internal router address and be protected by a VyOS local-input rule permitting `monitoring-stack` alone.
- Observation files shall be accessible only to the exporter account and the dedicated router-local OTel mount. OTel may read and delete sealed files but receives no access to other exporter or router state.
- No ClickHouse endpoint or credential shall be configured or stored on the router.
- Systemd hardening shall include a dedicated user, read-only filesystem protections, private temporary storage, restricted capabilities, and a writable state/observation directory.
- Any privileged helper shall expose a fixed operation allowlist, validate all arguments, and contain no general command-execution surface.
- Observation data shall be treated as sensitive network inventory and exposed only to authorized internal consumers.

## 16. Performance and cadence

Initial defaults:

| Collector class | Default interval | Purpose |
|---|---:|---|
| Connectivity and services | 30 seconds | Fast outage detection |
| NTP, resource, and dataplane health | 30 seconds | Detect router or telemetry trust failures |
| Firewall, NAT, conntrack | 30 seconds | Counter and capacity trends |
| DNS forwarding | 1 minute | Cache and resolver health |
| Neighbor state | 1 minute | Device presence and identity support |
| DHCP leases and pools | 5 minutes | Address ownership history |
| LLDP and topology | 5 minutes | Slowly changing topology |
| Router information/config state | 5 minutes | Change and version tracking |
| OTel filelog poll | 1 second | Tail newly appended observation records |

The service must remain lightweight enough for continuous operation in the VyOS routing dataplane environment. The initial steady-state target is:

- No more than 128 MiB resident memory under expected homelab scale.
- Negligible sustained CPU outside collection bursts.
- At most two concurrent local collection operations by default.
- No material increase in router load, packet loss, or service latency.
- A `/metrics` response suitable for a normal Prometheus scrape timeout.

Cadence, resource use, and command cost shall be validated during soak testing and tuned from evidence.

## 17. Rust implementation architecture

### 17.1 Technology choices

- Stable Rust edition supported by the project toolchain.
- Tokio for async scheduling and process/network I/O.
- Axum for HTTP endpoints.
- Serde and TOML for typed configuration and source decoding.
- A Prometheus/OpenMetrics client with explicit descriptor construction.
- `tracing` for structured logs and spans.
- Native Rust interfaces where practical, plus `tokio::process::Command` for narrowly scoped local VyOS operations.
- Direct systemd notification support for readiness, status, stopping, and watchdog messages.
- A sealed NDJSON batch writer with staging, atomic publication, crash recovery, and emergency disk bounds.

Crate selection shall favor maintained libraries, small dependency surfaces, rustls over native TLS, and straightforward cross-compilation.

### 17.2 Proposed module layout

```text
src/
  main.rs
  config.rs
  runtime.rs
  error.rs
  domain/
    mod.rs
    observation.rs
    snapshot.rs
    identity.rs
  sources/
    mod.rs
    local.rs
    kernel.rs
    services.rs
    operations.rs
  collectors/
    mod.rs
    dhcp.rs
    neighbors.rs
    firewall.rs
    nat.rs
    conntrack.rs
    connectivity.rs
    services.rs
    suricata.rs
    system.rs
    lldp.rs
  outputs/
    mod.rs
    http.rs
    prometheus.rs
    observations.rs
    ndjson.rs
    delivery_files.rs
  parsers/
    mod.rs
    vyos/
tests/
  fixtures/
  integration/
```

### 17.3 Internal contracts

- Transport operations return raw typed payloads plus source metadata.
- Parsers convert source payloads into versioned domain records.
- Collectors own scheduling and map domain records into metrics and observations.
- The Prometheus registry owns metric descriptors and atomic current values.
- The observation pipeline owns deterministic records, NDJSON encoding, staging, fsync/atomic sealing, emergency bounds, and snapshot completion.
- No output backend shall depend on another output backend.

## 18. Testing requirements

### 18.1 Unit and fixture tests

- Golden fixtures for every supported VyOS command/output form.
- Parser tests for normal, empty, partially malformed, and unexpected output.
- DHCP interval and transition derivation tests.
- Deterministic observation and snapshot ID tests.
- Metric name, help, type, and label-set golden tests.
- Configuration validation tests.
- Redaction tests proving secrets and high-cardinality identity fields do not leak into metrics or logs.

### 18.2 Property and robustness tests

- Parser fuzzing or property tests for untrusted command output.
- No panics from arbitrary source text.
- Timestamp and interval invariants.
- Deterministic observation encoding, safe replay, and stable snapshot ordering.
- Partial-write recovery, process restart, atomic sealing, OTel deletion, emergency cleanup, disk-full behavior, and bounded file growth.

### 18.3 Integration tests

- Fake local source and executable adapters covering success, timeout, permission failure, command failure, malformed output, and version drift.
- Network tests proving the listener rejects disallowed source addresses where application allowlisting is enabled.
- Router OTel integration test covering filelog parsing, persisted offsets, receiver refusal/retry, `delete_after_read`, Collector restart, persistent queue recovery, and sealed files.
- Central OTel/ClickHouse integration test using the production DDL, including replay after an ambiguous insert result.
- Prometheus scrape validation.
- Collector isolation test demonstrating one failed collector does not interrupt others.
- Graceful shutdown with in-flight collection and observation-file writes.
- End-to-end IP ownership as-of query across lease renewal and IP reuse.

### 18.4 Continuous integration

CI shall run:

- Formatting checks.
- Clippy with project-selected warnings denied.
- Unit and integration tests.
- Dependency policy and vulnerability checks.
- Reproducible Nix build for the deployment target.
- Schema compatibility checks for observation changes.

## 19. Deployment and Aether integration

### 19.1 Project repository

`vyos-exporter` shall remain a standalone project with its own:

- Rust package and lockfile.
- Nix flake/package.
- Test fixtures and CI.
- Changelog and versioning.
- Metric and observation schema documentation.
- Example configuration.

### 19.2 Aether responsibilities

The Aether repository shall own:

- The pinned exporter package or release reference.
- Installation and persistent upgrade mechanism on the VyOS router.
- The router-local systemd service, state directory, user/group access, optional narrow helper, and hardening configuration.
- Loopback or restricted Prometheus/OpenTelemetry scrape configuration.
- A dedicated observation-directory mount into the router OTel container, writable only for deletion of consumed sealed files.
- A dedicated `filelog/vyos_observations` receiver with file-storage-backed offsets.
- The `filelog.allowFileDeletion` feature gate plus `delete_after_read` and indefinite receiver retry.
- A dedicated persistent OTLP sending queue for observations.
- Central OTel routing for `log.source=vyos_observations`.
- ClickHouse credential delivery to the central Collector, never to the exporter.
- ClickHouse database, DDL, grants, retention, and materialized views.
- Grafana dashboards and alert rules.
- Argos configuration needed to query identity data.

### 19.3 Release model

- Semantic versioning for the exporter binary and configuration contract.
- An explicit schema version in every observation.
- Documented compatibility for metric renames and schema migrations.
- Reproducible release artifacts for x86_64 Linux initially.
- A self-contained router artifact with minimal runtime dependencies.
- An Aether upgrade procedure that runs `vyos-exporter check`, performs an atomic binary/config replacement, restarts the unit, verifies readiness and scrape success, and supports rollback to the previous pin.
- Aether pins a version and upgrades intentionally.

## 20. Dashboards and alerts

### 20.1 Exporter dashboard

- Collector success, latency, and last-success time.
- Staging/sealed file count, bytes and age, seals, OTel deletions, emergency drops, write failures, and last successful seal.
- OTel filelog consumption freshness, persistent-queue pressure, retention headroom, and ClickHouse delivery latency/errors.
- Exporter CPU, memory, restart, and build information.
- Detected VyOS version and parser compatibility.

### 20.2 Router operations dashboard

- WAN and PPPoE state and uptime.
- Default-route presence.
- DHCP pool use and lease counts.
- Conntrack use and insert failures.
- Firewall and NAT rule activity.
- Router service state and restarts.
- Suricata packet processing, drops, rule age, and EVE freshness.
- Suricata recent capture-drop ratio, decoder invalid/truncation rate, rules loaded/failed, alert-queue overflow, suppression, and flow-memcap pressure.
- NTP synchronization, selected-source health, offset, dispersion, and reachability.
- Writable filesystem headroom, available memory, load, interface error/drop rates, route counts, and kernel network-health rates.
- Firewall zone-to-zone traffic and policy-action matrix.
- DHCP protocol health, allocation failures, declines, conflicts, and identity coverage.
- Recent router configuration and address-change observations.

### 20.3 Device identity dashboard

- Current observed devices.
- Search by IP, MAC address, or hostname.
- Device address and hostname history.
- Lease pool and network-segment history.
- Conflicting identities and confidence.
- Observation-source freshness and coverage.

### 20.4 Initial alerts

- Exporter down or not ready.
- Collector stale or repeatedly failing.
- OTel filelog consumption stale or retention headroom falling.
- Persistent sending queue pressure, observation write/seal failure, emergency deletion, premature file removal, or collector-reported data gap.
- DHCP pool utilization above warning and critical thresholds.
- Conntrack utilization high or insert failures increasing.
- WAN/PPPoE down.
- Default route absent.
- Important router service down or restart-looping.
- Suricata capture drops increasing.
- Suricata recent capture-drop ratio above a sustained threshold, alert queue overflowing, rule failures increasing, or flow memcap/emergency mode entered.
- EVE output stale.
- NTP unsynchronized, no selected source, source reach lost, or offset/dispersion above threshold.
- Writable persistence or observation filesystem headroom low; available memory critically low or sustained load excessive.
- Interface or kernel drops, softnet time-squeeze, IP fragmentation failures, listen drops, or UDP buffer errors increasing materially.
- DHCP parse/drop/allocation/conflict/decline counters increasing, or identity coverage falling below its expected baseline.
- Firewall or NAT activity disappears unexpectedly on an otherwise active path.
- VyOS configuration changed or unsaved changes persist.

## 21. Milestones

### M0 — Foundation

- Rust service skeleton.
- Configuration and validation.
- HTTP, logging, shutdown, scheduler, and self-metrics.
- Local source abstraction, exact operation adapters, process lock, systemd readiness/watchdog support, and fixture test harness.
- Reproducible local and Nix build.

### M1 — Core router metrics

- VyOS/system information.
- Connectivity, WAN/PPPoE, route, and service collectors.
- Firewall, NAT, and conntrack collectors.
- Initial Prometheus dashboard and alerts.
- Deployment on the VyOS router with access restricted to `monitoring-stack` for soak testing.

### M2 — DHCP and device observations

- DHCP pools and lease parser.
- Neighbor collector.
- Observation and snapshot domain model.
- Sealed NDJSON delivery files with crash-safe atomic publication and emergency disk bounds.
- Router OTel filelog receiver with durable offsets, refusal retry, delete-after-read cleanup, and persistent forwarding queue.
- Central OTel routing plus ClickHouse schema, idempotent materialization, and replay tests.
- Current identity and IP ownership as-of views.

### M3 — Argos and Grafana identity experience

- Argos historical identity resolver.
- Finding enrichment fields and UI presentation.
- Device identity dashboard and search.
- Verified behavior through lease renewal and IP reassignment.

### M4 — Operational expansion

- Suricata operational telemetry.
- Configuration-state tracking.
- LLDP/topology observations.
- DNS forwarder telemetry where useful.

### M5 — Hardening and release

- Multi-day soak test.
- Parser compatibility matrix.
- Performance and router-impact validation.
- Security review and systemd hardening verification.
- Versioned public metric and observation contracts.
- First stable release pinned by Aether.

## 22. Acceptance criteria

The first production-ready release is accepted when:

1. Aether deploys the exporter reproducibly as a router-local VyOS service with credentials supplied outside Git, and the service survives the documented reboot and upgrade lifecycle.
2. `/metrics`, `/healthz`, and `/readyz` operate correctly and expose build and collector health.
3. The exporter endpoint is reachable by the router-local OTel Collector; if remote scraping is enabled, it is reachable from `monitoring-stack` and rejected from every non-allowed network, including WAN and ordinary LAN clients.
4. Prometheus metrics for DHCP, firewall, NAT, conntrack, connectivity, service health, and router information match contemporaneous VyOS operational output within documented timing tolerance.
5. Metric labels remain within the documented bounded-cardinality policy; IP, MAC, and hostname values never appear as labels.
6. Every successful DHCP snapshot produces an atomically sealed NDJSON file containing replayable lease observations and an unambiguous complete-snapshot record.
7. Given a finding timestamp and IP address, the identity query returns the lease holder valid at that time.
8. A test in which an IP moves from device A to device B resolves old findings to A and later findings to B.
9. Static, dynamic, and neighbor-only devices can be distinguished with source and confidence.
10. A collector parse, permission, or local command failure is visible but does not interrupt other collectors or the metrics endpoint.
11. A ClickHouse outage leaves the exporter operational; OTel persists queued records and catches up without semantic duplication after recovery.
12. Restarting or upgrading either process preserves exporter source identity and OTel file offsets; sealed files are neither skipped nor reread incorrectly.
13. OTel deletes a sealed source file only after the records are accepted by a pipeline backed by persistent storage; receiver refusal, restart, and downstream outage tests demonstrate recovery.
14. File and persistent-queue limits provide a measured recovery window; emergency cleanup increments a data-loss counter, emits a gap marker, and alerts rather than deleting silently.
15. `vyos-exporter check` validates production contracts without starting collection, appending observations, contacting ClickHouse, or modifying the router.
16. Systemd readiness, watchdog failure recovery, process locking, graceful shutdown, and atomic upgrade/rollback are verified on the router.
17. The router contains no ClickHouse credentials and the exporter makes no ClickHouse network connection.
18. Exporter logs and telemetry contain no credentials, full configurations, or sensitive raw source output.
19. Grafana contains working exporter, router operations, collector-pipeline, and device identity views plus the initial alert set.
20. Argos remains fully functional when the exporter or identity database is unavailable; enrichment degrades to the original IP representation.
21. A multi-day soak demonstrates stable memory, bounded observation-file/queue growth, sufficient retention headroom, and no material impact on VyOS latency, forwarding, or packet loss.
22. Removing the exporter does not interrupt routing, DHCP, Zeek, Suricata, or the existing Aether telemetry pipeline.

## 23. Product decisions

The following decisions define the initial project:

| Topic | Decision |
|---|---|
| Project shape | Standalone `vyos-exporter` repository |
| Language | Rust |
| Runtime location | Directly on the VyOS router |
| Router interaction | Read-only local kernel, service, file, socket, and operational-command adapters |
| Network exposure | Metrics/health on loopback for router-local OTel by default; any remote listener restricted to `monitoring-stack` |
| Operational output | Prometheus/OpenMetrics `/metrics` scraped by router-local OTel |
| Identity output | Immutable, atomically sealed versioned NDJSON delivery files consumed by OTel `filelog` |
| Collection checkpoint | OTel file-storage-backed file fingerprint and byte offset |
| Delivery ownership | Router OTel persistent queue and central OTel ClickHouse pipeline |
| Normal cleanup | OTel `delete_after_read` after receiver retry and durable pipeline acceptance |
| Router storage | Undelivered sealed files, with explicit emergency disk bounds and gap reporting |
| Primary identity source | VyOS DHCP leases |
| Supporting identity source | VyOS ARP/IPv6 neighbor state |
| Flow ownership | Zeek and Suricata continue to own network-flow/security events |
| Argos behavior | Additive as-of identity enrichment; finding identity stays stable |
| Infrastructure ownership | Router installation, systemd, file mounts, OTel offsets/queues/routing, ClickHouse credentials/DDL, scraping, dashboards, and alerts live in Aether |

## 24. Live VyOS validation and implementation notes

The source design was validated read-only on the Aether router running VyOS `2025.08.02-0020-rolling` on x86_64. This is evidence for the first compatibility fixture set, not a promise that every VyOS release has the same schema.

### 24.1 Proven structured sources

| Domain | Validated source | Result and implementation consequence |
|---|---|---|
| Interfaces, addresses, routes, neighbors | `ip -j` and `ip -s -j` | Structured link, address, route, neighbor, packet, error, and drop data works unprivileged. Neighbor rows without `lladdr` must not become identity observations. |
| DHCP leases | `/usr/libexec/vyos/op_mode/dhcp.py show_server_leases --family inet --raw` | JSON includes IP, MAC, hostname, pool, state, start, expiry, remaining time, and origin. |
| DHCP pool statistics | `/usr/libexec/vyos/op_mode/dhcp.py show_server_pool_statistics --family inet --raw` | JSON includes pool size, active leases, available addresses, and utilization. |
| DHCP static mappings | `/usr/libexec/vyos/op_mode/dhcp.py show_server_static_mappings --family inet --raw` | Structured empty/non-empty mapping list. |
| Kea protocol health | Fixed `statistic-get-all` request on `/run/kea/dhcp4-ctrl-socket` | Provides packet types, parse/drop failures, allocation failures, declines, reclaims, lease reuse, and reservation conflicts. Socket authority must be narrowed by an adapter. |
| Firewall | `/usr/sbin/nft --json list table ip vyos_filter` | JSON contains counters, actions, stable VyOS comments, ruleset/default-action identity, and chain topology sufficient for rule metrics and a zone matrix; requires privileged netlink access. |
| NAT | `/usr/libexec/vyos/op_mode/nat.py show_statistics --direction source --family inet --raw` | JSON exposes rule comments, matches, packet/byte counters, and masquerade action; currently requires privileged nftables access. |
| Conntrack | procfs count/limit plus `/usr/libexec/vyos/op_mode/conntrack.py show_statistics --raw` | Exposes capacity and per-CPU found, invalid, insert-failed, drop, early-drop, error, search-restart, clash, and chain-length counters. Aggregate CPUs and alert on increases, not lifetime totals. |
| Services | `systemctl show` fixed properties | Unprivileged structured properties include load, active/sub-state, restart count, and monotonic activation time. Expectations must follow configured features. |
| PPPoE/WAN | `ip -d -s -j link`, route netlink, and `ppp@<interface>` systemd properties | Supplies session/interface state, address, counters, default route, and a session-uptime anchor without parsing interactive CLI output. |
| Suricata | `suricatasc -c dump-counters /run/suricata/suricata.socket` plus `iface-stat` and `ruleset-stats` | Exposes capture loss, decoder validity, alert queues, suppression, rule health, flow/memcap state, engine uptime, and interface counters. Socket access requires a narrow adapter or deliberately scoped permission. |
| NTP | `/usr/libexec/vyos/op_mode/ntp.py show_tracking --raw` and `show_sources --raw` | Structured synchronization, stratum, offsets, dispersion, source selection, reachability, and last-receive data. |
| Routes | `/usr/libexec/vyos/op_mode/route.py show_summary --family inet|inet6 --raw` | Structured route counts by origin plus RIB, FIB, offload, and trap state. |
| Memory and filesystems | procfs, `statvfs`, and VyOS memory raw operation | Low-cost resource gauges; intentionally full squashfs mounts must be filtered. |
| DNS forwarding | VyOS forwarding statistics operation/table | Cache entries, configured maximum, and cache bytes are available; richer backend counters are optional and must not require fragile parsing. |

### 24.2 Router-specific signals that justified requirements

The live probe found examples that ordinary up/down monitoring would miss:

- Suricata had substantial cumulative kernel capture drops, non-zero rule failures, alert-queue overflow, and suppressed alerts while the service remained running. Recent counter rates and a sustained drop ratio therefore matter more than service state or lifetime ratios alone.
- Conntrack utilization was low while historical insert failures and drops were non-zero. Capacity and error-rate alerts answer different questions and both are required.
- Several neighbor entries were `FAILED` and lacked a MAC address. Counting them is operationally useful, but treating them as devices would corrupt identity history.
- Multiple installed systemd units were failed while their corresponding feature was unused or optional. Paging must be based on expected/configured services, not `systemctl --failed` globally.
- Interface and kernel counters exposed VLAN transmit drops, physical receive drops, fragmentation failures, TCP timeouts, and large softnet time-squeeze counts despite healthy basic reachability. Rate-based dataplane panels can identify where loss occurs.
- The router was NTP-synchronized with multiple reachable sources and small offset. Preserving that evidence matters because incorrect router time would weaken every observation timestamp and Argos as-of lookup.
- Writable persistence had ample capacity while the immutable live-image squashfs correctly reported 100 percent use. Filesystem alert filtering is mandatory.
- Kea's Unix socket was broadly accessible and advertised mutation commands alongside reads. The product must reduce authority rather than treating a local socket as inherently safe.

All cumulative source counters shall be exported as monotonic counters with boot/source reset context. Alerts shall use recent `rate` or `increase`, minimum traffic/sample gates, and sustained windows. Gauges such as current utilization, synchronization, freshness, and available bytes may alert on absolute thresholds.

### 24.3 Initial delivery tiers

| Tier | Collectors | Reason |
|---|---|---|
| Core | Exporter self-health, interfaces/WAN/PPPoE, routes, services, DHCP leases/pools, neighbors, conntrack, writable storage, memory, NTP | Highest operational and Argos identity value with mostly unprivileged structured sources. |
| Security visibility | Firewall/NAT, Suricata, Kea protocol health, kernel dataplane health | Detects policy activity and silent telemetry loss; requires carefully bounded privileged adapters. |
| Context | DNS cache, configuration revision, LLDP, detailed topology | Useful correlation and inventory context; can ship after the core observation contract is proven. |

## 25. Future product directions

- A unified device registry that assigns durable asset identities across changing MAC, IP, hostname, and network evidence.
- Switch forwarding-database observations to locate devices by physical port.
- UniFi observations for access point, SSID, radio, and wireless client context.
- Multi-router and multi-site collection.
- Full IPv6 lease, neighbor, and delegated-prefix identity history.
- Network-segment and policy context attached to Argos findings.
- Operator-authored aliases, ownership, criticality, and device classes.
- A source-quality model that learns which evidence is reliable in each network segment.
- Change-event integrations that correlate router configuration revisions with incidents.
- A stable observation ingestion API usable by other small infrastructure exporters.

## 26. Definition of done

The project is done for its first stable release when it operates as an ordinary, trusted part of Aether: it is reproducibly deployed, quiet when healthy, loud when stale or failing, accurately represents VyOS operational state, retains dynamic device history, and lets an Argos user answer who owned an address at the exact time a finding occurred.
