# vyos-exporter — Full Implementation Plan

## Context

Implement the complete `vyos-exporter` Rust service specified in `REQUIREMENTS.md` (repo root; the repo is otherwise empty). Scope is everything the repo owns per §7.1/§19.1: the exporter runtime, all collectors (DHCP, neighbors, firewall, NAT, conntrack, connectivity, services, Suricata, router-info, DNS, NTP, system, LLDP), the sealed-NDJSON observation pipeline, the `check` CLI, docs, example config, Nix flake, and CI. Aether-side work (systemd unit installation, OTel Collector config deployment, ClickHouse DDL execution, Grafana dashboards) is out of scope; the repo ships *reference documents* for those contracts only.

The code must be modern (H2 2026), idiomatic, and resource-frugal: this runs continuously inside a router's dataplane environment with a ≤128 MiB RSS requirement (REQ §16) — the target here is far tighter (see Performance standards). Performance is achieved by discipline (no avoidable allocation, right-sized runtime, lean dependency tree), never by cleverness that hurts readability.

There is no VyOS router available during implementation. All source parsing is developed against hand-authored fixtures matching the shapes documented in REQUIREMENTS.md §24.1; fixtures are marked for later replacement with sanitized real captures. Everything must build and test on any host (macOS/Linux) — no code may require Linux, systemd, or root at *test* time.

## How to use this plan

- **First action on execution start (before Phase 0):** copy this plan file verbatim into the repo as `PLAN.md`, then `git add PLAN.md && git commit -m "docs: add implementation plan" && git push origin main` (repo is already a clean git checkout on `main` tracking `origin/main`). Thereafter commit and push at the end of every completed phase with a `<phase>: <summary>` message so progress is durable.
- Execute phases in order. After every phase: `cargo build && cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check` must pass.
- Exact names given here (metrics, config keys, error classes, field names, file names, CLI flags) are the contract — do not rename them.
- Items marked `unverified — confirm on router` are source-path guesses; implement them exactly as written (they are isolated in the operation table, `src/sources/operations.rs`, and trivially correctable later). Do not redesign around them.
- Do not add features, endpoints, CLI flags, or config keys beyond those listed.

## Performance & idiom standards (H2 2026) — binding rules

These rules apply to every phase. They exist so the service stays small and fast without per-step judgment calls.

**Toolchain & build**
- Latest stable Rust, edition **2024**. Use modern language features where they simplify: let-else, let-chains in `if`, inline format args (`format!("{name}")` — clippy `uninlined_format_args` warn), `impl Trait` in argument/return position, native `async fn` in traits for non-dyn traits.
- Release profile in `Cargo.toml` (this is the shipped artifact profile):
  ```toml
  [profile.release]
  opt-level = 3
  lto = "fat"
  codegen-units = 1
  strip = "symbols"
  panic = "unwind"   # deliberate: a panicking tokio task is caught at the JoinHandle;
                     # panic=abort would let one collector bug kill the whole exporter,
                     # violating REQ §3.4 collector isolation. Do not change to abort.
  ```
- Default system allocator. No jemalloc/mimalloc — they raise RSS floor for zero benefit at this workload.

**Runtime sizing**
- Tokio runtime built explicitly in `main.rs` — never `#[tokio::main]` defaults:
  ```rust
  tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)          // ~14 mostly-sleeping IO-bound tasks; 2 workers is ample
      .max_blocking_threads(4)    // statvfs/spawn_blocking only
      .thread_name("vyos-exporter")
      .enable_all()
      .build()
  ```
- Steady-state resource targets: stripped release binary ≤ 15 MiB; idle RSS ≤ 30 MiB on Linux; `/metrics` render < 10 ms at homelab scale. These are **measured targets** verified in Verification against the release artifact — not compile-time guarantees. If a measurement misses, profile and fix the top contributor; never relabel the target.

**Allocation & data discipline**
- Never clone to satisfy the borrow checker; restructure or use `Arc`. Repeated owned strings shared across structures (interface names, pool names, unit names) are `Arc<str>`, not `String`.
- Metric/label constants and error-class strings are `&'static str` end to end.
- Parse `serde_json::from_slice` directly on the payload `Vec<u8>` — never convert to `String` first. For parser intermediate structs whose data is copied into the domain struct anyway, deserialize into owned types once; do NOT build a `&str`-borrowing layer *and* an owned layer (one representation per datum).
- Pre-size collections when the count is known (`Vec::with_capacity(leases.len())`); build iterator chains instead of intermediate `Vec`s; `collect` only at ownership boundaries.
- NDJSON encoding reuses one `Vec<u8>` buffer per `write_snapshot` call (`buf.clear()` between lines), wrapped in a `BufWriter` sized 64 KiB over the staging file.
- The `/metrics` handler renders into a `String` pre-sized from the previous render's length (`AtomicUsize` hint) — no per-series `String`s built by our code; encoder-internal scratch allocation is acceptable.
- Domain snapshot caches use `arc_swap::ArcSwapOption<T>` — scrapes are lock-free reads; collectors `store` a new `Arc` per cycle. No `RwLock` on the scrape path.
- No `Regex`/`regex` dependency anywhere — every pattern in this project is a prefix/suffix/split match; write it by hand.
- No `Box<dyn Error>` in library code; concrete `thiserror` enums (smaller, matchable, no allocation per error).
- Hot loops (per-CPU conntrack sum, procfs line parsing, softnet hex parse) operate on `&[u8]`/`&str` slices with `split`/`strip_prefix`; zero allocations per line.

**Dependency discipline**
- The dependency table below is closed: adding any crate requires removing the need first. Prefer std (e.g. hand-rolled CLI parse — no `clap`; `SocketAddr::parse` — no url crate).
- `async-trait` is used only for the two dyn traits (`SourceRunner`, `Collector`); one boxed future per collector cycle (≤ 1/sec total) is noise. Non-dyn traits use native `async fn`.
- Justified "boring" picks: `chrono` over `jiff` because the plan's serialized-timestamp contract needs `SecondsFormat::Millis` exactness and chrono is the lowest-risk path for the implementer; `prometheus-client` because the custom-`Collector` absence semantics (REQ §14.1) are first-class there.

**Idiom**
- Public items documented with `///` including invariants; modules with `//!` one-liners.
- Exhaustive `match` on internal enums (no `_` arm hiding new variants); `#[non_exhaustive]` nowhere (internal crate).
- `clippy::pedantic` NOT enabled globally (noise); the specific denies in Phase 0 plus default clippy at `-D warnings` are the bar.
- No `unsafe` anywhere in this crate (`#![forbid(unsafe_code)]` in `lib.rs`) — rustix provides the syscall surface safely.

## Global conventions

- Workspace is a single binary crate named `vyos-exporter` (lib + `src/main.rs` thin wrapper, so integration tests can drive the runtime in-process).
- Errors: one `thiserror` error per layer; **never** `panic!`/`unwrap()`/`expect()` on data derived from source output, config files, or the filesystem (clippy `unwrap_used`, `expect_used` denied in lib code; allowed in tests).
- All timestamps UTC. Serialize as RFC3339 with millisecond precision and `Z` suffix (`2026-07-11T18:42:00.000Z`) via `chrono` `SecondsFormat::Millis`.
- All business logic takes time from an injected clock, never `Utc::now()` directly (REQ §3.7):
  ```rust
  pub trait Clock: Send + Sync + 'static {
      fn now(&self) -> chrono::DateTime<chrono::Utc>;
      fn monotonic(&self) -> std::time::Instant;
  }
  pub struct SystemClock;            // production impl
  pub struct FakeClock(Arc<Mutex<DateTime<Utc>>>); // test impl with `advance(Duration)`
  ```
- Bounded error-class vocabulary, used for the `result`/`error_class` labels and snapshot `error_class` field — exactly these strings and no others:
  `ok`, `timeout`, `permission`, `parse`, `source_unavailable`, `command_failed`, `version_unsupported`, `io`, `internal`.
- Log via `tracing`; JSON output (`tracing_subscriber::fmt().json()`) when stdout is not a TTY, pretty otherwise. Never log raw source output at `info` or above; raw output snippets only at `trace`, truncated to 512 bytes.
- No metric label ever carries: IP address, MAC address, hostname, DHCP client-id, route prefix, flow tuple, error message text, raw command output, or NTP source address (REQ §9.4). NTP sources are labeled by positional `source_slot` (`"0"`,`"1"`,…) only.

## Dependencies (Cargo.toml) — closed set

Use latest compatible versions; these crates and no alternatives:

| Purpose | Crate |
|---|---|
| async runtime | `tokio` (features: `rt-multi-thread`, `macros`, `process`, `net`, `fs`, `io-util`, `time`, `signal`, `sync` — NOT `full`) |
| HTTP | `axum` (default-features = false, features: `http1`, `tokio` — no TLS, no json, no ws) |
| serde | `serde` (`derive`), `serde_json`, `toml` |
| metrics | `prometheus-client` |
| lock-free snapshot cache | `arc-swap` |
| logging | `tracing`, `tracing-subscriber` (features `json`, `env-filter`) |
| errors | `thiserror` |
| time | `chrono` (default-features = false, features `clock`, `serde`, `std`) |
| ids | `ulid`, `sha2`, `hex` |
| systemd notify | `sd-notify` |
| file locking / statvfs / dir fsync | `rustix` (features `fs`) |
| jitter | `fastrand` (tiny, no rand stack) |
| dyn async traits | `async-trait` |
| humantime durations in TOML | `humantime-serde` |
| test only (dev-deps) | `tempfile`, `proptest`, `reqwest` (default-features = false, features `json`) |

No `openssl`, no `libsystemd` (the `sd-notify` crate is pure Rust over the notify socket), no `regex`, no `clap`, no `anyhow`.

**Version pinning (reproducibility):** in Phase 0 add each dependency with plain `cargo add <crate>` (latest stable release at execution time), then commit `Cargo.lock` — from that moment the lockfile is the version contract; never run `cargo update` casually. Also commit `rust-toolchain.toml` pinning the concrete stable version reported by `rustc --version` (e.g. `channel = "1.93.0"`), consumed by CI and the Nix flake. Where this plan names crate API shapes (rustix flock, prometheus-client `Collector`), it means the latest stable release as of 2026-07; if a signature differs slightly, adapt at the call site only — the design decision (which API family to use) stands.

## Module layout (create exactly this tree)

