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

The example enables observations and every collector except LLDP. Adjust each
`[collectors.NAME]` `enabled`, `interval` and optional `timeout`; a zero or
omitted timeout defaults to the interval, capped at 30 seconds. Set
`collectors.connectivity.wan_interfaces`, expected `collectors.services.services`
and `optional_services`, `collectors.suricata.interface`, and
`collectors.system.persistent_filesystems` for the router. Only listed mounts
are queried. `router.max_concurrent_operations` accepts 1 through 8; instance
identifiers use ASCII alphanumerics, underscores, hyphens and dots. Observation
suffixes must not be suffixes of each other. Tune `max_records_per_file`,
`max_open_duration`, `emergency_max_bytes` (at least 1 MiB) and
`emergency_max_age` for storage and delivery latency.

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
cycle or when unavailable; absence is not zero. Some series depend on
configuration and available source fields. The tables give rendered names,
types and labels. Counters use their rendered `_total` names; histograms also
render bucket, sum and count series. A missing source field or unavailable
operation can suppress only the affected series. Disabled collectors and LLDP
when not enabled do not expose their series. `router.instance` is an observation
field, not a Prometheus label; set `job` and `instance` in scrape configuration.
Labels exclude free-form descriptions and client identity.

| Collector | Measurement | Metric families |
|---|---|---|
| DHCP | Pools and leases | `vyos_dhcp_pool_addresses`, `vyos_dhcp_pool_utilization_ratio`, `vyos_dhcp_leases`, `vyos_dhcp_declined_addresses`, `vyos_dhcp_lease_reuses_total`, `vyos_dhcp_leases_reclaimed_total` |
| DHCP | Traffic and allocation errors | `vyos_dhcp_packets_total`, `vyos_dhcp_receive_drops_total`, `vyos_dhcp_parse_failures_total`, `vyos_dhcp_allocation_failures_total`, `vyos_dhcp_reservation_conflicts_total` |
| DHCP | Lease identity coverage | `vyos_dhcp_identity_coverage_ratio`, `vyos_dhcp_leases_with_hostname`, `vyos_dhcp_leases_without_hostname`, `vyos_dhcp_leases_with_valid_mac` |
| Neighbors | Neighbor table size | `vyos_neighbor_entries` |
| Firewall | Rules and drops | `vyos_firewall_rule_packets_total`, `vyos_firewall_rule_bytes_total`, `vyos_firewall_drops_total` |
| NAT | Rule traffic | `vyos_nat_rule_packets_total`, `vyos_nat_rule_bytes_total` |
| Conntrack | Capacity and failures | `vyos_conntrack_entries`, `vyos_conntrack_limit`, `vyos_conntrack_utilization_ratio`, `vyos_conntrack_insert_failed_total`, `vyos_conntrack_found_total`, `vyos_conntrack_drops_total`, `vyos_conntrack_errors_total` |
| Connectivity | Interface state and traffic | `vyos_interface_up`, `vyos_interface_admin_up`, `vyos_interface_carrier_changes_total`, `vyos_interface_packets_total`, `vyos_interface_bytes_total`, `vyos_interface_errors_total`, `vyos_interface_drops_total` |
| Connectivity | Routes and kernel events | `vyos_default_route_present`, `vyos_route_entries`, `vyos_kernel_network_events_total` |
| Services | State and restarts | `vyos_service_up`, `vyos_service_failed`, `vyos_service_restarts_total`, `vyos_service_active_enter_monotonic_seconds`, `vyos_service_expected` |
| Suricata | Capture, decoding and uptime | `vyos_suricata_capture_packets_total`, `vyos_suricata_capture_drops_total`, `vyos_suricata_decoder_packets_total`, `vyos_suricata_decoder_invalid_total`, `vyos_suricata_uptime_seconds`, `vyos_suricata_iface_packets_total`, `vyos_suricata_iface_drops_total`, `vyos_suricata_iface_invalid_checksums_total` |
| Suricata | Rules, alerts and EVE output | `vyos_suricata_rules_loaded`, `vyos_suricata_rules_failed`, `vyos_suricata_alerts_total`, `vyos_suricata_alert_queue_overflow_total`, `vyos_suricata_alerts_suppressed_total`, `vyos_suricata_eve_last_write_timestamp_seconds`, `vyos_suricata_rule_update_timestamp_seconds` |
| Suricata | Flow memory | `vyos_suricata_flow_memuse_bytes`, `vyos_suricata_flow_memcap_events_total`, `vyos_suricata_emergency_mode_entered_total` |
| Router info | Version, boot and configuration | `vyos_system_info`, `vyos_system_boot_time_seconds`, `vyos_config_revision_info` |
| DNS | Cache and queries | `vyos_dns_cache_entries`, `vyos_dns_cache_limit`, `vyos_dns_cache_bytes`, `vyos_dns_queries_total` |
| Time (NTP) | Clock synchronization | `vyos_ntp_synchronized`, `vyos_ntp_stratum`, `vyos_ntp_system_offset_seconds`, `vyos_ntp_last_offset_seconds`, `vyos_ntp_rms_offset_seconds`, `vyos_ntp_root_delay_seconds`, `vyos_ntp_root_dispersion_seconds`, `vyos_ntp_frequency_error_ppm`, `vyos_ntp_skew_ppm`, `vyos_ntp_source_reachable`, `vyos_ntp_source_last_rx_seconds` |
| System | Memory, load and filesystems | `vyos_memory_bytes`, `vyos_load_average`, `vyos_uptime_seconds`, `vyos_filesystem_bytes` |
| LLDP (opt-in) | Neighbor count | `vyos_lldp_neighbors` |
| Exporter | Collection and state persistence | `vyos_exporter_build_info`, `vyos_exporter_collector_runs_total`, `vyos_exporter_collector_duration_seconds`, `vyos_exporter_collector_last_success_timestamp_seconds`, `vyos_exporter_collector_consecutive_failures`, `vyos_exporter_state_store_failures_total` |
| Observation writer | Writes and rotation | `vyos_exporter_observations_total`, `vyos_exporter_observation_records_written_total`, `vyos_exporter_observation_rotations_total`, `vyos_exporter_observation_write_failures_total`, `vyos_exporter_observation_file_bytes`, `vyos_exporter_observation_last_write_timestamp_seconds`, `vyos_exporter_observation_last_seal_timestamp_seconds` |
| Observation writer | Backlog and loss | `vyos_exporter_observation_sealed_files`, `vyos_exporter_observation_sealed_bytes`, `vyos_exporter_observation_staging_files`, `vyos_exporter_observation_oldest_sealed_age_seconds`, `vyos_exporter_observation_emergency_deletions_total`, `vyos_exporter_observation_data_loss_records_total`, `vyos_exporter_observation_staging_quarantined_total` |

