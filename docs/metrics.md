# vyos-exporter metric contract

All metrics are prefixed `vyos_`. Counter names registered WITHOUT `_total`
(the suffix is auto-appended by prometheus-client at render time). Gauges
render verbatim.

## Label policy (REQ §9.4)

- No `instance` label (the `router.instance` config value is an observation
  record field, not a Prometheus label — cardinality safety).
- No `job` label (set by the scrape job, not the exporter).
- No free-form text fields as labels (descriptions, error messages, rule
  comments are NOT labels).
- Bounded label values: states, families, actions, reasons are enumerated
  constants; unknown values map to `"other"`.
- Dynamic labels (interface, pool, service, rule, source_slot, filesystem)
  have cardinality bounded by the router's configuration or interface count.

## Absence semantics

A metric is absent (no series rendered) when:
- The collector has not yet completed its first cycle (no cached snapshot).
- The source field is not present in the parsed data (e.g. a Kea statistic is
  absent from the response).
- The source op is unavailable and the collector's graceful-degradation rules
  suppress it.

A metric is NEVER zero when its source is absent — it is omitted entirely.
This is load-bearing for alerting: `absent(vyos_dhcp_pool_addresses)` alerts
on collector failure, not on an empty pool.

## Self-metrics (always present)

| Name | Type | Labels | Help |
|------|------|--------|------|
| `vyos_exporter_build_info` | gauge | `version` | Build version (value always 1) |
| `vyos_exporter_collector_runs_total` | counter | `collector`, `result` | Collector cycles by result (ok/timeout/error) |
| `vyos_exporter_collector_duration_seconds` | histogram | `collector` | Collector cycle duration |
| `vyos_exporter_collector_last_success_timestamp_seconds` | gauge | `collector` | Last successful cycle timestamp |
| `vyos_exporter_collector_consecutive_failures` | gauge | `collector` | Consecutive failures (blind-spot threshold at 3) |
| `vyos_exporter_observation_rotations_total` | counter | `result` | Sealed file rotations (ok/error) |
| `vyos_exporter_observation_records_written_total` | counter | `kind`, `result` | Observation records written |
| `vyos_exporter_observations_total` | counter | `collector`, `kind`, `result` | Observations emitted |
| `vyos_exporter_observation_write_failures_total` | counter | — | Delivery write failures |
| `vyos_exporter_observation_sealed_files` | gauge | — | Count of sealed files |
| `vyos_exporter_observation_sealed_bytes` | gauge | — | Total sealed file bytes |
| `vyos_exporter_observation_staging_files` | gauge | — | Staging files (should be 0) |
| `vyos_exporter_observation_oldest_sealed_age_seconds` | gauge | — | Age of oldest sealed file |
| `vyos_exporter_observation_last_write_timestamp_seconds` | gauge | — | Last successful write |
| `vyos_exporter_observation_last_seal_timestamp_seconds` | gauge | — | Last successful seal |
| `vyos_exporter_observation_emergency_deletions_total` | counter | — | Emergency-deleted sealed files |
| `vyos_exporter_observation_data_loss_records_total` | counter | — | Records lost to emergency deletion |
| `vyos_exporter_observation_file_bytes` | gauge | — | Bytes in the last sealed file |
| `vyos_exporter_observation_staging_quarantined_total` | counter | — | Staging files quarantined on startup |
| `vyos_exporter_state_store_failures_total` | counter | `collector` | Failures persisting collector baseline state to disk |

## Collector metrics

