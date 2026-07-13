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
- **Packaging**: Nix flake `packages.default` (`buildRustPackage`, checked),
  committed `Cargo.lock`, `deny.toml` dependency policy, GitLab CI
  (fmt/clippy/test/deny/nix-build/contract), RSS smoke script, and
  `--features fixtures` run mode (`VYOS_EXPORTER_FIXTURES_DIR`).
- **Schema-compatibility gate** (REQ §18.4): golden byte-compare of the
  serialized observation record against `tests/fixtures/schema/record_v1.json`.

### Fixed

- Post-review remediation: configured collector interval/timeout now honored;
  metric staleness expiry; Kea `statistic-get-all` wire format; partial
  snapshots; owner-only observation files (0700/0600); HTTP-task-death
  liveness; check/runtime create-dir alignment; transactional multi-file
  publish; surfaced state-store write failures; reachable `dhcp_lease_released`;
  connectivity link-local/family-disappearance handling; service restarts as a
  counter; firewall/NAT missing-table graceful `Exit` handling; removed no-op
  `zone_matrix`; uniform millisecond timestamp precision; populated
  `observation_file_bytes`; file-op timeouts; WAN-facing listener rejection.
- Privileged execution for VyOS `op_mode` source ops that require root on the
  target build: `conntrack_stats`, `ntp_tracking`, `ntp_sources`,
  `dhcp_leases_v4`, `dhcp_pools_v4`, `dhcp_static_v4` now run via `sudo -n`
  (previously unprivileged, which exited 1 every cycle and blinded the
  conntrack/ntp/dhcp collectors). Requires matching NOPASSWD sudoers rules
  (Aether-side). The `check` preflight now access-probes these as privileged
  ops (permission → skip, not fail).