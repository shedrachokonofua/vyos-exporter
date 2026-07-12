# vyos-exporter observation schema (v1)

## File format

Each sealed file is NDJSON (one JSON object per line, `\n` delimited) with a
trailing control record. Files are named:

```
<instance>-<unix_millis>-<snapshot_id>-<seq>.ndjson
```

- `instance`: the configured `router.instance` value
- `unix_millis`: the snapshot's `started_at` in milliseconds since epoch
- `snapshot_id`: a ULID identifying the collector cycle
- `seq`: zero-padded sequence number (0001, 0002, ...) when a snapshot is
  split across multiple files at `max_records_per_file`

## Record types

### 1. Observation record

> **Note**: Optional fields with no value (`None`) are **omitted** from the
> NDJSON line, not emitted as `null`. The example below shows all fields for
> documentation purposes; actual records omit absent fields.

```json
{
  "timestamp": "2026-07-10T00:01:23.456Z",
  "schema_version": 1,
  "observation_id": "a1b2c3d4e5f67890a1b2c3d4e5f67890",
  "snapshot_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
  "source_instance": "gateway-1",
  "source_type": "vyos_dhcp",
  "kind": "lease",
  "event": null,
  "ip_address": "192.168.1.100",
  "mac_address": "aa:bb:cc:dd:ee:01",
  "hostname": "laptop-1",
  "interface": null,
  "network_segment": null,
  "pool": "LAN",
  "state": "active",
  "valid_from": "2026-07-10T08:00:00Z",
  "valid_until": "2026-07-10T20:00:00Z",
  "confidence": "authoritative",
  "attributes": {
    "origin": "dynamic",
    "static": false
  }
}
```

### 2. Control record (last line of every file)

```json
{
  "timestamp": "2026-07-10T00:01:23.789Z",
  "schema_version": 1,
  "observation_id": "...",
  "kind": "snapshot_complete",
  "snapshot_id": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
  "source_instance": "gateway-1",
  "source_type": "vyos_dhcp",
  "collector": "dhcp",
  "started_at": "2026-07-10T00:01:00.000Z",
  "completed_at": "2026-07-10T00:01:23.789Z",
  "status": "complete",
  "record_count": 42,
  "error_class": null,
  "source_revision": null
}
```

## Fields

| Field | Type | Observation | Control | Notes |
|-------|------|-------------|---------|-------|
| `timestamp` | RFC3339 millis | when observed | when sealed | |
| `schema_version` | u32 | 1 | 1 | Bump = breaking change |
| `observation_id` | 32-hex | deterministic | deterministic | See id derivation below |
| `kind` | string | lease/neighbor/topology/address_change/event | snapshot_complete | |
| `event` | string? | event name | null | Only for kind=event |
| `snapshot_id` | string | ULID | ULID | Same for all records in a snapshot |
| `source_instance` | string | config | config | `router.instance` |
| `source_type` | string | vyos_* | vyos_* | Collector source type |
| `collector` | string | — | collector name | Control only |
| `ip_address` | string? | ✓ | — | |
| `mac_address` | string? | ✓ | — | Normalized lowercase |
| `hostname` | string? | ✓ | — | Sanitized (control chars stripped, ≤253) |
| `interface` | string? | ✓ | — | |
| `network_segment` | string? | ✓ | — | Reserved for future use |
| `pool` | string? | ✓ | — | |
| `state` | string? | ✓ | — | Bounded per collector |
| `valid_from` | RFC3339 | ✓ | — | When the observation became true |
| `valid_until` | RFC3339? | ✓ | — | When it stopped being true (null = still true) |
| `confidence` | string | ✓ | — | authoritative > strong > supporting > weak |
| `attributes` | object | ✓ | — | Source-specific bounded fields |
| `record_count` | u32 | — | ✓ | Records in this snapshot (excluding control) |
| `status` | string | — | complete/failed/partial | |
| `error_class` | string? | — | timeout/permission/source_unavailable/parse/command_failed/version_unsupported/io/internal | |
| `source_revision` | string? | — | reserved | Currently null |

## Observation ID derivation