### DHCP (`vyos_dhcp`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_dhcp_pool_addresses` | gauge | `pool`, `state=total\|active\|available` | dhcp_pools_v4 |
| `vyos_dhcp_pool_utilization_ratio` | gauge | `pool` | derived |
| `vyos_dhcp_leases` | gauge | `pool`, `state=active\|expired\|free\|backup\|other` | dhcp_leases_v4 |
| `vyos_dhcp_packets_total` | counter | `message`, `direction` | kea_stats_v4 |
| `vyos_dhcp_receive_drops_total` | counter | — | kea_stats_v4 |
| `vyos_dhcp_parse_failures_total` | counter | — | kea_stats_v4 |
| `vyos_dhcp_allocation_failures_total` | counter | `reason` | kea_stats_v4 |
| `vyos_dhcp_reservation_conflicts_total` | counter | `pool` | kea_stats_v4 |
| `vyos_dhcp_declined_addresses` | gauge | `pool` | kea_stats_v4 |
| `vyos_dhcp_lease_reuses_total` | counter | — | kea_stats_v4 |
| `vyos_dhcp_leases_reclaimed_total` | counter | — | kea_stats_v4 |
| `vyos_dhcp_identity_coverage_ratio` | gauge | — | derived |
| `vyos_dhcp_leases_with_hostname` | gauge | — | derived |
| `vyos_dhcp_leases_without_hostname` | gauge | — | derived |
| `vyos_dhcp_leases_with_valid_mac` | gauge | — | derived |

### Neighbors (`vyos_neighbor`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_neighbor_entries` | gauge | `interface`, `family`, `state` | ip_neigh |

### Firewall (`vyos_firewall`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_firewall_rule_packets_total` | counter | `family`, `ruleset`, `rule`, `action` | nft_vyos_filter, nft_vyos_filter6 |
| `vyos_firewall_rule_bytes_total` | counter | `family`, `ruleset`, `rule`, `action` | nft_vyos_filter, nft_vyos_filter6 |
| `vyos_firewall_drops_total` | counter | `family` | derived |

### NAT

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_nat_rule_packets_total` | counter | `type`, `rule` | nat_source_stats, nat_dest_stats |
| `vyos_nat_rule_bytes_total` | counter | `type`, `rule` | nat_source_stats, nat_dest_stats |

### Conntrack

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_conntrack_entries` | gauge | — | conntrack_count |
| `vyos_conntrack_limit` | gauge | — | conntrack_max |
| `vyos_conntrack_utilization_ratio` | gauge | — | derived |
| `vyos_conntrack_insert_failed_total` | counter | — | conntrack_stats |
| `vyos_conntrack_found_total` | counter | — | conntrack_stats |
| `vyos_conntrack_drops_total` | counter | `reason` | conntrack_stats |
| `vyos_conntrack_errors_total` | counter | `reason` | conntrack_stats |

### Connectivity (`vyos_connectivity`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_interface_up` | gauge | `interface`, `role` | ip_link |
| `vyos_interface_admin_up` | gauge | `interface`, `role` | ip_link |
| `vyos_interface_carrier_changes_total` | counter | `interface` | ip_link |
| `vyos_interface_packets_total` | counter | `interface`, `direction` | ip_link |
| `vyos_interface_bytes_total` | counter | `interface`, `direction` | ip_link |
| `vyos_interface_errors_total` | counter | `interface`, `direction` | ip_link |
| `vyos_interface_drops_total` | counter | `interface`, `direction` | ip_link |
| `vyos_default_route_present` | gauge | `family`, `table` | ip_route_v4, ip_route_v6 |
| `vyos_route_entries` | gauge | `family`, `source`, `plane` | ip_route_v4, ip_route_v6 |
| `vyos_kernel_network_events_total` | counter | `family`, `event` | proc_net_snmp, proc_net_netstat, proc_net_snmp6, proc_softnet |

### Services (`vyos_service`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_service_up` | gauge | `service` | systemctl_show |
| `vyos_service_failed` | gauge | `service` | systemctl_show |
| `vyos_service_restarts_total` | counter | `service` | systemctl_show |
| `vyos_service_active_enter_monotonic_seconds` | gauge | `service` | systemctl_show |
| `vyos_service_expected` | gauge | `service` | config |