```text
src/
  main.rs            # arg parse (run | check | --version), explicit runtime builder, dispatch
  lib.rs             # #![forbid(unsafe_code)] + pub mod declarations
  cli.rs             # tiny hand-rolled arg parsing (3 forms only; no clap)
  config.rs          # typed Config + validation
  error.rs           # ErrorClass enum + per-layer errors
  clock.rs           # Clock trait, SystemClock, FakeClock
  runtime.rs         # startup gates, process lock, scheduler, watchdog, shutdown
  check.rs           # `check` subcommand
  domain/
    mod.rs
    observation.rs   # ObservationRecord, SnapshotControlRecord, Confidence, ids
    snapshot.rs      # SnapshotMeta, SnapshotStatus
    identity.rs      # identity-key helpers used by observation_id derivation
  sources/
    mod.rs           # SourceRunner trait + SourceError
    operations.rs    # the compiled operation table (ALL argv/paths live here)
    local.rs         # ProductionRunner: command exec, file read, unix-socket ops
    fixtures.rs      # FixtureRunner (cfg(any(test, feature = "fixtures")))
  collectors/
    mod.rs           # Collector trait, CollectorCtx, shared helpers
    dhcp.rs
    neighbors.rs
    firewall.rs
    nat.rs
    conntrack.rs
    connectivity.rs  # WAN/PPPoE/routes/interfaces/kernel dataplane
    services.rs
    suricata.rs
    router_info.rs   # version, boot, config revision
    dns.rs
    ntp.rs
    system.rs        # memory, filesystems, load, uptime
    lldp.rs
  outputs/
    mod.rs
    http.rs          # axum router: /metrics /healthz /readyz /
    prometheus.rs    # registry, self-metrics, cached-snapshot Collector impls
    observations.rs  # snapshot writer API used by collectors
    ndjson.rs        # line encoding (serde_json, one object per line, reused buffer)
    delivery_files.rs# staging, fsync, atomic seal, recovery, emergency bounds
    state_store.rs   # persisted previous-snapshot state for transition derivation
tests/
  fixtures/          # per-operation fixture files (see phase 6)
  common/mod.rs      # shared e2e harness (runtime bring-up with FixtureRunner)
  e2e_metrics.rs     # flat files: each is its own cargo integration-test target
  e2e_observations.rs
  e2e_isolation.rs
  e2e_shutdown.rs
  e2e_restart_no_phantom_events.rs
  e2e_emergency.rs
  contract/          # OTel/ClickHouse contract scripts (phase 8.5) — NOT cargo tests
docs/
  metrics.md         # public metric contract
  observations.md    # NDJSON schema v1 + snapshot semantics
  otel-contract.md   # reference router/central OTel Collector config (REQ §10.2)
  clickhouse.md      # reference logical model + example DDL (REQ §10.3)
examples/
  vyos-exporter.toml # full example config (the §13 example, completed)
```

---

## Phase 0 — Scaffold

1. `cargo init --name vyos-exporter`; set `edition = "2024"`, `rust-version` to current stable, `license = "MIT OR Apache-2.0"`, `description`.
2. Add all dependencies from the closed table above via `cargo add` (see Version pinning), with the exact feature trims shown; commit `Cargo.lock` and `rust-toolchain.toml`. Add the `[profile.release]` block from the Performance standards verbatim. Add feature `fixtures = []` (enables `sources::fixtures` outside tests, used by e2e). Declare the second binary: `src/bin/kea_helper.rs` (auto-discovered; named `kea-helper` via `[[bin]] name = "kea-helper", path = "src/bin/kea_helper.rs"`).
3. `build.rs`: emit `VYOS_EXPORTER_GIT_REV` from `git rev-parse --short=12 HEAD` (fallback string `"unknown"` if git absent) and `VYOS_EXPORTER_BUILD_VERSION` = `CARGO_PKG_VERSION`. `--version` output format, exactly two lines:
   ```text
   vyos-exporter <version> (<git-rev>)
   observation schema 1
   ```
4. `rustfmt.toml`: empty (defaults). Workspace lints in `Cargo.toml`:
   ```toml
   [lints.clippy]
   unwrap_used = "deny"
   expect_used = "deny"
   dbg_macro = "deny"
   uninlined_format_args = "warn"
   redundant_clone = "warn"
   ```
   with `#[allow]` at test-module level. `lib.rs` starts with `#![forbid(unsafe_code)]`.
5. Create empty module tree per the layout, each file with a `//!` one-liner, so the crate compiles.
6. `CHANGELOG.md` with `## Unreleased` section; `README.md` stub (one paragraph + pointer to REQUIREMENTS.md and docs/). `LICENSE-MIT`, `LICENSE-APACHE` standard texts.

## Phase 1 — CLI, config, errors, clock

### cli.rs
Hand-rolled parsing of `std::env::args()`. Accepted forms only:
- `vyos-exporter [--config <path>]` → Run
- `vyos-exporter check [--config <path>]` → Check
- `vyos-exporter --version` → Version
Default config path: `/etc/vyos-exporter/config.toml`. Anything else → print usage to stderr, exit 2.