### Metric types and labels

Names below have the `vyos_` prefix. Names in each row share type and label keys;
`-` means no labels. An absent source field is not zero; ratios also require
their inputs, and an empty entity set can have no entity series. Dynamic labels
such as interface, pool, service, rule, source slot and filesystem scale with
router configuration.

| Group | Metric families | Type | Labels |
|---|---|---|---|
| DHCP | `dhcp_pool_addresses` | gauge | `pool`, `state` (`total`, `active`, `available`) |
| DHCP | `dhcp_pool_utilization_ratio`, `dhcp_declined_addresses` | gauge | `pool` |
| DHCP | `dhcp_leases` | gauge | `pool`, `state` (`active`, `expired`, `free`, `backup`, `other`) |
| DHCP | `dhcp_packets_total` | counter | `message`, `direction` |
| DHCP | `dhcp_receive_drops_total`, `dhcp_parse_failures_total`, `dhcp_lease_reuses_total`, `dhcp_leases_reclaimed_total` | counter | - |
| DHCP | `dhcp_allocation_failures_total` | counter | `reason` |
| DHCP | `dhcp_reservation_conflicts_total` | counter | `pool` |
| DHCP | `dhcp_identity_coverage_ratio`, `dhcp_leases_with_hostname`, `dhcp_leases_without_hostname`, `dhcp_leases_with_valid_mac` | gauge | - |
| Neighbors | `neighbor_entries` | gauge | `interface`, `family`, `state` |
| Firewall | `firewall_rule_packets_total`, `firewall_rule_bytes_total` | counter | `family`, `ruleset`, `rule`, `action` |
| Firewall | `firewall_drops_total` | counter | `family` |
| NAT | `nat_rule_packets_total`, `nat_rule_bytes_total` | counter | `type`, `rule` |
| Conntrack | `conntrack_entries`, `conntrack_limit`, `conntrack_utilization_ratio` | gauge | - |
| Conntrack | `conntrack_insert_failed_total`, `conntrack_found_total` | counter | - |
| Conntrack | `conntrack_drops_total`, `conntrack_errors_total` | counter | `reason` |
| Connectivity | `interface_up`, `interface_admin_up` | gauge | `interface`, `role` |
| Connectivity | `interface_carrier_changes_total` | counter | `interface` |
| Connectivity | `interface_packets_total`, `interface_bytes_total`, `interface_errors_total`, `interface_drops_total` | counter | `interface`, `direction` |
| Connectivity | `default_route_present` | gauge | `family`, `table` |
| Connectivity | `route_entries` | gauge | `family`, `source`, `plane` |
| Connectivity | `kernel_network_events_total` | counter | `family`, `event` |
| Services | `service_up`, `service_failed`, `service_active_enter_monotonic_seconds`, `service_expected` | gauge | `service` |
| Services | `service_restarts_total` | counter | `service` |
| Suricata | `suricata_capture_packets_total`, `suricata_capture_drops_total`, `suricata_decoder_packets_total`, `suricata_decoder_invalid_total`, `suricata_alerts_total`, `suricata_alert_queue_overflow_total`, `suricata_alerts_suppressed_total`, `suricata_flow_memcap_events_total`, `suricata_emergency_mode_entered_total` | counter | - |
| Suricata | `suricata_uptime_seconds`, `suricata_rules_loaded`, `suricata_rules_failed`, `suricata_flow_memuse_bytes`, `suricata_eve_last_write_timestamp_seconds`, `suricata_rule_update_timestamp_seconds` | gauge | - |
| Suricata | `suricata_iface_packets_total`, `suricata_iface_drops_total`, `suricata_iface_invalid_checksums_total` | counter | `interface` |
| Router | `system_info` | gauge | `version`, `release` |
| Router | `system_boot_time_seconds` | gauge | - |
| Router | `config_revision_info` | gauge | `revision` |
| DNS | `dns_cache_entries`, `dns_cache_limit`, `dns_cache_bytes` | gauge | - |
| DNS | `dns_queries_total` | counter | `outcome` |
| NTP | `ntp_synchronized`, `ntp_stratum`, `ntp_system_offset_seconds`, `ntp_last_offset_seconds`, `ntp_rms_offset_seconds`, `ntp_root_delay_seconds`, `ntp_root_dispersion_seconds`, `ntp_frequency_error_ppm`, `ntp_skew_ppm` | gauge | - |
| NTP | `ntp_source_reachable` | gauge | `source_slot`, `selected` |
| NTP | `ntp_source_last_rx_seconds` | gauge | `source_slot` |
| System | `memory_bytes` | gauge | `state` |
| System | `load_average` | gauge | `window` |
| System | `uptime_seconds` | gauge | - |
| System | `filesystem_bytes` | gauge | `filesystem`, `state` |
| LLDP | `lldp_neighbors` | gauge | `interface` |
| Exporter | `exporter_build_info` | gauge | `version` |
| Exporter | `exporter_collector_runs_total` | counter | `collector`, `result` (`ok`, `timeout`, `error`) |
| Exporter | `exporter_collector_duration_seconds` | histogram | `collector` |
| Exporter | `exporter_collector_last_success_timestamp_seconds`, `exporter_collector_consecutive_failures` | gauge | `collector` |
| Exporter | `exporter_state_store_failures_total` | counter | `collector` |
| Observation writer | `exporter_observations_total` | counter | `collector`, `kind`, `result` |
| Observation writer | `exporter_observation_records_written_total` | counter | `kind`, `result` |
| Observation writer | `exporter_observation_rotations_total` | counter | `result` |
| Observation writer | `exporter_observation_write_failures_total`, `exporter_observation_emergency_deletions_total`, `exporter_observation_data_loss_records_total`, `exporter_observation_staging_quarantined_total` | counter | - |
| Observation writer | `exporter_observation_file_bytes`, `exporter_observation_last_write_timestamp_seconds`, `exporter_observation_last_seal_timestamp_seconds`, `exporter_observation_sealed_files`, `exporter_observation_sealed_bytes`, `exporter_observation_staging_files`, `exporter_observation_oldest_sealed_age_seconds` | gauge | - |