### Suricata (`vyos_suricata`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_suricata_capture_packets_total` | counter | — | suricata_counters |
| `vyos_suricata_capture_drops_total` | counter | — | suricata_counters |
| `vyos_suricata_decoder_packets_total` | counter | — | suricata_counters |
| `vyos_suricata_decoder_invalid_total` | counter | — | suricata_counters |
| `vyos_suricata_uptime_seconds` | gauge | — | suricata_counters |
| `vyos_suricata_rules_loaded` | gauge | — | suricata_ruleset_stats |
| `vyos_suricata_rules_failed` | gauge | — | suricata_ruleset_stats |
| `vyos_suricata_alerts_total` | counter | — | suricata_counters |
| `vyos_suricata_alert_queue_overflow_total` | counter | — | suricata_counters |
| `vyos_suricata_alerts_suppressed_total` | counter | — | suricata_counters |
| `vyos_suricata_flow_memuse_bytes` | gauge | — | suricata_counters |
| `vyos_suricata_flow_memcap_events_total` | counter | — | suricata_counters |
| `vyos_suricata_emergency_mode_entered_total` | counter | — | suricata_counters |
| `vyos_suricata_eve_last_write_timestamp_seconds` | gauge | — | suricata_eve_stat |
| `vyos_suricata_rule_update_timestamp_seconds` | gauge | — | suricata_ruleset_stats |
| `vyos_suricata_iface_packets_total` | counter | `interface` | suricata_iface_stat |
| `vyos_suricata_iface_drops_total` | counter | `interface` | suricata_iface_stat |
| `vyos_suricata_iface_invalid_checksums_total` | counter | `interface` | suricata_iface_stat |

### Router Info (`vyos_router`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_system_info` | gauge | `version`, `release` | vyos_version_json |
| `vyos_system_boot_time_seconds` | gauge | — | proc_uptime |
| `vyos_config_revision_info` | gauge | `revision` | config_boot |

### DNS

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_dns_cache_entries` | gauge | — | dns_forwarding_stats |
| `vyos_dns_cache_limit` | gauge | — | dns_forwarding_stats |
| `vyos_dns_cache_bytes` | gauge | — | dns_forwarding_stats |
| `vyos_dns_queries_total` | counter | `outcome` | dns_forwarding_stats |

### NTP (`vyos_ntp`, collector name `time`)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_ntp_synchronized` | gauge | — | ntp_tracking |
| `vyos_ntp_stratum` | gauge | — | ntp_tracking |
| `vyos_ntp_system_offset_seconds` | gauge | — | ntp_tracking |
| `vyos_ntp_last_offset_seconds` | gauge | — | ntp_tracking |
| `vyos_ntp_rms_offset_seconds` | gauge | — | ntp_tracking |
| `vyos_ntp_root_delay_seconds` | gauge | — | ntp_tracking |
| `vyos_ntp_root_dispersion_seconds` | gauge | — | ntp_tracking |
| `vyos_ntp_frequency_error_ppm` | gauge | — | ntp_tracking |
| `vyos_ntp_skew_ppm` | gauge | — | ntp_tracking |
| `vyos_ntp_source_reachable` | gauge | `source_slot`, `selected` | ntp_sources |
| `vyos_ntp_source_last_rx_seconds` | gauge | `source_slot` | ntp_sources |

### System

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_memory_bytes` | gauge | `state` | proc_meminfo |
| `vyos_load_average` | gauge | `window` | proc_loadavg |
| `vyos_uptime_seconds` | gauge | — | proc_uptime |
| `vyos_filesystem_bytes` | gauge | `filesystem`, `state` | statvfs |

### LLDP (`vyos_lldp`, disabled by default)

| Name | Type | Labels | Source op |
|------|------|--------|-----------|
| `vyos_lldp_neighbors` | gauge | `interface` | lldp_neighbors |

## Intentional omissions

- `vyos_config_unsaved_changes` is omitted in v1 (no validated read-only source;
  REQ §8.9 deferred). If `cli-shell-api sessionChanged` or an op_mode equivalent
  is confirmed usable, add as a new op + gauge in `router_info`.
