# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Core runtime**: process lock, startup gates, graceful shutdown, 2-worker
  multi-threaded tokio runtime, systemd notify support.
- **Configuration**: TOML config with validation, humantime durations, per-
  collector enabled flags and interval/timeout overrides.
- **Source adapter layer**: production runner (sudo for privileged ops,
  per-op timeout/cap), fixture runner (test-only override), kea-helper binary
  (root-owned, scoped to `statistics` only).
- **Observation pipeline**: sealed NDJSON writer with atomic rename + fsync,
  emergency bounds (max_bytes/max_age with gap events), staging recovery
  (quarantine), transition state store (prior-complete baseline gating).
- **13 collectors**: DHCP, Neighbors, Firewall, NAT, Conntrack, Connectivity,
  Services, Suricata, Router Info, DNS, NTP, System, LLDP — all with the
  cached-snapshot render pattern and absence semantics.
- **Telemetry blind-spot events**: started/resolved at 3-failure threshold.
- **`check` preflight command**: 7 read-only checks.
- **E2E integration tests**: metrics, isolation, shutdown, observations,
  restart, emergency.
- **Documentation**: example config, metric contract, observation schema,
  OTel filelog reference, ClickHouse reference model, README, CHANGELOG.
- **Git hooks**: pre-push runs fmt + clippy + test.