```
observation_id = hex(sha256(
  "1\0" + source_instance + "\0" + source_type + "\0" + kind + "\0" +
  snapshot_id + "\0" + identity_key + "\0" + content_key
))[..32]
```

- `identity_key`: the record's stable identity (e.g. `ip|mac` for leases,
  `interface|ip` for neighbors, `interface|chassis_id|port_id` for LLDP)
- `content_key`: the record's mutable content (e.g. expiry timestamp, MAC
  address, port description)

The `observation_id` is deterministic: the same inputs always produce the same
ID. This enables downstream idempotency — replaying a sealed file (e.g. after
a crash) does not create duplicates because the consumer deduplicates by
`observation_id`.

## Sealing and immutability

1. Records are written to a staging file (`<name>.tmp`).
2. The staging file is fsync'd.
3. The staging file is atomically renamed to the sealed name (`<name>.ndjson`).
4. The directory is fsync'd (durability of the rename).

A sealed file is never modified. Staging files left by a crash are quarantined
to `quarantine/` on the next startup.

## Emergency bounds

When `emergency_max_bytes` or `emergency_max_age` is exceeded, the oldest sealed
file is deleted. A gap event record (`kind=event`, `event=observation_delivery_gap`)
is prepended to the next sealed file, carrying `deleted_files` and `lost_records`
attributes. The `vyos_exporter_observation_emergency_deletions_total` and
`vyos_exporter_observation_data_loss_records_total` counters are incremented.

## Snapshot semantics (REQ §10.5)

- A snapshot is the set of observations produced by one collector in one cycle.
- `status=complete`: all source ops succeeded (or graceful-degradation rules
  allowed a complete result). Observations and transition events are derived.
- `status=partial`: one or more source ops failed but partial data was parsed.
  Observations for the parsed data are emitted; transition derivation and state
  persistence are suppressed.
- `status=failed`: no usable data was parsed. Only the control record is
  written (with `error_class` set). No observation records.

## Event vocabulary

| Event | Source type | Subject (identity_key) | Attributes |
|-------|------------|------------------------|------------|
| `dhcp_lease_started` | vyos_dhcp | ip\|mac | prev_snapshot_id, prior_expiry?, new_expiry? |
| `dhcp_lease_renewed` | vyos_dhcp | ip\|mac | prev_snapshot_id, prior_expiry, new_expiry |
| `dhcp_lease_released` | vyos_dhcp | ip\|mac | prev_snapshot_id, prior_expiry |
| `dhcp_lease_expired` | vyos_dhcp | ip\|mac | prev_snapshot_id, prior_expiry |
| `dhcp_lease_disappeared` | vyos_dhcp | ip\|mac | prev_snapshot_id, prior_expiry |
| `device_neighbor_appeared` | vyos_neighbor | interface\|ip | new_mac |
| `device_neighbor_changed` | vyos_neighbor | interface\|ip | prior_mac, new_mac |
| `device_neighbor_disappeared` | vyos_neighbor | interface\|ip | prior_mac |
| `service_state_changed` | vyos_service | service | prior_state, new_state |
| `firewall_policy_revision_changed` | vyos_firewall | family | prior_revision, new_revision |
| `suricata_ruleset_reloaded` | vyos_suricata | (empty) | prior_rules_loaded, new_rules_loaded |
| `router_configuration_revision_changed` | vyos_router | (empty) | prior_revision, new_revision |
| `ntp_sync_changed` | vyos_ntp | (empty) | prior_synchronized, new_synchronized, stratum? |
| `wan_address_changed` | vyos_connectivity | interface\|family | family, prior_address, new_address |
| `lldp_neighbor_appeared` | vyos_lldp | interface\|chassis_id\|port_id | — |
| `lldp_neighbor_changed` | vyos_lldp | interface\|chassis_id\|port_id | — |
| `lldp_neighbor_disappeared` | vyos_lldp | interface\|chassis_id\|port_id | — |
| `telemetry_blind_spot_started` | vyos_exporter | collector | collector, error_class, failures |
| `telemetry_blind_spot_resolved` | vyos_exporter | collector | — |
| `observation_delivery_gap` | vyos_exporter | (empty) | deleted_files, lost_records, from?, to? |