### error.rs
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass { Ok, Timeout, Permission, Parse, SourceUnavailable, CommandFailed, VersionUnsupported, Io, Internal }
impl ErrorClass { pub fn as_str(self) -> &'static str { /* the 9 bounded strings */ } }
```
Every layer error type exposes `fn class(&self) -> ErrorClass`.

### config.rs
Typed structs with `#[serde(deny_unknown_fields)]` on every table (REQ §13 "reject unknown fields"). Durations via `humantime_serde`. Full schema (defaults in parentheses; the §13 example must parse):

```toml
[server]
listen = "127.0.0.1:9342"          # SocketAddr (default "127.0.0.1:9342")
shutdown_timeout = "15s"           # (15s)

[router]
instance = "gateway-1"             # REQUIRED, non-empty, [A-Za-z0-9_.-]+
command_timeout = "15s"            # per-operation default (15s)
max_concurrent_operations = 2      # (2), 1..=8
state_directory = "/var/lib/vyos-exporter"   # REQUIRED

[sources]
sudo_path = "/usr/bin/sudo"        # (that default); used ONLY for ops flagged privileged

[observations]
enabled = true                     # (true)
directory = "/config/vyos-exporter/observations"  # REQUIRED when enabled
staging_suffix = ".tmp"            # (".tmp"), must start with '.', != sealed_suffix
sealed_suffix = ".ndjson"          # (".ndjson"), must start with '.'
max_records_per_file = 5000        # (5000), 1..=1_000_000
max_open_duration = "30s"          # (30s)
emergency_max_age = "7d"           # (7d)
emergency_max_bytes = 268435456    # (256 MiB), >= 1 MiB

# every collector table: enabled (bool), interval (Duration), timeout (Duration, default = min(interval, 30s))
[collectors.dhcp]         # enabled=true,  interval="5m"
[collectors.neighbors]    # enabled=true,  interval="1m"
[collectors.firewall]     # enabled=true,  interval="30s", zone_matrix=false
[collectors.nat]          # enabled=true,  interval="30s"
[collectors.conntrack]    # enabled=true,  interval="30s"
[collectors.connectivity] # enabled=true,  interval="30s", wan_interfaces=[] (REQUIRED non-empty when enabled)
[collectors.services]     # enabled=true,  interval="30s", services=[...] (unit names, REQUIRED non-empty when enabled), optional_services=[] (measured but expected=0; must be disjoint from services)
[collectors.time]         # enabled=true,  interval="30s"        # NTP
[collectors.system]       # enabled=true,  interval="30s", persistent_filesystems=["/"]
[collectors.dns]          # enabled=true,  interval="60s"
[collectors.suricata]     # enabled=true,  interval="30s", interface="" (REQUIRED non-empty when enabled)
[collectors.router_info]  # enabled=true,  interval="5m"
[collectors.lldp]         # enabled=false, interval="5m"
```

Validation (fatal, aggregated into one error report listing all problems):
- `services` ∩ `optional_services` non-empty rejected; `server.listen` with an unspecified address (`0.0.0.0` / `::`) rejected with "listen must be loopback or a specific internal address" (REQ §12.4; loopback and any concrete address accepted — the router firewall is the second layer); unknown keys anywhere; empty `router.instance`; invalid charset; interval < 1s or > 24h; timeout > interval; `max_concurrent_operations` out of range; suffix rules; `emergency_max_bytes` < 1 MiB; `observations.enabled && directory empty`; `connectivity.enabled && wan_interfaces empty`; `services.enabled && services empty`; `suricata.enabled && interface empty`.
- Path *writability* is NOT checked here (that is runtime/check-time behavior), only shape.

Tests: the full `examples/vyos-exporter.toml` parses; each validation rule has a failing-case test; unknown key rejected.

## Phase 2 — Source adapter layer

### sources/mod.rs
```rust
pub struct SourcePayload { pub bytes: Vec<u8>, pub op_name: &'static str, pub started_at: DateTime<Utc>, pub duration: Duration }

#[async_trait]
pub trait SourceRunner: Send + Sync + 'static {
    async fn run(&self, op: &'static Operation, timeout: Duration) -> Result<SourcePayload, SourceError>;
    async fn run_with_args(&self, op: &'static Operation, args: &[String], timeout: Duration) -> Result<SourcePayload, SourceError>;
}
```
`SourceError` variants: `Timeout`, `Permission`, `NotFound` (→ `source_unavailable`), `Exit { code: i32 }` (→ `command_failed`), `TooLarge` (→ `parse`), `Io` — each mapping to an `ErrorClass`.

### sources/operations.rs — the compiled operation table
Every local read is a `static Operation` const. Nothing outside this file contains an executable path, socket path, or procfs path.

```rust
pub enum OpKind {
    Command { argv: &'static [&'static str], privileged: bool },
    File    { path: &'static str },
    FileStat{ path: &'static str },                          // metadata only (mtime), for eve.json freshness
    UnixJson{ socket: &'static str, request: &'static str }, // fixed request, read to EOF
    Statvfs,                                                 // path supplied per-call (config-bound)
}
pub struct Operation {
    pub name: &'static str,          // e.g. "dhcp_leases_v4" — also fixture filename stem
    pub kind: OpKind,
    pub max_output_bytes: usize,     // hard cap; exceeding → SourceError::TooLarge
    pub parser_version: u32,         // bump when the parser's expected shape changes (REQ §12.2)
    pub compat: &'static str,        // one-line supported source range, e.g. "VyOS 2025.08-rolling; Kea 2.x"
}
```

Every parser defines an explicit *shape gate*: a required top-level key/field (e.g. `"nftables"` for nft, the leases array for dhcp.py) whose absence in otherwise-valid JSON returns `ErrorClass::VersionUnsupported` — never `parse` (REQ §14.3 visible version drift).

**`kea-helper` (second binary target, same crate, `src/bin/kea_helper.rs`):** REQ §12.2 forbids giving the exporter account direct access to the Kea control socket (it accepts mutation/shutdown commands). The helper is a ~50-line program: accepts exactly one argument `statistics` (anything else → usage on stderr, exit 2); connects to `/run/kea/dhcp4-ctrl-socket` (path hardcoded); writes the fixed request `{"command":"statistic-get-all"}`; copies the response to stdout (capped 8 MiB); exits 0. No config, no env, no other commands, `#![forbid(unsafe_code)]`. Aether deploys it root-owned (0755 root:root) with an exact sudoers rule; the exporter invokes it via the privileged `kea_stats_v4` op. Unit-test the arg rejection; the socket path is untestable off-router (fixture covers the payload).
```rust
// (end of operations.rs contract)
```

The complete table (names are load-bearing; fixtures are `tests/fixtures/<name>.<ext>`):

| name | kind | argv / path | privileged | cap |
|---|---|---|---|---|
| `ip_link` | Command | `/usr/sbin/ip -d -s -j link show` | no | 4 MiB |
| `ip_addr` | Command | `/usr/sbin/ip -j addr show` | no | 4 MiB |
| `ip_route_v4` | Command | `/usr/sbin/ip -j -4 route show table main` | no | 8 MiB |
| `ip_route_v6` | Command | `/usr/sbin/ip -j -6 route show table main` | no | 8 MiB |
| `ip_neigh` | Command | `/usr/sbin/ip -j neigh show` | no | 8 MiB |
| `dhcp_leases_v4` | Command | `/usr/libexec/vyos/op_mode/dhcp.py show_server_leases --family inet --raw` | no | 16 MiB |
| `dhcp_pools_v4` | Command | `/usr/libexec/vyos/op_mode/dhcp.py show_server_pool_statistics --family inet --raw` | no | 1 MiB |
| `dhcp_static_v4` | Command | `/usr/libexec/vyos/op_mode/dhcp.py show_server_static_mappings --family inet --raw` | no | 4 MiB |
| `kea_stats_v4` | Command | `/usr/libexec/vyos-exporter/kea-helper statistics` | **yes** | 8 MiB |
| `nft_vyos_filter` | Command | `/usr/sbin/nft --json list table ip vyos_filter` | **yes** | 16 MiB |
| `nft_vyos_filter6` | Command | `/usr/sbin/nft --json list table ip6 vyos_filter` | **yes** | 16 MiB |
| `nat_source_stats` | Command | `/usr/libexec/vyos/op_mode/nat.py show_statistics --direction source --family inet --raw` | **yes** | 4 MiB |
| `nat_dest_stats` | Command | `/usr/libexec/vyos/op_mode/nat.py show_statistics --direction destination --family inet --raw` | **yes** | 4 MiB |
| `conntrack_count` | File | `/proc/sys/net/netfilter/nf_conntrack_count` | no | 64 B |
| `conntrack_max` | File | `/proc/sys/net/netfilter/nf_conntrack_max` | no | 64 B |
| `conntrack_stats` | Command | `/usr/libexec/vyos/op_mode/conntrack.py show_statistics --raw` | no *(unverified — confirm on router; if it exits with permission error, flip to privileged)* | 1 MiB |
| `systemctl_show` | Command | `/usr/bin/systemctl show --no-pager --property=Id,LoadState,ActiveState,SubState,NRestarts,ActiveEnterTimestampMonotonic,ExecMainStartTimestamp --` + unit names appended per-call | no | 1 MiB |
| `suricata_counters` | Command | `/usr/bin/suricatasc -c dump-counters /run/suricata/suricata.socket` | **yes** | 8 MiB |
| `suricata_ruleset_stats` | Command | `/usr/bin/suricatasc -c ruleset-stats /run/suricata/suricata.socket` | **yes** | 1 MiB |
| `suricata_iface_stat` | Command | fixed argv `/usr/bin/suricatasc -c` + args via `run_with_args`: `["iface-stat <interface>", "/run/suricata/suricata.socket"]` (interface from validated config) | **yes** | 1 MiB |
| `suricata_eve_stat` | FileStat | `/var/log/suricata/eve.json` *(unverified — confirm on router)* | no | — |
| `ntp_tracking` | Command | `/usr/libexec/vyos/op_mode/ntp.py show_tracking --raw` | no | 64 KiB |
| `ntp_sources` | Command | `/usr/libexec/vyos/op_mode/ntp.py show_sources --raw` | no | 256 KiB |
| `route_summary_v4` | Command | `/usr/libexec/vyos/op_mode/route.py show_summary --family inet --raw` | no | 256 KiB |
| `route_summary_v6` | Command | `/usr/libexec/vyos/op_mode/route.py show_summary --family inet6 --raw` | no | 256 KiB |
| `dns_forwarding_stats` | Command | `/usr/libexec/vyos/op_mode/dns.py show_forwarding_statistics --raw` *(unverified — confirm on router)* | no | 1 MiB |
| `lldp_neighbors` | Command | `/usr/sbin/lldpcli -f json show neighbors details` *(unverified — confirm on router; VyOS LLDP is lldpd-backed)* | no | 4 MiB |
| `vyos_version_json` | File | `/usr/share/vyos/version.json` *(unverified — confirm on router; fallback op documented in file comment: `/usr/libexec/vyos/op_mode/version.py show --raw`)* | no | 64 KiB |
| `config_boot` | File | `/config/config.boot` (hashed only — content never stored/logged) | no | 8 MiB |
| `proc_meminfo` | File | `/proc/meminfo` | no | 64 KiB |
| `proc_loadavg` | File | `/proc/loadavg` | no | 256 B |
| `proc_uptime` | File | `/proc/uptime` | no | 256 B |
| `proc_net_snmp` | File | `/proc/net/snmp` | no | 256 KiB |
| `proc_net_snmp6` | File | `/proc/net/snmp6` | no | 256 KiB |
| `proc_net_netstat` | File | `/proc/net/netstat` | no | 256 KiB |
| `proc_softnet` | File | `/proc/net/softnet_stat` | no | 256 KiB |

Note on `systemctl_show` and `Statvfs`: these two ops take per-call parameters (unit list / mount path) that come **only** from validated config, never free text — via `run_with_args`. `ProductionRunner` appends args after the fixed argv (after the `--` terminator for systemctl). `FixtureRunner` keys fixtures as `<name>.<joined-args-slug>` falling back to `<name>`.

Also one PPPoE op use: `ppp_unit_show` = `systemctl_show` with unit `ppp@<wan_interface>.service` — reuse `run_with_args`.

### sources/local.rs — ProductionRunner
- `Command` ops — exact algorithm (deadlock-free: both pipes drained concurrently):
  1. Build `tokio::process::Command::new(argv[0]).args(&argv[1..])` (if `privileged`, argv is `[sudo_path, "-n"] + argv`), `stdin(null)`, `stdout(piped)`, `stderr(piped)`, `kill_on_drop(true)`, envs cleared except `PATH=/usr/sbin:/usr/bin:/sbin:/bin`.
  2. Spawn. Spawn error `ErrorKind::NotFound` → `NotFound`; `PermissionDenied` → `Permission`; other → `Io`.
  3. Under one `tokio::time::timeout(op_timeout)`: `tokio::join!` two reads — stdout into a `Vec` pre-sized 8 KiB growing to `max_output_bytes` (exceeding → remember `TooLarge`, keep draining to EOF discarding), stderr into a fixed 4 KiB cap (discard beyond) — then `child.wait()`.
  4. On timeout: `child.start_kill()`, then `child.wait().await` to reap, return `Timeout`.
  5. Classification: exit 0 and no `TooLarge` → Ok. `TooLarge` → `TooLarge`. Privileged op with exit 1 whose stderr (the 4 KiB capture) contains `"sudo:"` or `"a password is required"` → `Permission` (bounded substring check used ONLY for classification; stderr text itself stays `trace`-level). Any other non-zero exit → `Exit { code }` (`command_failed`). Do NOT special-case 126/127 — spawn errors already cover not-found/not-executable through `sudo`-less ops, and through sudo they surface as sudo stderr.
- `File` ops: `tokio::fs::read` with size pre-check via metadata; `ENOENT` → `NotFound`, `EACCES` → `Permission`. `FileStat`: metadata only; payload = JSON `{"mtime_unix_ms": u64, "size": u64}` so the fixture path stays uniform.
- `UnixJson`: `tokio::net::UnixStream::connect`, write request bytes, `shutdown(Write)`, read to EOF under timeout and cap.
- `Statvfs`: `rustix::fs::statvfs` in `spawn_blocking`; payload = small JSON struct (uniform fixture path). **cfg(unix) only**; non-unix stub returns `SourceUnavailable` (keeps macOS dev builds green; tests use fixtures).
- Concurrency: `ProductionRunner` holds `tokio::sync::Semaphore` with `max_concurrent_operations` permits; every `run` acquires one.
- No retries inside the runner. Retry policy lives in collectors: single retry after 500 ms + jitter (`fastrand`) only for `Timeout`/`Io` classes (REQ §12.3); all other classes fail the cycle immediately.

### sources/fixtures.rs — FixtureRunner
Root at `tests/fixtures/`; `run` reads `<root>/<op.name>.<ext>` (`.json` for JSON-producing ops, `.txt` for procfs/plaintext). Missing fixture → `NotFound`. Per-test overrides: `with_payload(name, bytes)`, `with_error(name, SourceError)`, `with_delay(name, Duration)` for failure/shutdown tests.

Tests: timeout/cap logic against `/bin/echo`-style commands guarded `#[cfg(unix)]`; FixtureRunner round-trips.

## Phase 3 — Metrics, HTTP, runtime skeleton

### outputs/prometheus.rs
Two metric families:

1. **Self-metrics** — plain registered `prometheus_client` metrics, exactly the REQ §9.2 set plus the observation-pipeline set below. Registered once in `SelfMetrics::new(registry)`; handles cloned into collectors/writer. Label types are typed `EncodeLabelSet` structs with `&'static str` fields — no per-observation String label allocation.
   ```text
   vyos_exporter_build_info{version,revision} 1
   vyos_exporter_collector_runs_total{collector,result}        # result = error-class vocabulary
   vyos_exporter_collector_duration_seconds{collector}         # histogram, buckets [0.01,0.05,0.1,0.25,0.5,1,2.5,5,10,30]
   vyos_exporter_collector_last_success_timestamp_seconds{collector}
   vyos_exporter_collector_consecutive_failures{collector}
   vyos_exporter_observations_total{collector,kind,result}
   vyos_exporter_observation_file_bytes                        # bytes in current staging file
   vyos_exporter_observation_records_written_total{kind,result}
   vyos_exporter_observation_last_write_timestamp_seconds
   vyos_exporter_observation_rotations_total{result}           # result = ok|error ; a "rotation" = a seal
   vyos_exporter_observation_sealed_files                      # gauge, current count
   vyos_exporter_observation_sealed_bytes                      # gauge
   vyos_exporter_observation_oldest_sealed_age_seconds         # gauge
   vyos_exporter_observation_emergency_deletions_total
   vyos_exporter_observation_data_loss_records_total           # records lost to emergency deletion (line count of deleted files)
   vyos_exporter_observation_staging_quarantined_total
   vyos_exporter_observation_write_failures_total
   vyos_exporter_observation_last_seal_timestamp_seconds
   vyos_exporter_observation_staging_files                     # gauge, current staging (.tmp) file count
   ```
2. **Domain metrics** — NOT pre-registered gauges. Each collector owns a `CachedSnapshot<T>` = `arc_swap::ArcSwapOption<(Instant, T)>` holding its last successful typed result (lock-free scrape reads). Each collector contributes an impl of `prometheus_client::collector::Collector` (requires `Debug + Send + Sync + 'static`), registered via `registry.register_collector(Box::new(...))`. Its `fn encode(&self, mut enc: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error>` loads the `ArcSwapOption` (`load_full()`); if `None` or older than `3 × interval` it returns `Ok(())` immediately (encodes nothing); otherwise it calls `enc.encode_descriptor(name, help, None, MetricType::Gauge/Counter)` per family and `encode(&labels, value)` per series — follow the crate's `collector` module example for exact encoder calls. Never emit text by string concatenation; only the DescriptorEncoder path produces valid OpenMetrics. This implements REQ §14.1 absence + bounded staleness with zero fabricated values. Freshness itself is visible via `collector_last_success_timestamp_seconds`.

`fn render(registry, size_hint: &AtomicUsize) -> String` — pre-sizes from the previous render length; used by the HTTP handler; content type `application/openmetrics-text; version=1.0.0; charset=utf-8`.

### outputs/http.rs
Axum router:
- `GET /metrics` → 200, rendered registry.
- `GET /healthz` → 200 `"ok"` always while serving (liveness).
- `GET /readyz` → 200 `"ready"` after the runtime sets a shared `AtomicBool` (post-startup-gates), else 503 `"starting"`.
- `GET /` → 200 tiny static HTML: service name, version/rev, links to the three endpoints. Nothing else.
- Any other path → 404. No other routes ever (REQ §12.4).
Bind exactly `config.server.listen`; bind failure is fatal at startup.

### runtime.rs — supervisor
`Runtime::start(config, Arc<dyn SourceRunner>, Arc<dyn Clock>) -> Result<RuntimeHandle>` runs startup gates 1–8 inline, then SPAWNS the supervisor loop (steps 9–10) as a task and returns. `RuntimeHandle { local_addr: SocketAddr, shutdown_tx: watch::Sender<bool>, supervisor: JoinHandle<()>, _lock: Option<std::fs::File> }` — the flock'd file lives in the handle so exclusivity holds exactly as long as the caller holds the runtime (`main` keeps it until exit; a test dropping the handle releases the lock, which is the desired teardown). Methods: `local_addr()`, `shutdown()` (sets the watch), `async wait()` (awaits the supervisor). `main` calls `start` then `wait`; e2e tests call `shutdown()` + `wait()`. The supervisor selects on OS signals AND the handle's watch — both trigger the same shutdown path. Gate order is the startup contract (REQ §8.1):
1. Validate config (already parsed) — done by caller.
2. Create `state_directory` and `state_directory/state/` if missing (0700).
3. **Process lock**: open `state_directory/lock`, `rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::NonBlockingLockExclusive)` on a `std::fs::File` stored in `RuntimeHandle`; failure → fatal error "another instance holds the lock". The `std::fs::File` is moved into `RuntimeHandle._lock`. cfg(unix); on non-unix skip locking (tests only).
4. If observations enabled: spawn the delivery writer actor (phase 4) — its init verifies the directory writable (create + fsync + delete probe file), runs staging recovery, and builds the sealed-file inventory; the runtime keeps the `DeliveryHandle`.
5. Bind the HTTP listener (`TcpListener::bind`) — do NOT spawn the serve task yet.
6. Probe one cheap unprivileged op (`proc_uptime`) to prove local source access (prod is Linux; on non-Linux this is fatal, correct for prod).
7. All fallible gates have now passed — only now spawn tasks (the sole earlier task is the delivery actor from gate 4, whose cleanup is defined below): the HTTP server task (from the already-bound listener), then one task per enabled collector (scheduler below). On any `Err` in gates 1–6 `Runtime::start` returns without ever having spawned a task; everything acquired so far (bound listener, lock file, `DeliveryHandle`) is dropped — dropping the `DeliveryHandle` closes the actor channel and the actor exits after draining.
8. Set ready flag; `sd_notify(READY=1)` + `STATUS=running`.
9. The **supervisor loop** (spawned task): `tokio::select!` over (a) `SIGTERM`/`SIGINT` via `tokio::signal`, (b) — only when `WATCHDOG_USEC` is set — an `interval(usec/2)` tick. Each tick: verify liveness (the writer actor's channel is open and at least one collector `JoinSet` task is alive) and only then send `WATCHDOG=1`; on liveness failure skip the heartbeat and log `error` (systemd's watchdog then restarts us — that is the recovery path, REQ §8.1). Watchdog beats come from this loop only, never from collectors.
10. On shutdown (signal or handle watch): `sd_notify(STOPPING=1)`, clear ready flag, send the stop signal over a `tokio::sync::watch`, then wait up to `shutdown_timeout`: collector cycle futures are each wrapped in `tokio::time::timeout` and dropped on cancel — dropping kills in-flight child processes via `kill_on_drop`; the writer actor drains its queued write requests, seals the in-flight file, and exits when its channel closes. After the deadline, abort stragglers and stop HTTP. (The emergency-bounds check lives inside the writer actor, phase 4 — no separate task.)

Scheduler per collector task:
```text
sleep(uniform_jitter(0 .. min(interval, 30s)))     # fastrand
loop {
    meta = SnapshotMeta { snapshot_id: Ulid::from_datetime(clock.now()), collector, started_at: clock.now(), submitted: Arc<AtomicBool>(false) }
    run cycle(ctx, &meta) with timeout = collector.timeout  (cycle = source→parse→publish→observe)
    record runs_total{result}, duration, last_success/consecutive_failures
    sleep(interval)          # sequential loop ⇒ no self-overlap by construction
}
```
The **scheduler** owns snapshot identity: it constructs `SnapshotMeta` before the cycle and, when a collector with `observation_policy() == EveryCycle` returns `Err` (excluding `CollectorError::Write`) and observations are enabled, it calls `write_snapshot(meta.failed(error_class), &[])` so a `status:"failed"` control record is sealed (REQ §10.3). **Guard against double controls:** the failed control record is written ONLY when NO write was submitted for this snapshot — checked via `meta.submitted.load(SeqCst)`, which covers both the `CollectorError::Write(WriteError)` variant and the case where the collector's outer timeout cancelled `run_cycle` after `write_snapshot` had already enqueued the request (the actor owns an accepted request to completion and will seal it or count a write failure itself). If the failed-control write itself fails: increment `write_failures_total`, log `error`, no recursion. Snapshot-file policy per collector class: identity collectors seal a file on EVERY attempted cycle (an empty complete snapshot is a meaningful absence assertion); all other collectors seal only on cycles that emitted ≥1 record — their failures stay visible via self-metrics and blind-spot events. (Deliberate narrowing, restate in docs/observations.md: the `collector_snapshots` table is complete for identity collectors; event-only collectors appear there only for event-emitting cycles, and their full attempt history lives in Prometheus self-metrics.)
A cycle returning `Err` logs at `warn` with `collector`, `error_class`, sanitized message. One collector's failure touches nothing else (tasks are independent; the only shared resources are the semaphore, registry, and observation writer, all non-poisoning).

Tests: startup-gate ordering (lock conflict → error before HTTP binds — assert port unbound); readyz flips; graceful shutdown completes an in-flight fake collector; scheduler no-overlap (fake collector sleeping > interval; assert no concurrent entry via atomic counter).

## Phase 4 — Domain records and observation pipeline

### domain/observation.rs
```rust
#[derive(Serialize)]                      // keys are the contract
pub struct ObservationRecord {
    pub timestamp: DateTime<Utc>,         // when observed
    pub schema_version: u32,              // constant 1
    pub observation_id: String,           // 32 lowercase hex chars, deterministic (below)
    pub snapshot_id: String,              // ULID of the producing snapshot
    pub source_instance: Arc<str>,        // config router.instance
    pub source_type: &'static str,        // "vyos_dhcp" | "vyos_neighbor" | "vyos_lldp" | "vyos_connectivity" | "vyos_service" | "vyos_router" | "vyos_suricata" | "vyos_ntp" | "vyos_exporter"
    pub kind: &'static str,               // "lease" | "neighbor" | "topology" | "address_change" | "event"
    #[serde(skip_serializing_if = "Option::is_none")] pub event: Option<&'static str>, // REQ §10.1 vocabulary, for kind="event"
    #[serde(skip_serializing_if = "Option::is_none")] pub ip_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub mac_address: Option<String>,  // normalized lowercase aa:bb:cc:dd:ee:ff
    #[serde(skip_serializing_if = "Option::is_none")] pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub network_segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub state: Option<String>,
    pub valid_from: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")] pub valid_until: Option<DateTime<Utc>>,
    pub confidence: Confidence,           // authoritative|strong|supporting|weak (serde lowercase)
    pub attributes: serde_json::Map<String, serde_json::Value>, // bounded source-specific fields; NEVER raw output
}
```
Snapshot control record (same file, distinguishes itself by `kind`):
```json
{"timestamp":"...","schema_version":1,"observation_id":"<32 hex>","kind":"snapshot_complete","snapshot_id":"01H...","source_instance":"gateway-1","source_type":"vyos_dhcp","collector":"dhcp","started_at":"...","completed_at":"...","status":"complete","record_count":42,"error_class":null,"source_revision":null}
```
`status ∈ complete|failed|partial`. Failed/partial snapshots also get a control record (with `record_count` = records actually written) — consumers rely on it (REQ §10.5). The control record's `observation_id` is derived with the same algorithm below using `kind="snapshot_control"`, `identity_key = snapshot_id`, `content_key = status|record_count` (REQ §10.2 requires `observation_id` on every record); it appears in the schema golden and the ClickHouse ingest mapping.

**observation_id derivation** (`domain/identity.rs`):
```text
observation_id = hex(sha256(
    "1" NUL source_instance NUL source_type NUL kind NUL snapshot_id NUL identity_key NUL content_key
))[0..32]
```
- `identity_key` per kind: lease → `ip|mac`; neighbor → `interface|ip`; topology → `interface|chassis_id|port_id`; address_change → `interface|family`; event → `event|subject` (subject defined per event below). Missing components encode as empty string.
- `content_key` = pipe-joined remaining identity-relevant fields (hostname, pool, state, valid_from, valid_until as RFC3339, plus sorted `attributes` key=value pairs). Same content + same snapshot ⇒ same id ⇒ replay-safe (REQ §10.4). Feed the hasher incrementally (`sha2::Digest::update` per component) — do not build one concatenated String.
- Unit tests: golden ids for fixed inputs; permuting `attributes` insertion order does not change the id; changing any field does.

`snapshot_id`: `ulid::Ulid::from_datetime(clock.now())` per snapshot run.

### outputs/ndjson.rs
`fn encode_line<T: Serialize>(t: &T, buf: &mut Vec<u8>) -> Result<()>` — `buf.clear()`, `serde_json::to_writer(&mut *buf, t)`, debug_assert no `\n`, push `\n`. One buffer reused across the whole snapshot write. Reject control chars in string fields by sanitizing at record construction (replace with `\u{FFFD}` — no multiline values). Hard cap: an encoded line > 262,144 bytes (256 KiB) is a `WriteError` counted in `write_failures_total` — attributes are bounded by construction, so this is a guard against bugs, and it keeps every record far under the filelog receiver's max-log-size (see docs/otel-contract.md).

### outputs/delivery_files.rs — single writer actor

All observation-file work is owned by ONE actor task (spawned at runtime init) — this serializes every seal, the inventory, the gap flag, and emergency deletion, so there are no cross-collector races by construction:

```rust
pub struct DeliveryHandle(mpsc::Sender<WriteRequest>);           // cloned into scheduler/collectors
struct WriteRequest { meta: SnapshotMeta, records: Vec<ObservationRecord>, reply: oneshot::Sender<Result<(), WriteError>> }
impl DeliveryHandle {
    /// Sends to the actor (channel capacity 16 = backpressure bound) and awaits the reply
    /// with timeout `max_open_duration`. Timeout ⇒ Err(WriteError::Timeout): the CYCLE reports
    /// error_class `io`, but the actor keeps working and its own outcome is what the writer
    /// metrics record (a late success is still a success on disk).
    pub async fn write_snapshot(&self, meta: SnapshotMeta, records: Vec<ObservationRecord>) -> Result<(), WriteError>;
}
```

`write_snapshot` sets `meta.submitted` (an `Arc<AtomicBool>` created by the scheduler inside every `SnapshotMeta`) with `SeqCst` **before** sending on the channel. This makes submission observable at the scheduler boundary even when the collector's outer timeout drops the `run_cycle` future mid-await: the actor owns any accepted request to completion, and the flag tells the scheduler a request exists.

The actor loop `select!`s over the request channel and a 60 s `interval` tick (emergency-bounds check). Each request's file I/O (create, write, fsync, rename, dir-fsync) runs inside a single `tokio::task::spawn_blocking` closure that the actor awaits — blocking filesystem calls never occupy a runtime worker, and the actor's sequential processing preserves serialization. The actor exits when the channel closes (shutdown), after draining queued requests.

Per-snapshot write (one snapshot → one or more sealed files; ≤ `max_records_per_file` observation lines per file; the snapshot-control record is the last line of the **final** file):
1. staging paths: `<dir>/<instance>-<unix_millis>-<snapshot_id>-<seq:04>.tmp` (`seq` from 0001).
2. Write ALL staging files first: each opened `O_CREAT|O_EXCL`, 64 KiB `BufWriter`, encoded lines via the reused buffer, flush + `File::sync_all()` per file. Nothing is discoverable yet.
3. Rename all files to `sealed_suffix` in ascending `seq` — the final file (containing the control record) renamed LAST — then fsync the directory fd once (rustix; cfg(unix), no-op elsewhere). A crash mid-rename publishes a prefix WITHOUT a control record: downstream semantics stay correct because completeness is asserted solely by the control record — a prefix is harmless extra evidence that terminates nothing (REQ §10.5); leftover `.tmp` files are quarantined at next startup.
4. Update metrics: `rotations_total{ok}` per file, sealed count/bytes/oldest-age, `records_written_total{kind,ok}`, `observations_total`, `last_write_timestamp`, `last_seal_timestamp`, and the in-memory inventory.
5. Any error: `write_failures_total` + `rotations_total{error}`, delete this snapshot's staging files (best effort), reply Err.
6. If `gap_pending` is set, the actor prepends one gap-event record (below) to this snapshot's records before writing, and clears the flag ONLY after this snapshot's final rename + directory fsync succeed — on any failure the flag (and accumulated counts) stays set for the next attempt.

Inventory (actor-private `BTreeMap<String, FileMeta { bytes: u64, observation_records: Option<u32> }>`, key = filename so lexical order = time order): built by a directory scan at init (record counts unknown → `None`), updated incrementally at each seal (counts known), and **reconciled by a re-scan on every 60 s tick** — OTel deletes consumed sealed files behind our back, so entries whose file vanished are dropped silently (that is successful delivery, NOT data loss; no counters). The sealed-count/bytes/oldest-age gauges are recomputed from the reconciled inventory. During emergency deletion, `ENOENT` on the chosen oldest file just drops its entry and continues the loop (raced with OTel — nothing lost). One `readdir` pass per minute is negligible at homelab scale.

Staging recovery (at init): every existing `*.tmp` is moved to `<dir>/quarantine/` (created 0700) with its name intact; `staging_quarantined_total` per file; log `warn`. Never parsed, never sealed.

Emergency bounds (actor tick + after each seal, using the in-memory inventory only):
- While `total_bytes > emergency_max_bytes` or `oldest_age > emergency_max_age`: delete the oldest sealed file. Data-loss accounting: `observation_records` known → add it; unknown (pre-existing file) → stream-count lines in 64 KiB chunks, excluding lines containing `"kind":"snapshot_complete"` (control records are not data loss). Increment `emergency_deletions_total`, add to `data_loss_records_total`, log `error`, set `gap_pending`.
- The gap record: `kind="event"`, `event="observation_delivery_gap"`, `source_type="vyos_exporter"`, attributes `{deleted_files, lost_records, from, to}` (oldest/newest deleted-file timestamps). Never delete silently (REQ §14.2).

Tests (all with `tempfile` dirs + `FakeClock`):
- seal produces parseable NDJSON, every line valid JSON, control record last and carrying `observation_id`, required fields present;
- `O_EXCL` collision handling; splitting at `max_records_per_file` puts the control record only in the final file and renames it last;
- staging recovery quarantines and never seals; sealed files never reopened;
- failed-cycle path: `write_snapshot(meta.failed(class), &[])` seals a one-line file with `status:"failed"`;
- emergency deletion: oldest-first, counters exclude control records, gap record appears in next snapshot, gap flag cleared exactly once; inject a failed first seal after a deletion and assert the following successful snapshot still carries the gap record;
- inventory reconciliation: delete a sealed file out-of-band (simulating OTel) → next tick drops it from gauges with no data-loss counters;
- concurrency: N tasks calling `write_snapshot` simultaneously ⇒ all files sealed, inventory metrics consistent (actor serialization);
- property test: arbitrary `ObservationRecord` (proptest strategies with unicode strings incl. `\n`) round-trips through encode → `serde_json::from_slice`, single line.

### outputs/state_store.rs — transition-derivation state
Persist per-collector previous state at `state_directory/state/<collector>.json`:
```rust
pub struct PrevState<T> { pub snapshot_id: String, pub completed_at: DateTime<Utc>, pub status: SnapshotStatus, pub data: T }
```
`load<T>` (missing/corrupt file → `None` + `warn`; never fatal), `store<T>` (write `.tmp` + fsync + rename). **Derivation rule (global):** transition events are emitted only when prev exists, prev.status == complete, AND current snapshot is complete. Restart (no prev file), failed, or partial snapshots emit **no** disappearance/appearance events (REQ §10.1). **Commit ordering per cycle:** (1) publish the metrics snapshot, (2) `write_snapshot` and await successful seal, (3) only then `store` the new state. **Exception — `ObservationPolicy::OnEvents` collectors ONLY** (services, connectivity, firewall, suricata, ntp, router_info): a complete cycle that produced ZERO records stores state immediately without any write (nothing whose loss the ordering would hide) — this is how they establish their first baseline, since they seal no file on uneventful cycles. `EveryCycle` collectors (dhcp, neighbors, lldp) always seal their snapshot — including an EMPTY complete one, which asserts absence — and store state only after that seal succeeds. Seal failure or a crash between (2) and (3) leaves the old state, so the next cycle may re-derive and re-emit a transition event once — derived events are **at-least-once** by contract (state this in docs/observations.md; consumers dedupe on `(event, subject, prev_snapshot_id)`). Every derived event's `attributes` include `prev_snapshot_id`, plus `prior` and `new` state objects (bounded fields only).

## Phase 5 — Collector framework

### collectors/mod.rs
```rust
pub struct CollectorCtx {
    pub runner: Arc<dyn SourceRunner>,
    pub clock: Arc<dyn Clock>,
    pub observations: Option<DeliveryHandle>,   // cloneable mpsc handle to the writer actor
    pub state: Arc<StateStore>,
    pub self_metrics: SelfMetrics,
    pub instance: Arc<str>,
}

pub enum ObservationPolicy { EveryCycle, OnEvents, MetricsOnly }
// EveryCycle: dhcp, neighbors, lldp (identity — empty complete snapshots are meaningful)
// OnEvents:   connectivity, services, suricata, ntp, router_info, firewall
// MetricsOnly: nat, conntrack, dns, system (never write files)

#[async_trait]
pub trait Collector: Send + Sync {
    fn name(&self) -> &'static str;
    fn interval(&self) -> Duration;
    fn timeout(&self) -> Duration;
    fn source_type(&self) -> Option<&'static str>;   // None for MetricsOnly collectors
    fn observation_policy(&self) -> ObservationPolicy; // scheduler uses this + source_type for failed control records and file policy
    /// One full cycle: fetch → parse → update cached snapshot (metrics) → write observations.
    /// `meta` (snapshot id, started_at) is created by the scheduler before the cycle.
    async fn run_cycle(&self, ctx: &CollectorCtx, meta: &SnapshotMeta) -> Result<CycleReport, CollectorError>;
}
pub struct CycleReport { pub records_emitted: usize }
```
Each collector struct holds its config section + its `CachedSnapshot<TDomain>` handle (registered with the registry at construction). `runtime.rs` builds the enabled collector list from config.

Shared helpers in `collectors/mod.rs`:
- `fetch_json<T: DeserializeOwned>(ctx, op) -> Result<T, CollectorError>` (runs op, `serde_json::from_slice` on the payload, maps errors to classes; parse error message includes op name and byte offset, never the payload);
- `retry_once_if_transient(...)` per phase-2 retry policy;
- counter-reset context: cumulative counters exported as-is (monotonic, REQ §24.2); reset interpretation is downstream's, aided by `vyos_system_boot_time_seconds` — no client-side reset math.

Each collector below specifies: **ops**, **domain struct**, **metrics** (exact names/labels; all `vyos_*` names from REQ §9.3 verbatim), **observations/events**, **edges**. Implement each with: parser unit tests against its fixtures (normal, empty, malformed-row, truncated-JSON cases) and a metrics-encoding golden test (name/type/labels). **Malformed-row policy:** a malformed *document* always fails the cycle with `parse`. A malformed *row* in an **identity collector** (dhcp, neighbors, lldp) makes the snapshot `partial`: observations for parsed rows are still written under a `status:"partial"` control record and metrics still publish, but NO transition derivation and NO state_store update happen (a snapshot that may have missed rows must not assert absence — REQ §10.5, prevents false `*_disappeared` events). In metric-only collectors a malformed row is skipped and logged; the cycle stays complete.

Fixtures: author every file under `tests/fixtures/` with realistic content per REQ §24.1 descriptions. Add `tests/fixtures/README.md`: "Hand-authored to documented shapes; replace with sanitized captures from VyOS 2025.08.02-rolling before M5."

### 5.1 collectors/dhcp.rs  (source_type `vyos_dhcp`)
Ops: `dhcp_leases_v4`, `dhcp_pools_v4`, `dhcp_static_v4`, `kea_stats_v4` (Kea op failure of class `permission`/`source_unavailable` degrades gracefully: protocol metrics absent, cycle still `complete`; other Kea errors → cycle `partial`).

Domain: `DhcpSnapshot { pools: Vec<Pool{name,size,active,available,utilization}>, leases: Vec<Lease{ip,mac,hostname:Option,pool,state,start:Option<DateTime>,expiry:Option<DateTime>,origin}>, statics: Vec<StaticMapping{ip,mac,pool,description:Option}>, kea: Option<KeaStats{...}> }`. Lease `origin` distinguishes static vs dynamic; statics additionally from `dhcp_static_v4`.

Metrics:
```text
vyos_dhcp_pool_addresses{pool,state}       # state = total|active|available
vyos_dhcp_pool_utilization_ratio{pool}
vyos_dhcp_leases{pool,state}               # state bounded: active|expired|free|backup|other (unknown → other)
vyos_dhcp_packets_total{message,direction} # from Kea: message = discover|offer|request|ack|nak|release|decline, direction = received|sent
vyos_dhcp_receive_drops_total
vyos_dhcp_parse_failures_total
vyos_dhcp_allocation_failures_total{reason}    # reason bounded: total|shared_network|subnet
vyos_dhcp_reservation_conflicts_total{pool}    # pool from Kea subnet-id → pool map when derivable, else "unknown"
vyos_dhcp_declined_addresses{pool}
vyos_dhcp_lease_reuses_total
vyos_dhcp_leases_reclaimed_total
vyos_dhcp_identity_coverage_ratio          # active leases with (valid mac AND hostname) / active; absent when 0 active
vyos_dhcp_leases_with_hostname             # gauge; also vyos_dhcp_leases_without_hostname, vyos_dhcp_leases_with_valid_mac
```
Kea statistic-name → metric mapping lives as a `const` table in the file (`pkt4-discover-received` → packets_total{discover,received}, `pkt4-parse-failed` → parse_failures, `pkt4-receive-drop` → receive_drops, `v4-allocation-fail*`, `v4-reservation-conflicts`, `declined-addresses`, `v4-lease-reuses`, `reclaimed-leases`). Unmapped Kea stats ignored.

Observations: one `kind="lease"` per successfully parsed active lease per complete OR partial snapshot (partial only suppresses transition derivation and state update, never the parsed rows' evidence): `confidence=authoritative`, `valid_from=start` (or `timestamp` if absent), `valid_until=expiry`, `pool`, `state`, `attributes={origin, static: bool}`. Static mappings emit `kind="lease"`, `state="static"`, `valid_until=None`, `attributes={static:true}`.

Derived events (state_store, keyed `ip|mac`): `dhcp_lease_started` (new key), `dhcp_lease_renewed` (same key, expiry moved later), `dhcp_lease_released`/`dhcp_lease_expired` (key gone; expiry ≤ now → expired; source state said released → released), `dhcp_lease_disappeared` (gone, neither applies). Event records: `kind="event"`, subject = `ip|mac`, carry ip/mac/hostname/pool, attributes include prior/new expiry + `prev_snapshot_id`.

Edges: zero pools → complete with no series. Lease row with invalid MAC (not 6 hex octets) → kept for pool counts, excluded from identity metrics, no observation. Hostname sanitized (strip control chars, cap 253 chars).

### 5.2 collectors/neighbors.rs  (source_type `vyos_neighbor`)
Ops: `ip_neigh`.
Domain: `Vec<Neigh{ip, lladdr:Option, dev, family, state}>` (family derived from address form).
Metrics: `vyos_neighbor_entries{interface,family,state}` — state bounded: `reachable|stale|delay|probe|permanent|failed|incomplete|noarp|other`.
Observations: only entries **with** `lladdr` and state in `{reachable, stale, delay, permanent}` (REQ §8.4): `kind="neighbor"`, `confidence=supporting` (`strong` for `permanent`), `valid_from=timestamp`, `valid_until=None`, interface set.
Derived events (keyed `interface|ip`): `device_neighbor_appeared`, `device_neighbor_changed` (lladdr changed — attributes carry prior/new mac), `device_neighbor_disappeared`.
Edges: FAILED/INCOMPLETE rows count in metrics only — never identity (REQ §24.2).

### 5.3 collectors/firewall.rs  (metrics + one event)
Ops: `nft_vyos_filter`, `nft_vyos_filter6` (each independently optional: `source_unavailable` for the ip6 table → skip family, still complete; `permission` on both → cycle fails `permission`).
Parse nftables JSON (`{"nftables":[{...}]}`): chains + rules; per rule extract: chain name, VyOS comment (rule identity; parse trailing integer as rule number; comment absent → rule skipped and counted in a log field), counter expr packets/bytes, verdict (accept/drop/reject → bounded `action`; jump/return/other → `other`).
Metrics:
```text
vyos_firewall_rule_packets_total{family,ruleset,rule,action}
vyos_firewall_rule_bytes_total{family,ruleset,rule,action}
vyos_firewall_default_action_packets_total{family,ruleset,action}   # from chain policy counters when present
vyos_firewall_drops_total{family}       # sum over drop+reject rules, convenience aggregate
```
`family ∈ ipv4|ipv6`, `ruleset` = VyOS chain/ruleset name from comment/chain, `rule` = number as string. Descriptions are NOT labels.
Zone matrix (only when `zone_matrix = true`): a chain is a zone chain iff its name strips a leading `"VZONE-"` or `"VZONE_"` prefix (hand-written `strip_prefix`, no regex) *(unverified — confirm chain naming on router)*; rules jumping from zone chain A to zone chain B aggregate into `vyos_firewall_zone_packets_total{from_zone,to_zone,family,action}` and `..._bytes_total`. Non-zone configs produce no series. Default off.
Event: `sha256` of the sorted (chain, rule-comment) identity set; change vs state_store → `kind="event"`, `event="firewall_policy_revision_changed"`, subject `family`, attributes `{prior_revision, new_revision}` (16 hex chars each).
Edges: rule without counter expr → skipped (non-counting rule, not zero traffic).

### 5.4 collectors/nat.rs
Ops: `nat_source_stats`, `nat_dest_stats` (each optional-independent like firewall families).
Domain: rules `{rule_number, type: source|destination, packets, bytes}`.
Metrics: `vyos_nat_rule_packets_total{type,rule}`, `vyos_nat_rule_bytes_total{type,rule}`. No session metrics in v1 (validated source doesn't expose them efficiently).
Edges: empty ruleset → complete with no series.

### 5.5 collectors/conntrack.rs
Ops: `conntrack_count`, `conntrack_max`, `conntrack_stats`.
Metrics:
```text
vyos_conntrack_entries
vyos_conntrack_limit
vyos_conntrack_utilization_ratio
vyos_conntrack_insert_failed_total
vyos_conntrack_drops_total{reason}        # reason = drop|early_drop
vyos_conntrack_errors_total{reason}       # reason = invalid|error|search_restart|clash_resolve|chaintoolong (only those present)
vyos_conntrack_found_total
```
Per-CPU rows summed over `&str` slices, no per-row allocation (REQ §24.1). count/max: trim + parse u64; failure → `parse`.
No observations. No per-flow anything.

### 5.6 collectors/connectivity.rs  (source_type `vyos_connectivity`)
Ops: `ip_link`, `ip_addr`, `ip_route_v4`, `ip_route_v6`, `route_summary_v4`, `route_summary_v6`, `proc_net_snmp`, `proc_net_snmp6`, `proc_net_netstat`, `proc_softnet`, and per WAN interface `ppp_unit_show` (only for interfaces named `pppoe*`).
Metrics:
```text
vyos_interface_up{interface,role}                 # role = wan|other (from config wan_interfaces); up = oper_state == UP
vyos_interface_admin_up{interface,role}
vyos_interface_carrier_changes_total{interface}
vyos_interface_packets_total{interface,direction} # direction rx|tx
vyos_interface_bytes_total{interface,direction}
vyos_interface_errors_total{interface,direction}
vyos_interface_drops_total{interface,direction}
vyos_pppoe_up{interface}
vyos_pppoe_session_uptime_seconds{interface}      # now − ActiveEnterTimestampMonotonic anchored via /proc/uptime
vyos_default_route_present{family,table}          # table = "main"
vyos_route_entries{family,source,plane}           # source = kernel|connected|static|ospf|bgp|other (bounded map), plane = rib|fib
vyos_route_offload_entries{family,state}          # state = offloaded|trapped; only when route_summary exposes the fields, absent otherwise
vyos_kernel_network_events_total{family,event}
```
`vyos_kernel_network_events_total` exact mapping (family `ipv4` from snmp/netstat, `ipv6` from snmp6, `all` for softnet):
| event | source field |
|---|---|
| `ip_in_discards` | snmp `Ip: InDiscards` / snmp6 `Ip6InDiscards` |
| `ip_frag_fails` | snmp `Ip: FragFails` / snmp6 `Ip6FragFails` |
| `tcp_retrans_segs` | snmp `Tcp: RetransSegs` |
| `tcp_timeouts` | netstat `TcpExt: TCPTimeouts` |
| `tcp_listen_overflows` | netstat `TcpExt: ListenOverflows` |
| `tcp_listen_drops` | netstat `TcpExt: ListenDrops` |
| `udp_rcvbuf_errors` | snmp `Udp: RcvbufErrors` / snmp6 `Udp6RcvbufErrors` |
| `udp_sndbuf_errors` | snmp `Udp: SndbufErrors` / snmp6 `Udp6SndbufErrors` |
| `softnet_dropped` | softnet_stat col 2 (hex), summed over CPUs |
| `softnet_time_squeeze` | softnet_stat col 3 (hex), summed over CPUs |

Interface scope: export counters only for physical/bond/vlan/pppoe interfaces (skip `lo`, `dum*`, `veth*`, `docker*`, `podman*`) to bound cardinality.
Observations/events (state-keyed):
- `wan_address_changed` — per WAN interface, keyed `interface|family`; also a standing `kind="address_change"` observation each complete snapshot per WAN interface with current address (allowed in observation payloads), `confidence=strong`.
- `default_route_changed` — keyed `family`; attributes prior/new gateway+interface.
- `pppoe_session_changed` — keyed `interface`; on up/down or uptime reset; attributes prior/new state.
Edges: missing pppoe unit (`LoadState=not-found`) → `vyos_pppoe_up 0`, no error. Missing snmp6 → skip ipv6 events, complete.

### 5.7 collectors/services.rs  (source_type `vyos_service`)
Ops: `systemctl_show` with the configured unit list (`services` + `optional_services`, single invocation, `--` then all units).
Parse `key=value` blocks separated by blank lines.
Metrics:
```text
vyos_service_up{service}          # ActiveState=active → 1 else 0; service label = unit name (config-bound, REQ §8.9)
vyos_service_failed{service}      # ActiveState=failed → 1
vyos_service_restarts_total{service}   # NRestarts
vyos_service_state_change_timestamp_seconds{service}  # ActiveEnterTimestampMonotonic anchored to boot time
vyos_service_expected{service}    # config-declared: 1 for units in `services`, 0 for units in `optional_services`
```
Expectation is declared by exporter configuration, not inferred from systemd LoadState — the operator lists a unit under `services` only when the corresponding VyOS feature is configured (REQ §8.9's configuration-awareness lives in the deployed config; an installed-but-unused unit goes under `optional_services` and never pages). Units from both lists are measured identically; alert gating on `expected` is Grafana's job.
Event: `service_state_changed` keyed `service`, on ActiveState transitions, attributes prior/new state.

### 5.8 collectors/suricata.rs  (source_type `vyos_suricata`)
Ops: `suricata_counters`, `suricata_ruleset_stats`, `suricata_iface_stat` (all suricatasc JSON: `{"message": {...}, "return": "OK"}`; `return != "OK"` → `command_failed`; each op independently optional — a missing one leaves its metrics absent, cycle `partial`), `suricata_eve_stat`.
Metrics (dotted counter path → metric const table in file):
```text
vyos_suricata_capture_packets_total        # capture.kernel_packets
vyos_suricata_capture_drops_total          # capture.kernel_drops
vyos_suricata_decoder_packets_total        # decoder.pkts
vyos_suricata_decoder_invalid_total        # decoder.invalid
vyos_suricata_uptime_seconds               # uptime
vyos_suricata_rules_loaded                 # detect.engines[0].rules_loaded
vyos_suricata_rules_failed
vyos_suricata_alerts_total                 # detect.alert
vyos_suricata_alert_queue_overflow_total   # detect.alert_queue_overflow
vyos_suricata_alerts_suppressed_total
vyos_suricata_flow_memuse_bytes            # flow.memuse
vyos_suricata_flow_memcap_events_total     # flow.memcap
vyos_suricata_emergency_mode_entered_total # flow.emerg_mode_entered
vyos_suricata_eve_last_write_timestamp_seconds  # from suricata_eve_stat mtime
vyos_suricata_rule_update_timestamp_seconds     # from ruleset-stats last-reload when exposed; absent otherwise
vyos_suricata_iface_packets_total{interface}    # from iface-stat; interface label = config value (bounded)
vyos_suricata_iface_drops_total{interface}
vyos_suricata_iface_invalid_checksums_total{interface}
```
`rules_loaded`/`rules_failed` come from `ruleset-stats` (authoritative), falling back to dump-counters paths when absent. Missing counter path → that metric absent (not 0). Recent capture-drop *ratio* and rule-update *age* are alerting-side PromQL expressions over these counters/timestamps (REQ §24.2), not exporter metrics — say so in docs/metrics.md.
Event: `suricata_ruleset_reloaded` keyed `""`, when rules_loaded or detect engine id changes; attributes prior/new counts.

### 5.9 collectors/router_info.rs  (source_type `vyos_router`)
Ops: `vyos_version_json`, `proc_uptime`, `config_boot`.
Metrics:
```text
vyos_system_info{version,release} 1        # from version.json (source-controlled bounded values)
vyos_system_boot_time_seconds              # now − /proc/uptime
vyos_config_revision_info{revision} 1      # revision = first 16 hex of sha256(config.boot bytes)
```
No `vyos_config_unsaved_changes` in v1 — no read-only detection source was validated; intentionally absent (REQ §8.11 "when detectable"). Documented in docs/metrics.md.
Event: `router_configuration_revision_changed` keyed `""`, attributes prior/new revision hash + config.boot mtime. Config content itself never stored, logged, or emitted.

### 5.10 collectors/dns.rs
Ops: `dns_forwarding_stats` (unverified op).
Metrics: `vyos_dns_cache_entries`, `vyos_dns_cache_limit`, `vyos_dns_cache_bytes`, plus `vyos_dns_queries_total{outcome}` (outcome = `answered|servfail|timeout` — only fields present in source; absent otherwise).
Edges: op `source_unavailable` (DNS forwarding unconfigured) → cycle result `source_unavailable`, no metrics; expected — log at `debug` after the first occurrence.

### 5.11 collectors/ntp.rs  (source_type `vyos_ntp`, collector name `time`)
Ops: `ntp_tracking`, `ntp_sources`.
Metrics:
```text
vyos_ntp_synchronized                       # tracking leap status != "Not synchronised"
vyos_ntp_stratum
vyos_ntp_system_offset_seconds
vyos_ntp_last_offset_seconds
vyos_ntp_rms_offset_seconds
vyos_ntp_root_delay_seconds
vyos_ntp_root_dispersion_seconds
vyos_ntp_frequency_error_ppm
vyos_ntp_skew_ppm
vyos_ntp_source_reachable{source_slot,selected}   # slot "0".."n-1" in source order; selected = "true"|"false"; value = reach register != 0
vyos_ntp_source_last_rx_seconds{source_slot}
```
Event: `ntp_sync_changed` keyed `""` on synchronized flip; attributes prior/new + stratum.

### 5.12 collectors/system.rs
Ops: `proc_meminfo`, `proc_loadavg`, `proc_uptime`, `Statvfs` per configured `persistent_filesystems` entry + the observations directory.
Metrics:
```text
vyos_memory_bytes{state}            # state = total|available|free|buffers|cached
vyos_load_average{window}           # window = 1m|5m|15m
vyos_uptime_seconds
vyos_filesystem_bytes{filesystem,state}   # state = size|free|available ; filesystem = configured mount path string
```
Only configured filesystems — squashfs exclusion by configuration, not detection (REQ §8.12; document in example config comment).

### 5.13 collectors/lldp.rs  (source_type `vyos_lldp`, default disabled)
Ops: `lldp_neighbors` (unverified op; lldpcli JSON shape: `{"lldp": {"interface": [...]}}`).
Metrics: `vyos_lldp_neighbors{interface}` (count only — identifiers stay in observations, REQ §8.13).
Observations: per neighbor `kind="topology"`, `confidence=strong`, interface set, attributes `{system_name, chassis_id, chassis_id_type, port_id, port_id_type, mgmt_address:Option}`; `mgmt_address` also copied to `ip_address` when present.
Events keyed `interface|chassis_id|port_id`: `lldp_neighbor_appeared`, `lldp_neighbor_changed` (system_name/port changed), `lldp_neighbor_disappeared`.

### Telemetry blind-spot events
`telemetry_blind_spot_started`/`_resolved` (REQ §10.1): implemented in the **scheduler** (runtime.rs), not a collector: when any collector's consecutive_failures crosses 3 → emit `started` (subject = collector name); on next success after that → `resolved`. Written as `source_type="vyos_exporter"` events through the shared writer (skipped when observations disabled). Attributes: `{collector, error_class, failures}`.

## Phase 6 — `check` command (check.rs)

`vyos-exporter check` runs read-only preflight and prints one line per check: `ok: <name>` / `FAIL: <name>: <reason>` / `skip: <name>: <reason>`; exit 0 iff no FAIL. Checks, in order (REQ §8.1):
1. `config` — parse + validate.
2. `state-directory` — exists or creatable-parent, writable by us. (Does NOT take the lock.)
3. `sources` — for every *enabled* collector, run each of its **unprivileged** ops with a 5 s timeout and confirm parseability (full parser run, results discarded). Privileged ops are access-probed only: `permission` result → `skip` with reason (sudo `-n` may legitimately fail off-router), not FAIL. File ops: read + parse.
4. `observation-directory` — when enabled: readable + writable probe (create/fsync/delete `check-probe.tmp` — staging suffix, excluded from OTel by contract). The probe is the ONLY mutation `check` ever performs; deletion is guaranteed on every path including errors (RAII guard removing the file on drop). `check` never creates directories.
5. `record-encoding` — encode a synthetic ObservationRecord + snapshot control record (with `observation_id`); verify single-line JSON round-trip and the 256 KiB cap logic.
6. `rotation-config` — suffixes distinct; `<dir>/quarantine` is either absent or a directory (do NOT create it).
7. `listener-config` — `TcpListener::bind` the configured address then drop it immediately (proves bindability without serving).
Explicitly does NOT: start collectors, write observations, acquire the process lock, or contact anything remote.
Tests: run `check` against FixtureRunner + tempdirs; assert exit codes, no `.ndjson` created, lock file untouched.

## Phase 7 — main.rs wiring + e2e integration tests

`main.rs`: parse CLI → load config → init tracing → build the explicit 2-worker runtime (Performance standards) → dispatch `run`/`check`/`version`. `run` constructs `SystemClock`, `ProductionRunner`, `Runtime::start`, awaits shutdown. Exit codes: 0 clean shutdown / check pass; 1 fatal startup or check FAIL; 2 usage.

Integration tests are FLAT files directly under `tests/` (Cargo only auto-discovers top-level files as test targets); shared harness in `tests/common/mod.rs` (`mod common;` in each). All use the lib + `fixtures` feature:
1. **e2e_metrics.rs** — full runtime with FixtureRunner (all fixtures present), ephemeral port (`listen = "127.0.0.1:0"`, expose `RuntimeHandle::local_addr()`), tempdir state+observations. Wait for readyz. Assert: `/metrics` contains expected series from every collector (spot-check ≥ 2 metrics per collector with exact label sets); `/healthz` 200; `/` contains version.
2. **e2e_observations.rs** — after one DHCP cycle: exactly N+1 lines in the sealed file (N leases + control record), every line parses, control record last, `status:"complete"`; observation ids stable across identical inputs (drive id derivation directly with fixed snapshot_id). Second cycle with one lease removed (swap fixture payload) ⇒ `dhcp_lease_disappeared`/`expired` event present in second file.
3. **e2e_isolation.rs** — `with_error("nft_vyos_filter", Permission)`: firewall cycle fails, `/metrics` still serves DHCP series, `collector_runs_total{collector="firewall",result="permission"}` increments, no firewall domain series present.
4. **e2e_shutdown.rs** — trigger shutdown mid-cycle (`with_delay`); assert clean exit within shutdown_timeout, no `*.tmp` left, readyz flips to 503 before exit.
5. **e2e_restart_no_phantom_events.rs** — fresh state dir (simulating restart), one complete DHCP cycle: zero transition events emitted despite non-empty lease set.
6. **e2e_emergency.rs** — tiny `emergency_max_bytes`, several cycles: oldest sealed file deleted, data-loss counter in `/metrics`, gap event record in the next sealed file.

## Phase 8 — Docs and example config

- `examples/vyos-exporter.toml` — full config with comments, matching §13 plus the added tables; comment on `persistent_filesystems` explaining squashfs exclusion.
- `docs/metrics.md` — every exported metric: name, type, labels + allowed values, source op, absence semantics. Include the §9.4 label prohibition verbatim. Note the intentional absence of `vyos_config_unsaved_changes`.
- `docs/observations.md` — NDJSON schema v1: both record types field-by-field, id derivation algorithm, filename format `<instance>-<unix_millis>-<snapshot_id>-<seq>.ndjson`, sealing/immutability/quarantine/emergency semantics, snapshot semantics (§10.5 restated as contract), event vocabulary table with per-event subject + attributes.
- `docs/otel-contract.md` — reference router-local Collector YAML implementing §10.2 exactly: `filelog/vyos_observations` receiver (include/exclude patterns using the suffixes, `storage: file_storage/vyos_observation_cursor`, `start_at: beginning`, `delete_after_read: true`, feature-gate note, `retry_on_failure {enabled: true, max_elapsed_time: 0}`, json parser + timestamp mapping, resource attributes incl. `log.source=vyos_observations`, and `max_log_size: 1MiB` with a note that the exporter caps encoded records at 256 KiB so entries are never split), isolated pipeline + OTLP/HTTP exporter with file-storage sending queue; plus central-Collector routing snippet. Mark as reference config owned by Aether.
- `docs/clickhouse.md` — the §10.3 logical tables verbatim + one example physical DDL (ingest table `ReplacingMergeTree(ingested_at)` ORDER BY `(source_type, observation_id)` with `ingested_at DateTime64(3) DEFAULT now64(3)` as the version column; snapshots `ReplacingMergeTree(ingested_at)` ORDER BY `snapshot_id`; state explicitly that ReplacingMergeTree dedupes only at merge time, so every example query uses `FINAL` — including the as-of query) + example as-of query (`ip_address = X AND valid_from <= T AND (valid_until IS NULL OR valid_until >= T)` ranked by the §11.1 precedence expressed as `multiIf` on source_type/confidence, `ORDER BY rank, observed_at DESC LIMIT 1`). Mark DDL as reference; Aether owns production DDL.
- `README.md` — what it is, build (`cargo build --release`/`nix build`), run, check, config pointer, contract docs pointers, fixture disclaimer, on-router validation deferral note.
- Update `CHANGELOG.md`.

## Phase 8.5 — OTel filelog + ClickHouse contract tests (REQ §18.3)

These prove the repo-owned delivery contracts against pinned real components. They live in `tests/contract/` as shell scripts driven by docker compose — linux-only, run by a dedicated CI job, never by `cargo test`.

1. `examples/seal_demo.rs` (cargo example, `--features fixtures`): runs one DHCP collector cycle against FixtureRunner and writes the sealed snapshot file(s) into a directory given as `argv[1]`. Deterministic input for both scripts.
2. `tests/contract/compose.yaml`: `otel/opentelemetry-collector-contrib:<pinned tag — latest stable at execution time, then frozen>` and `clickhouse/clickhouse-server:<pinned tag likewise>`.
3. `tests/contract/otel_filelog.sh`:
   - Renders the receiver config from `docs/otel-contract.md` with the ClickHouse exporter replaced by the `file` exporter (plus `file_storage` extension and the `filelog.allowFileDeletion` feature gate).
   - Runs `seal_demo` into the mounted observation dir; starts the collector.
   - Asserts: every NDJSON record appears in the file-exporter output with mapped timestamp and `log.source=vyos_observations` attributes; the sealed source file is deleted after consumption.
   - Restart case: seal TWO snapshot files, kill the collector after the first is consumed, restart with the same `file_storage` dir; assert the second file is consumed exactly once and nothing is re-emitted (offset persistence).
4. `tests/contract/clickhouse_replay.sh`:
   - Applies the DDL from `docs/clickhouse.md` verbatim.
   - Inserts `seal_demo`'s records TWICE via `clickhouse-client ... FORMAT JSONEachRow` (simulating ambiguous-delivery replay).
   - Asserts `SELECT count() FROM network_observations FINAL` equals the unique record count, and the as-of example query returns exactly one row for the fixture lease.
5. Each script exits non-zero on any failed assertion; both must pass in the `contract` CI job.

Scope narrowing (deliberate, stated in docs/otel-contract.md): receiver *refusal*-retry and persistent-sending-queue recovery through the central Collector chain require the full Aether deployment and remain deployment-time verification items — the scripts above cover parsing, offset persistence, restart, delete-after-read, and ClickHouse replay idempotency, which are the repo-owned halves of REQ §18.3.

## Phase 9 — Nix flake, CI, dependency policy

- `flake.nix`: inputs `nixpkgs`; outputs `packages.x86_64-linux.default` (and `.aarch64-darwin.default` for dev) via `rustPlatform.buildRustPackage` with `cargoLock.lockFile = ./Cargo.lock;`, `doCheck = true`; `devShells.default` with rustc/cargo/clippy/rustfmt. Commit `Cargo.lock` and `flake.lock`.
- `deny.toml` (cargo-deny): advisories deny; licenses allow `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`; `bans.multiple-versions = "warn"`.
- `.github/workflows/ci.yml`: on push/PR; jobs: `fmt` (`cargo fmt --check`), `clippy` (`cargo clippy --all-targets --all-features -- -D warnings`), `test` (`cargo test --all-features`), `deny` (`EmbarkStudios/cargo-deny-action`), `nix` (`DeterminateSystems/nix-installer-action` + `nix build .#packages.x86_64-linux.default`, ubuntu-latest); `contract` (ubuntu-latest: `cargo build --example seal_demo --features fixtures`, then `tests/contract/otel_filelog.sh` and `tests/contract/clickhouse_replay.sh`). Schema-compatibility (REQ §18.4): a unit test byte-compares a golden serialized record at `tests/fixtures/schema/record_v1.json` (bump requires deliberate golden update) — no extra CI job.

## Critical anchors (greenfield — requirement sections instead of code)

- `REQUIREMENTS.md` §8.1 — runtime/CLI contract (startup gates, watchdog, lock)
- `REQUIREMENTS.md` §9.2–9.4 — metric names and label policy (verbatim contract)
- `REQUIREMENTS.md` §10.1–10.5 — observation schema, sealing, event vocabulary, snapshot semantics
- `REQUIREMENTS.md` §16 — resource targets backing the Performance standards section
- `REQUIREMENTS.md` §24.1 — validated source commands (fixture shapes)

## Verification

All from repo root:
1. `cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-features` — green after every phase and at the end.
2. New-behavior checks (encoded as tests, runnable individually):
   - `cargo test --test e2e_metrics` — fixture-driven runtime serves domain metrics for all 14 collectors on an ephemeral listener.
   - `cargo test --test e2e_observations` — DHCP fixture authored with 3 leases ⇒ sealed file has exactly 4 lines; last line `"kind":"snapshot_complete"`, `"record_count":3`.
   - `cargo test --test e2e_isolation` — firewall permission failure leaves DHCP metrics served (acceptance #10).
   - `cargo test --test e2e_emergency` — emergency deletion increments `vyos_exporter_observation_data_loss_records_total` and next file contains an `observation_delivery_gap` event (acceptance #14).
3. Performance/resource spot checks (measured targets, against the RELEASE artifact):
   - `cargo build --release --features fixtures && ls -lh target/release/vyos-exporter` — stripped binary ≤ 15 MiB. Over target → inspect with `cargo bloat --release` mentality (largest deps/monomorphizations) and trim; the target is a measurement gate, not a guarantee.
   - Linux only (CI ubuntu runner or Linux host): `tests/contract/rss_smoke.sh` — start the release binary with a fixtures-mode config (all collectors enabled, 1 s intervals, tempdir paths), wait 60 s, read `VmRSS` from `/proc/<pid>/status` of the running process, assert < 30 MiB; then `curl` `/metrics` 100× and assert mean wall time < 10 ms. (External-process measurement — an in-test RSS read of a debug test binary measures the wrong thing.)
   - `cargo tree --duplicates` — investigate any duplicate major versions (bans warn in deny.toml).
   - fixtures-mode config: `run` accepts env `VYOS_EXPORTER_FIXTURES_DIR` ONLY when built with `--features fixtures` (swaps ProductionRunner for FixtureRunner rooted there); the feature is never enabled in release artifacts shipped to the router.
4. Contract checks (linux + docker): `tests/contract/otel_filelog.sh` and `tests/contract/clickhouse_replay.sh` pass (phase 8.5 assertions: delete-after-read, offset persistence across restart, replay-idempotent `count() ... FINAL`).
5. Manual smoke (host, no router): `cargo run -- check --config examples/vyos-exporter.toml` must fail *gracefully* (per-check FAIL/skip lines, exit 1 — no VyOS binaries present) — verifies check output formatting. `cargo run -- --version` prints the two-line format.
6. `nix build` (locally if nix installed; otherwise CI covers it).
7. On-router validation (soak, scrape-vs-CLI comparison, receiver refusal-retry and persistent-queue recovery through the central chain, systemd hardening) is deliberately deferred to deployment time and documented in README — requires the Aether environment.

## Assumptions & contingencies

- **No live router**: all fixtures hand-authored to §24.1-documented shapes. If a real capture later disagrees, only the parser + fixture for that op change; the operation table isolates paths. Accepted risk of full-scope implementation without hardware.
- **Sudo for privileged ops** (`nft`, `nat.py`, `suricatasc`): fixed `["sudo","-n"] + argv` prefix; Aether ships the sudoers rules. If deployment instead grants a capability/group, set the op's `privileged: false` — one-line change per op.
- **Kea access runs through the root-owned `kea-helper` binary** (REQ §12.2 forbids exporter-account socket access); Aether ships the sudoers rule and installs the helper alongside the exporter. If Aether instead grants a socket-group ACL scoped to reads, convert `kea_stats_v4` back to a direct `UnixJson` op — one table entry.
- **Derived transition events are at-least-once** (state persisted only after successful seal); exactly-once would require a WAL that REQ §10.4's deterministic-ID + downstream-idempotency design makes unnecessary.
- **Dependency versions are pinned by the committed `Cargo.lock` + `rust-toolchain.toml`** created in Phase 0; named crate API shapes may drift slightly by release — adapt at call sites, never change the design decision.
- **Contract-test narrowing**: refusal-retry and persistent-queue recovery through the central Collector chain are deployment-time checks (documented); the repo's contract scripts cover filelog parsing, offsets, restart, delete-after-read, and ClickHouse replay idempotency.
- **`vyos_config_unsaved_changes` omitted** in v1 (no validated read-only source). If `cli-shell-api sessionChanged` or an op_mode equivalent is confirmed usable, add as a new op + gauge in router_info.
- **Zone matrix** ships behind `zone_matrix=false` with an unverified chain-name prefix (`VZONE-`/`VZONE_`); enabling before validating real `nft --json` output yields empty series, not errors.
- **Unverified op paths** (`conntrack_stats` privilege, `dns_forwarding_stats`, `lldp_neighbors`, `vyos_version_json`, `suricata_eve_stat`): implement as written; on-router `vyos-exporter check` reports exactly which fail; each fix is confined to `src/sources/operations.rs` (+ fixture).
- **chrono over jiff**: chosen for exact `SecondsFormat::Millis` formatting and implementer familiarity; if the team later standardizes on `jiff`, the `Clock` trait and serializer helpers are the only touch points.
- **panic = "unwind" kept in release** deliberately (collector isolation via tokio task boundary); do not "optimize" to abort.
- **prometheus-client cached-snapshot Collector pattern**: if the crate's `collector::Collector` trait proves awkward for a family, still render via the custom-collector text path — re-registering/clearing regular metrics is NOT allowed; absence semantics are non-negotiable.
- **IPv6 DHCP, multi-router, VyOS HTTPS API**: out of scope per REQ §7.2/§12.1; do not scaffold for them.