DHCP pool, lease and Kea statistics use separate operations; a missing Kea
statistic suppresses its series. Firewall IPv4 and IPv6 and NAT source and
destination inputs can be available independently. Conntrack utilization needs
both count and limit. Interface and route series depend on their respective
inputs; service series depend on configured units and systemd data. Suricata
counters, interface stats, ruleset stats and EVE timestamps have separate
sources. DNS and NTP fields can be absent independently. Filesystem series
cover configured mounts only; LLDP requires opt-in and a usable source. Exporter
self-metric label combinations appear as recorded, not necessarily at startup.

## Observations

Set `observations.enabled = false` for metrics only. When enabled, the exporter
writes immutable sealed NDJSON files locally; it does not ship them itself.
Provision an independent filelog receiver with access to the owner-only files,
a persistent cursor and an appropriate deletion/retry policy. These files may
contain IP and MAC addresses, hostnames, interface and topology information:
restrict file access, transport, retention and downstream access.

### Shipping sealed files

This starting configuration requires an OpenTelemetry Collector Contrib build
with `filelog`, `file_storage` and `otlphttp`. Replace the OTLP endpoint and
configure TLS and authentication for your receiver. Provision the cursor
directory writable by the Collector. The Collector must read and delete the
owner-only files and traverse their directories; provide a secure access
arrangement if it runs as a different account. The pattern matches sealed files,
not staging files or quarantine.

