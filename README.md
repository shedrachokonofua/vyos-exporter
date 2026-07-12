# vyos-exporter

A Prometheus exporter and sealed-NDJSON observation pipeline for VyOS routers.

Runs inside the router's dataplane environment (≤128 MiB RSS), scraping local
sources (commands, procfs, Unix sockets) every 15–60 seconds. Metrics are
served via HTTP (`/metrics`); observations are written as sealed NDJSON files
consumed by an OTel filelog receiver.

## Build

```bash
# From source (Nix shell provides rustc, cargo, clippy, rustfmt)
nix develop
cargo build --release

# Or via Nix
nix build .#packages.x86_64-linux.default
```

`nix-package` remains a reproducible Nix package check and retains its output
as a 30-day CI artifact. Router deployment consumes the separate, static
`x86_64-unknown-linux-musl` release artifacts instead:

- main publishes a convenience `latest` Generic Package;
- an annotated `vX.Y.Z` tag publishes immutable GitLab Generic Package files
  (`vyos-exporter-linux-amd64`, `kea-helper-linux-amd64`, and `SHA256SUMS`) and
  creates a GitLab Release;
- Aether pins the release version and SHA-256 values. It never consumes
  `latest` or an expiring CI artifact.

## Run

```bash
vyos-exporter --config /etc/vyos-exporter/config.toml
```

The exporter binds the configured HTTP listener, acquires a process lock on
`state_directory/lock`, probes one source op, then spawns all enabled
collectors. `/readyz` flips to 200 after the probe; `/healthz` is always 200.

## Check (preflight)

```bash
vyos-exporter check --config /etc/vyos-exporter/config.toml
```

Runs 7 read-only checks (config, state-directory, sources, observation-
directory, record-encoding, rotation-config, listener-config). Does NOT start
collectors, write observations, acquire the lock, or contact anything remote.
Exit 0 iff no FAIL.

## Endpoints

| Path | Description |
|------|-------------|
| `/metrics` | OpenMetrics text (all `vyos_*` families) |
| `/healthz` | Liveness (always 200) |
| `/readyz` | Readiness (200 after startup probe, 503 during shutdown) |
| `/` | Version + build info |

## Configuration

See [`examples/vyos-exporter.toml`](examples/vyos-exporter.toml) for a complete
annotated config.

## Documentation

- [Metric contract](docs/metrics.md) — every `vyos_*` name, type, labels, source op
- [Observation schema](docs/observations.md) — NDJSON v1, record types, event vocabulary
- [OTel filelog reference](docs/otel-contract.md) — receiver config, pipeline, routing
- [ClickHouse reference](docs/clickhouse.md) — DDL, ingest, replay idempotency, as-of query

## Collectors

| Collector | Source type | Metrics | Observations |
|-----------|-------------|---------|--------------|
| DHCP | vyos_dhcp | pools, leases, Kea packets | lease, lease events |
| Neighbors | vyos_neighbor | entries | neighbor, neighbor events |
| Firewall | vyos_firewall | rule packets/bytes, drops | revision event |
| NAT | — | rule packets/bytes | — |
| Conntrack | — | entries, limit, drops, errors | — |
| Connectivity | vyos_connectivity | interfaces, routes, kernel events | address_change, wan events |
| Services | vyos_service | up/failed/restarts/expected | state-changed event |
| Suricata | vyos_suricata | capture, decoder, alerts, flow | ruleset-reloaded event |
| Router Info | vyos_router | version, boot time, config revision | revision event |
| DNS | — | cache, queries | — |
| NTP (name `time`) | vyos_ntp | sync, stratum, sources | sync-changed event |
| System | — | memory, load, uptime, filesystem | — |
| LLDP | vyos_lldp | neighbor count | topology, neighbor events |

## Fixtures

All source parsing is developed against hand-authored fixtures under
`tests/fixtures/`. These match documented VyOS 2025.08 source shapes. Replace
with sanitized captures from a real router before production deployment.

## On-router validation

The exporter is developed without a VyOS router. On-router validation
(privileged op sudoers rules, systemd unit installation, OTel Collector
deployment, ClickHouse DDL execution) is an Aether-side deployment task.

## License

MIT OR Apache-2.0
