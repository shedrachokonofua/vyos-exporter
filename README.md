# vyos-exporter

`vyos-exporter` runs on a VyOS router, reads local commands, procfs and Unix
sockets, and exposes cached Prometheus metrics. Run it as a dedicated account
with narrowly scoped passwordless `sudo` access to the privileged operations
in [`src/sources/operations.rs`](src/sources/operations.rs). It can also write
sealed NDJSON observations for a separately deployed OpenTelemetry Collector;
ordinary Prometheus scraping does not require that pipeline.

Operators can use it to monitor DHCP capacity, firewall and NAT counters,
conntrack pressure, interface and route health, service state, DNS, NTP and
Suricata. LLDP is opt-in. For example, the firewall collector's fixture test
asserts this rendered sample; the value is test data, not a live measurement:

```text
vyos_firewall_rule_packets_total{family="ipv4",ruleset="VYOS_FW_FORWARD",rule="10",action="accept"} 15000
```

[Install and configure](#install-and-configure) · [Preflight and scrape](#preflight-and-scrape) ·
[Collectors and telemetry](#collectors-and-telemetry) · [Observations](#observations) ·
[Compatibility and limits](#compatibility-and-limits) · [Development](#development)

## Install and configure

Release artifacts target `x86_64-unknown-linux-musl`: `vyos-exporter-linux-amd64`,
`kea-helper-linux-amd64`, and `SHA256SUMS`. Verify checksums and install the
binaries on the router using your deployment system. Annotated `vX.Y.Z` tags
publish immutable GitLab Generic Package files and a GitLab Release; `main`
also publishes a convenience `latest` package. Aether pins both version and
SHA-256 rather than consuming `latest` or an expiring CI artifact.

Start with [`examples/vyos-exporter.toml`](examples/vyos-exporter.toml), copy
it to `/etc/vyos-exporter/config.toml`, and set a unique `router.instance`,
management listener, WAN interfaces, expected services and persistent mounts
for your router. The example listens on `127.0.0.1:9612`; use a management
address reachable by Prometheus if scraping remotely. WAN-facing listeners
are rejected. Grant the exporter account write access to its state directory
and, if enabled, its observation directory; protect these from other users.

Install `kea-helper` at the path specified by the operation table, owned by
root, and allow only the exact required commands in sudoers. The helper accepts
only `statistics` and requests `statistic-get-all` from the fixed Kea DHCPv4
socket; it is not a general Kea command interface. Privileged operations also
include nftables and, since 0.1.1, VyOS conntrack, DHCP, DNS and NTP op-mode
commands. Check the compiled operation table for exact paths and arguments
before provisioning sudoers. Service unit installation, permissions and the
optional OTel deployment are deployment responsibilities, not installed by
the binary.

## Preflight and scrape

Run preflight as the same account and in the same environment as the service:

```bash
vyos-exporter check --config /etc/vyos-exporter/config.toml
vyos-exporter --config /etc/vyos-exporter/config.toml
```

Preflight performs seven read-only checks: configuration, state directory,
sources, observation directory, record encoding, rotation configuration and
listener configuration. It probes source access but does not start collectors,
write observations, acquire the process lock or contact a remote system. Exit
status is zero only when no check fails. It is not an end-to-end scrape or
delivery test.

With the example's loopback listener, from the router:

```bash
curl -fsS http://127.0.0.1:9612/readyz
curl -fsS http://127.0.0.1:9612/metrics
```

Configure Prometheus to scrape `/metrics` at the reachable management address
and port. `/healthz` is liveness; `/readyz` becomes ready after the startup
source probe and becomes unavailable during shutdown; `/` exposes version and
build information. The process locks `state_directory/lock`. Readiness is not
proof that every collector or downstream observation consumer is healthy.

## Collectors and telemetry

Collectors run periodically and expose cached snapshots, rather than running
router commands for each scrape. A source value can be absent before its first
cycle or when unavailable; absence is not a zero. Some series depend on
configuration and available source fields. See the [metric contract](docs/metrics.md)
for types, labels, source operations and absence semantics. Counters below use
their rendered `_total` names; histograms also render bucket, sum and count
series. Labels exclude free-form descriptions and client identity.

| Router subsystem | Prometheus measurements | NDJSON data |
| --- | --- | --- |
| DHCP and neighbors | Pool utilization, lease and neighbor counts | Lease and neighbor snapshots with changes |
| Interfaces and routing | Link state, traffic, errors, default-route presence | WAN address changes |
| Firewall, NAT and conntrack | Per-rule traffic, drops, connection-table pressure | Firewall policy revision changes; no per-connection records |
| Services, Suricata and router configuration | Service state, IDS counters, version and boot time | Service, ruleset and configuration changes |
| DNS, NTP and host resources | DNS cache, clock offset, memory, load and filesystem use | NTP synchronization changes |
| LLDP (opt-in) | Neighbor count | Link topology and neighbor changes |

<details>
<summary>Full metric catalog by collector</summary>

**DHCP:** `vyos_dhcp_pool_addresses`, `vyos_dhcp_pool_utilization_ratio`,
`vyos_dhcp_leases`, `vyos_dhcp_packets_total`, `vyos_dhcp_receive_drops_total`,
`vyos_dhcp_parse_failures_total`, `vyos_dhcp_allocation_failures_total`,
`vyos_dhcp_reservation_conflicts_total`, `vyos_dhcp_declined_addresses`,
`vyos_dhcp_lease_reuses_total`, `vyos_dhcp_leases_reclaimed_total`,
`vyos_dhcp_identity_coverage_ratio`, `vyos_dhcp_leases_with_hostname`,
`vyos_dhcp_leases_without_hostname`, `vyos_dhcp_leases_with_valid_mac`.

**Neighbors:** `vyos_neighbor_entries`.

**Firewall:** `vyos_firewall_rule_packets_total`, `vyos_firewall_rule_bytes_total`, `vyos_firewall_drops_total`.

**NAT:** `vyos_nat_rule_packets_total`, `vyos_nat_rule_bytes_total`.

**Conntrack:** `vyos_conntrack_entries`, `vyos_conntrack_limit`, `vyos_conntrack_utilization_ratio`, `vyos_conntrack_insert_failed_total`, `vyos_conntrack_found_total`, `vyos_conntrack_drops_total`, `vyos_conntrack_errors_total`.

**Connectivity:** `vyos_interface_up`, `vyos_interface_admin_up`, `vyos_interface_carrier_changes_total`, `vyos_interface_packets_total`, `vyos_interface_bytes_total`, `vyos_interface_errors_total`, `vyos_interface_drops_total`, `vyos_default_route_present`, `vyos_route_entries`, `vyos_kernel_network_events_total`.

**Services:** `vyos_service_up`, `vyos_service_failed`, `vyos_service_restarts_total`, `vyos_service_active_enter_monotonic_seconds`, `vyos_service_expected`.

**Suricata:** `vyos_suricata_capture_packets_total`, `vyos_suricata_capture_drops_total`, `vyos_suricata_decoder_packets_total`, `vyos_suricata_decoder_invalid_total`, `vyos_suricata_uptime_seconds`, `vyos_suricata_rules_loaded`, `vyos_suricata_rules_failed`, `vyos_suricata_alerts_total`, `vyos_suricata_alert_queue_overflow_total`, `vyos_suricata_alerts_suppressed_total`, `vyos_suricata_flow_memuse_bytes`, `vyos_suricata_flow_memcap_events_total`, `vyos_suricata_emergency_mode_entered_total`, `vyos_suricata_eve_last_write_timestamp_seconds`, `vyos_suricata_rule_update_timestamp_seconds`, `vyos_suricata_iface_packets_total`, `vyos_suricata_iface_drops_total`, `vyos_suricata_iface_invalid_checksums_total`.

**Router info:** `vyos_system_info`, `vyos_system_boot_time_seconds`, `vyos_config_revision_info`.

**DNS:** `vyos_dns_cache_entries`, `vyos_dns_cache_limit`, `vyos_dns_cache_bytes`, `vyos_dns_queries_total`.

**NTP** (collector `time`): `vyos_ntp_synchronized`, `vyos_ntp_stratum`, `vyos_ntp_system_offset_seconds`, `vyos_ntp_last_offset_seconds`, `vyos_ntp_rms_offset_seconds`, `vyos_ntp_root_delay_seconds`, `vyos_ntp_root_dispersion_seconds`, `vyos_ntp_frequency_error_ppm`, `vyos_ntp_skew_ppm`, `vyos_ntp_source_reachable`, `vyos_ntp_source_last_rx_seconds`.

**System:** `vyos_memory_bytes`, `vyos_load_average`, `vyos_uptime_seconds`, `vyos_filesystem_bytes`.

**LLDP** (disabled by default): `vyos_lldp_neighbors`.

**Exporter runtime and delivery:** `vyos_exporter_build_info`, `vyos_exporter_collector_runs_total`, `vyos_exporter_collector_duration_seconds`, `vyos_exporter_collector_last_success_timestamp_seconds`, `vyos_exporter_collector_consecutive_failures`, `vyos_exporter_observation_rotations_total`, `vyos_exporter_observation_records_written_total`, `vyos_exporter_observations_total`, `vyos_exporter_observation_write_failures_total`, `vyos_exporter_observation_sealed_files`, `vyos_exporter_observation_sealed_bytes`, `vyos_exporter_observation_staging_files`, `vyos_exporter_observation_oldest_sealed_age_seconds`, `vyos_exporter_observation_last_write_timestamp_seconds`, `vyos_exporter_observation_last_seal_timestamp_seconds`, `vyos_exporter_observation_emergency_deletions_total`, `vyos_exporter_observation_data_loss_records_total`, `vyos_exporter_observation_file_bytes`, `vyos_exporter_observation_staging_quarantined_total`, `vyos_exporter_state_store_failures_total`.

</details>

## Observations

Set `observations.enabled = false` for metrics only. When enabled, the exporter
writes immutable sealed NDJSON files locally; it does not ship them itself.
Provision an independent filelog receiver with access to the owner-only files,
a persistent cursor and an appropriate deletion/retry policy. The
[OTel contract](docs/otel-contract.md) gives an Aether-owned reference pipeline;
the [ClickHouse reference](docs/clickhouse.md) covers ingestion and replay.
The files may contain IP and MAC addresses, hostnames, interface and topology
information: restrict file access, transport, retention and downstream access.

Observation kinds are `lease`, `neighbor`, `topology`, `address_change`, and
`event`; each sealed file ends with a `snapshot_complete` control record.
The [schema](docs/observations.md) describes identifiers, fields, complete,
partial and failed snapshots. Transitions are derived against a prior complete
baseline; partial snapshots do not advance it. Staging files are quarantined
after a crash. Emergency size/age bounds can delete old sealed files and emit
an `observation_delivery_gap` event, so monitor delivery and storage rather
than assuming lossless transport.

<details>
<summary>Events by source</summary>

- DHCP (`vyos_dhcp`): `dhcp_lease_started`, `dhcp_lease_renewed`, `dhcp_lease_released`, `dhcp_lease_expired`, `dhcp_lease_disappeared`.
- Neighbors (`vyos_neighbor`): `device_neighbor_appeared`, `device_neighbor_changed`, `device_neighbor_disappeared`.
- Firewall (`vyos_firewall`): `firewall_policy_revision_changed`.
- Connectivity (`vyos_connectivity`): `wan_address_changed`.
- Services (`vyos_service`): `service_state_changed`.
- Suricata (`vyos_suricata`): `suricata_ruleset_reloaded`.
- Router info (`vyos_router`): `router_configuration_revision_changed`.
- NTP (`vyos_ntp`): `ntp_sync_changed`.
- LLDP (`vyos_lldp`): `lldp_neighbor_appeared`, `lldp_neighbor_changed`, `lldp_neighbor_disappeared`.
- Runtime (`vyos_exporter`): `telemetry_blind_spot_started`, `telemetry_blind_spot_resolved`, `observation_delivery_gap`. Blind-spot transitions use a three-consecutive-failure threshold.

NAT, conntrack, DNS and system collectors emit metrics, not observation records.
See the schema for event subjects and attributes.
</details>

## Compatibility and limits

Parsing was developed against hand-authored fixtures representing documented
VyOS 2025.08 source shapes. The [changelog](CHANGELOG.md) also records fixes
for live NAT and NTP shapes in 0.1.1 and live conntrack and DHCP shapes in
0.1.2. Those targeted fixes are evidence for those parser inputs, not a claim
that every collector, VyOS version, sudoers setup or end-to-end deployment has
been validated on every router. Validate your own source shapes, permissions,
service unit and optional delivery pipeline before relying on alerts; sanitize
captures before sharing. No unsaved-configuration metric is provided.

## Development

```bash
nix develop
cargo build --release
# Alternatively, build the Nix package:
nix build .#packages.x86_64-linux.default
```

The Nix package check retains a 30-day CI artifact; router releases use the
separate static artifacts described above. For fixture-only development, build
with `--features fixtures` and set `VYOS_EXPORTER_FIXTURES_DIR`; release
artifacts do not enable this feature. Fixtures are under `tests/fixtures/`.
See the [changelog](CHANGELOG.md), [metric contract](docs/metrics.md),
[observation schema](docs/observations.md), [OTel contract](docs/otel-contract.md)
and [ClickHouse reference](docs/clickhouse.md).

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
