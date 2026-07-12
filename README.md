# vyos-exporter

Prometheus exporter and NDJSON observation pipeline for VyOS routers.

This service continuously collects metrics from VyOS router sources (DHCP, firewall, NAT, conntrack, connectivity, services, Suricata, DNS, NTP, system, LLDP) and exposes them via a `/metrics` HTTP endpoint for Prometheus scraping. Simultaneously, it writes structured NDJSON observation records to disk for delivery via OTel Collector to ClickHouse.

## Features

- **Prometheus metrics**: Real-time metrics from 14 collectors with bounded label cardinality
- **NDJSON observations**: Sealed, immutable observation files with deterministic IDs for replay-safe delivery
- **Resource frugal**: ≤30 MiB RSS, ≤15 MiB stripped binary, <10 ms scrape latency
- **Collector isolation**: One failing collector never affects others
- **Transition events**: Detect lease appearances/disappearances, neighbor changes, firewall revisions, etc.
- **Emergency bounds**: Automatic oldest-file deletion when observation directory exceeds size/age limits

## Building

```bash
# With Nix (recommended)
nix develop
cargo build --release

# Or with system Rust
cargo build --release
```

## Running

```bash
# Default config path
vyos-exporter

# Custom config
vyos-exporter --config /path/to/config.toml

# Preflight check (no mutations)
vyos-exporter check --config /path/to/config.toml

# Version info
vyos-exporter --version
```

## Configuration

See [`examples/vyos-exporter.toml`](examples/vyos-exporter.toml) for a complete configuration example.

Key sections:
- `[server]`: HTTP listener address and shutdown timeout
- `[router]`: Instance name, command timeout, state directory
- `[sources]`: Sudo path for privileged operations
- `[observations]`: Directory, rotation policy, emergency bounds
- `[collectors.*]`: Per-collector enable/interval/timeout settings

## Documentation

- [`docs/metrics.md`](docs/metrics.md): Complete metric contract (names, labels, absence semantics)
- [`docs/observations.md`](docs/observations.md): NDJSON schema, ID derivation, snapshot semantics
- [`docs/otel-contract.md`](docs/otel-contract.md): Reference OTel Collector configuration
- [`docs/clickhouse.md`](docs/clickhouse.md): Reference logical model and DDL

## Requirements

See [`REQUIREMENTS.md`](REQUIREMENTS.md) for the full specification.

## Testing

All fixtures under `tests/fixtures/` are hand-authored to documented shapes. Replace with sanitized captures from VyOS 2025.08.02-rolling before M5.

```bash
cargo test --all-features
```

## License

Licensed under either of:
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## On-Router Validation

Soak testing, scrape-vs-CLI comparison, systemd hardening, and central OTel Collector chain validation are deliberately deferred to deployment time in the Aether environment. See README for details.