```yaml
extensions:
  file_storage/vyos:
    directory: /var/lib/vyos-exporter/otel-storage
receivers:
  filelog/vyos:
    include: [/var/lib/vyos-exporter/observations/*.ndjson]
    storage: file_storage/vyos
    start_at: beginning
    delete_after_read: true
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
    max_log_size: 1MiB
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
        timestamp:
          parse_from: attributes.timestamp
          layout: '%Y-%m-%dT%H:%M:%S.%LZ'
      - type: add
        field: attributes["log.source"]
        value: vyos_observations
exporters:
  otlphttp/observations:
    endpoint: http://otel-collector.example:4318
    sending_queue:
      enabled: true
      storage: file_storage/vyos
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
service:
  extensions: [file_storage/vyos]
  pipelines:
    logs/vyos:
      receivers: [filelog/vyos]
      exporters: [otlphttp/observations]
```

Start the Collector with `--config=/path/to/collector.yaml` and
`--feature-gates=+filelog.allowFileDeletion`. Match the include pattern to the
configured observation directory and sealed suffix. JSON fields become log
attributes and the record timestamp becomes the OTel log timestamp. The
exporter caps encoded records at 256 KiB including newline; 1 MiB gives filelog
headroom. Cursor and queue storage protect restart recovery, but queue acceptance
is not proof of durable ingestion by the final backend. Verify downstream
records and test failure/restart behavior for your Collector and backend. Monitor
queue and sealed-file backlog. Deletion is irreversible; retain a separate
archive if replay beyond the queue is needed. Replays can duplicate records;
deduplicate by `observation_id`.

Sealed filenames are `<instance>-<unix_millis>-<snapshot_id>-<seq>.ndjson`,
where the timestamp is the cycle start and the zero-padded sequence starts at
0001. Staging files are fsynced, atomically renamed, and the directory fsynced.

### Record schema

Each line is a schema-v1 JSON object. Fields shared by ordinary observations
and the terminal `snapshot_complete` control record are always present:

| Field | JSON type | Meaning |
|---|---|---|
| `timestamp` | string | UTC RFC3339 milliseconds; observation time or control completion time |
| `schema_version` | integer | `1` |
| `observation_id` | string | Deterministic 32-character lowercase hex ID; use to deduplicate replays |
| `snapshot_id` | string | ULID for the collector cycle |
| `source_instance` | string | Configured `router.instance` |
| `source_type` | string | Source vocabulary below |
| `kind` | string | `lease`, `neighbor`, `topology`, `address_change`, `event`, or control `snapshot_complete` |

Ordinary records additionally contain these fields; absent optional values are
omitted, not serialized as `null`:

| Field | JSON type | Presence and meaning |
|---|---|---|
| `event` | string | Optional; event name for `kind=event` |
| `ip_address`, `mac_address`, `hostname`, `interface` | string | Optional identity or interface; MAC is lowercase colon-separated |
| `network_segment`, `pool`, `state` | string | Optional source-specific context |
| `valid_from` | string | Always present; UTC RFC3339 milliseconds |
| `valid_until` | string | Optional; UTC RFC3339 milliseconds |
| `confidence` | string | Always present; `authoritative`, `strong`, `supporting`, or `weak` |
| `attributes` | object | Always present; source-specific details |

The last line of the final sealed file for a snapshot is a control record;
earlier files in a split snapshot have no control record. It has the shared
fields above and the following fields, but not the ordinary-only fields:

| Field | JSON type | Presence and meaning |
|---|---|---|
| `collector` | string | Always present; collector name |
| `started_at`, `completed_at` | string | Always present; UTC RFC3339 milliseconds |
| `status` | string | Always present; `complete`, `partial`, or `failed` |
| `record_count` | integer | Always present; ordinary records across the snapshot, excluding control |
| `error_class` | string or null | Always present; bounded error class or explicit `null` |
| `source_revision` | null | Always present; reserved, currently explicit `null` |

`complete` means all source operations succeeded or allowed graceful
degradation; transitions are derived against the previous complete baseline.
`partial` emits usable parsed observations but neither derives transitions nor
advances the baseline. `failed` emits only the control record, with an error
class. Error classes are `timeout`, `permission`, `source_unavailable`, `parse`,
`command_failed`, `version_unsupported`, `io`, and `internal`. Staging files
are quarantined after a crash. Emergency size/age bounds can delete old sealed
files and emit an `observation_delivery_gap` event, so monitor delivery and
storage rather than assuming lossless transport.

The ID is the first 32 lowercase hex characters of SHA-256 over NUL-separated
`1`, `source_instance`, `source_type`, `kind`, `snapshot_id`, identity key and
content key. A replay preserves IDs; a new snapshot generally does not. Hostnames
have control characters stripped and are limited to 253 characters.

| Ordinary kind | Identity and attributes |
|---|---|
| `lease` (`vyos_dhcp`) | IP and MAC identify a lease; `pool`, `state`, optional `hostname` and expiry are top-level; attributes `origin` and `static` describe it. |
| `neighbor` (`vyos_neighbor`) | `interface` and `ip_address` identify it; `mac_address` is optional, `state` is top-level, attributes are empty. |
| `topology` (`vyos_lldp`) | `interface` plus attributes `chassis_id` and `port_id` identify it; attributes also include `system_name`, `chassis_id_type`, `port_id_type`, and optional `mgmt_address`. |
| `address_change` (`vyos_connectivity`) | `interface` and family identify the WAN address; attributes include `family` and `address`. |

### Events

| Event source | Event names |
|---|---|
| `vyos_dhcp` | `dhcp_lease_started`, `dhcp_lease_renewed`, `dhcp_lease_released`, `dhcp_lease_expired`, `dhcp_lease_disappeared` |
| `vyos_neighbor` | `device_neighbor_appeared`, `device_neighbor_changed`, `device_neighbor_disappeared` |
| `vyos_firewall` | `firewall_policy_revision_changed` |
| `vyos_connectivity` | `wan_address_changed` |
| `vyos_service` | `service_state_changed` |
| `vyos_suricata` | `suricata_ruleset_reloaded` |
| `vyos_router` | `router_configuration_revision_changed` |
| `vyos_ntp` | `ntp_sync_changed` |
| `vyos_lldp` | `lldp_neighbor_appeared`, `lldp_neighbor_changed`, `lldp_neighbor_disappeared` |
| `vyos_exporter` | `telemetry_blind_spot_started`, `telemetry_blind_spot_resolved`, `observation_delivery_gap` |

The following lists event attributes and subject mapping. A question mark means
the attribute is omitted if unavailable. Expiry attributes are Unix seconds.

| Event | Subject and `attributes` |
|---|---|
| `dhcp_lease_started`, `dhcp_lease_renewed`, `dhcp_lease_released`, `dhcp_lease_expired`, `dhcp_lease_disappeared` | Top-level `ip_address`, `mac_address`; `prev_snapshot_id`, `prior_expiry?`, `new_expiry?` |
| `device_neighbor_appeared`, `device_neighbor_changed`, `device_neighbor_disappeared` | Top-level `interface`, `ip_address`; `prior_mac?`, `new_mac?` |
| `firewall_policy_revision_changed` | Family in top-level `state`; `prior_revision`, `new_revision` |
| `wan_address_changed` | Top-level `interface`, `ip_address`; `family`, `prior_address`, `new_address` |
| `service_state_changed` | Service is used internally for identity but not serialized; top-level `state` is the new state; `prior_state`, `new_state` |
| `suricata_ruleset_reloaded` | No subject fields; `prior_rules_loaded`, `new_rules_loaded` |
| `router_configuration_revision_changed` | No subject fields; `prior_revision`, `new_revision` |
| `ntp_sync_changed` | No subject fields; `prior_synchronized`, `new_synchronized`, `stratum?` |
| `lldp_neighbor_appeared`, `lldp_neighbor_changed`, `lldp_neighbor_disappeared` | Top-level `interface`; chassis and port participate in the ID but are not serialized on events; attributes empty. |
| `telemetry_blind_spot_started`, `telemetry_blind_spot_resolved` | `collector`, `error_class`, `failures`; resolved uses `none` and 0. |
| `observation_delivery_gap` | `deleted_files`, `lost_records`, `from?`, `to?` |

Blind-spot transitions use a three-consecutive-failure threshold.

NAT, conntrack, DNS and system collectors emit metrics, not observation records.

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
