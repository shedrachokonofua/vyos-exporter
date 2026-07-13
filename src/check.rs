//! `vyos-exporter check` — read-only preflight checks.
//!
//! Prints `ok: <name>` / `FAIL: <name>: <reason>` / `skip: <name>: <reason>`
//! per check and returns 0 iff no FAIL. Does NOT start collectors, write
//! observations, acquire the lock, or contact anything remote (REQ §8.1).

use std::path::Path;
use std::time::Duration;

use chrono::Utc;

use crate::config::{Config, validate_config};
use crate::domain::observation::ObservationRecord;
use crate::sources::SourceError;

/// One check result line.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

/// Status of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Fail,
    Skip,
}

impl std::fmt::Display for CheckResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            CheckStatus::Ok => write!(f, "ok: {}", self.name),
            CheckStatus::Fail => write!(f, "FAIL: {}: {}", self.name, self.detail),
            CheckStatus::Skip => write!(f, "skip: {}: {}", self.name, self.detail),
        }
    }
}

const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Run all preflight checks against a config and source runner. Returns the
/// list of results; exit 0 iff no FAIL.
pub async fn run_checks(
    config_path: &Path,
    runner: &dyn crate::sources::SourceRunner,
) -> Vec<CheckResult> {
    let mut results = Vec::new();

    // 1. config — parse + validate.
    let config = match load_and_validate_config(config_path) {
        Ok(c) => {
            results.push(CheckResult {
                name: "config",
                status: CheckStatus::Ok,
                detail: String::new(),
            });
            c
        }
        Err(e) => {
            results.push(CheckResult {
                name: "config",
                status: CheckStatus::Fail,
                detail: e,
            });
            return results;
        }
    };

    // 2. state-directory — exists or creatable-parent, writable. No lock.
    check_state_directory(&config, &mut results);

    // 3. sources — run unprivileged ops and confirm parseability. Privileged
    //    ops are access-probed only; permission -> skip.
    check_sources(&config, runner, &mut results).await;

    // 4. observation-directory — create/fsync/delete probe (when enabled).
    check_observation_directory(&config, &mut results).await;

    // 5. record-encoding — encode a synthetic record + control; verify the
    //    256 KiB cap.
    check_record_encoding(&mut results);

    // 6. rotation-config — suffixes distinct; quarantine absent or a dir.
    check_rotation_config(&config, &mut results);

    // 7. listener-config — bind then drop.
    check_listener_config(&config, &mut results).await;

    results
}

fn load_and_validate_config(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
    let mut config: Config = toml::from_str(&text).map_err(|e| format!("config parse: {e}"))?;
    config.post_process();
    validate_config(&config).map_err(|e| e.to_string())?;
    Ok(config)
}

fn check_state_directory(config: &Config, results: &mut Vec<CheckResult>) {
    let dir = &config.router.state_directory;
    if dir.as_os_str().is_empty() {
        results.push(CheckResult {
            name: "state-directory",
            status: CheckStatus::Fail,
            detail: "state_directory is empty".to_string(),
        });
        return;
    }
    // Exists or parent creatable + writable.
    if dir.exists() {
        if try_write_probe(dir) {
            results.push(CheckResult {
                name: "state-directory",
                status: CheckStatus::Ok,
                detail: String::new(),
            });
        } else {
            results.push(CheckResult {
                name: "state-directory",
                status: CheckStatus::Fail,
                detail: format!("{} not writable", dir.display()),
            });
        }
    } else {
        let parent = dir.parent().unwrap_or_else(|| Path::new("/"));
        if parent.exists() && try_write_probe(parent) {
            results.push(CheckResult {
                name: "state-directory",
                status: CheckStatus::Ok,
                detail: format!("will create {}", dir.display()),
            });
        } else {
            results.push(CheckResult {
                name: "state-directory",
                status: CheckStatus::Fail,
                detail: format!("parent {} not writable", parent.display()),
            });
        }
    }
}

fn try_write_probe(dir: &Path) -> bool {
    let probe = dir.join(".check-write-probe");
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

async fn check_sources(
    _config: &Config,
    runner: &dyn crate::sources::SourceRunner,
    results: &mut Vec<CheckResult>,
) {
    use crate::sources::operations;

    // A representative set of unprivileged file/command ops to probe. In a
    // real router, every *enabled* collector's unprivileged ops are exercised;
    // for the preflight we probe the set that doesn't require sudo.
    let probes: &[(&'static str, &'static operations::Operation)] = &[
        ("proc_uptime", &operations::PROC_UPTIME),
        ("proc_meminfo", &operations::PROC_MEMINFO),
        ("proc_loadavg", &operations::PROC_LOADAVG),
        ("ip_neigh", &operations::IP_NEIGH),
        ("ip_link", &operations::IP_LINK),
        ("ip_addr", &operations::IP_ADDR),
    ];

    for (name, op) in probes {
        match runner.run(op, CHECK_TIMEOUT).await {
            Ok(_) => results.push(CheckResult {
                name,
                status: CheckStatus::Ok,
                detail: String::new(),
            }),
            Err(SourceError::Permission(_)) => results.push(CheckResult {
                name,
                status: CheckStatus::Skip,
                detail: "permission (sudo -n may fail off-router)".to_string(),
            }),
            Err(SourceError::NotFound(_)) => results.push(CheckResult {
                name,
                status: CheckStatus::Skip,
                detail: "not found (source may be unconfigured)".to_string(),
            }),
            Err(e) => results.push(CheckResult {
                name,
                status: CheckStatus::Fail,
                detail: e.to_string(),
            }),
        }
    }

    // Privileged ops: access-probe only. Permission -> skip, not FAIL.
    let priv_probes: &[(&'static str, &'static operations::Operation)] = &[
        ("kea_stats_v4", &operations::KEA_STATS_V4),
        ("nft_vyos_filter", &operations::NFT_VYOS_FILTER),
        ("nat_source_stats", &operations::NAT_SOURCE_STATS),
        ("dhcp_leases_v4", &operations::DHCP_LEASES_V4),
        ("dhcp_pools_v4", &operations::DHCP_POOLS_V4),
        ("dhcp_static_v4", &operations::DHCP_STATIC_V4),
        ("ntp_tracking", &operations::NTP_TRACKING),
        ("ntp_sources", &operations::NTP_SOURCES),
        ("conntrack_stats", &operations::CONNTRACK_STATS),
        ("dns_forwarding_stats", &operations::DNS_FORWARDING_STATS),
    ];
    for (name, op) in priv_probes {
        match runner.run(op, CHECK_TIMEOUT).await {
            Ok(_) | Err(SourceError::Permission(_)) => results.push(CheckResult {
                name,
                status: CheckStatus::Skip,
                detail: "privileged op (permission-probed)".to_string(),
            }),
            Err(SourceError::NotFound(_)) => results.push(CheckResult {
                name,
                status: CheckStatus::Skip,
                detail: "not found".to_string(),
            }),
            Err(e) => results.push(CheckResult {
                name,
                status: CheckStatus::Fail,
                detail: e.to_string(),
            }),
        }
    }
}

async fn check_observation_directory(config: &Config, results: &mut Vec<CheckResult>) {
    if !config.observations.enabled {
        results.push(CheckResult {
            name: "observation-directory",
            status: CheckStatus::Ok,
            detail: "observations disabled".to_string(),
        });
        return;
    }
    let dir = &config.observations.directory;
    if !dir.exists() {
        // The runtime create_dir_all's this directory at startup, so an absent
        // dir with a writable parent is not fatal — mirror the runtime gate and
        // check_state_directory instead of failing a valid deployment.
        let parent = dir.parent().unwrap_or_else(|| Path::new("/"));
        if parent.exists() && try_write_probe(parent) {
            results.push(CheckResult {
                name: "observation-directory",
                status: CheckStatus::Ok,
                detail: format!("will create {}", dir.display()),
            });
        } else {
            results.push(CheckResult {
                name: "observation-directory",
                status: CheckStatus::Fail,
                detail: format!("parent {} not writable", parent.display()),
            });
        }
        return;
    }
    // Probe: create/fsync/delete check-probe{staging_suffix}. RAII guard ensures
    // deletion. The staging suffix ensures any leftover probe is swept by the
    // runtime's staging-recovery quarantine sweep on the next startup.
    let probe = dir.join(format!("check-probe{}", config.observations.staging_suffix));
    let guard = ProbeGuard::new(&probe);
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(mut f) => {
            use std::io::Write;
            if f.write_all(b"probe").is_err() || f.sync_all().is_err() {
                results.push(CheckResult {
                    name: "observation-directory",
                    status: CheckStatus::Fail,
                    detail: "probe write/fsync failed".to_string(),
                });
            } else {
                results.push(CheckResult {
                    name: "observation-directory",
                    status: CheckStatus::Ok,
                    detail: String::new(),
                });
            }
        }
        Err(e) => {
            results.push(CheckResult {
                name: "observation-directory",
                status: CheckStatus::Fail,
                detail: format!("probe create failed: {e}"),
            });
        }
    }
    drop(guard);
}

/// RAII guard that removes the probe file on drop, guaranteeing cleanup on
/// every path including errors.
struct ProbeGuard {
    path: std::path::PathBuf,
}

impl ProbeGuard {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn check_record_encoding(results: &mut Vec<CheckResult>) {
    // Encode a synthetic ObservationRecord + control; verify single-line JSON
    // and the 256 KiB cap.
    let now = Utc::now();
    let record = ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id: "a".repeat(32),
        snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
        source_instance: "check".into(),
        source_type: "vyos_exporter",
        kind: "event",
        event: Some("synthetic"),
        ip_address: None,
        mac_address: None,
        hostname: None,
        interface: None,
        network_segment: None,
        pool: None,
        state: None,
        valid_from: now,
        valid_until: None,
        confidence: "authoritative".to_string(),
        attributes: serde_json::Map::new(),
    };

    let json = match serde_json::to_vec(&record) {
        Ok(b) => b,
        Err(e) => {
            results.push(CheckResult {
                name: "record-encoding",
                status: CheckStatus::Fail,
                detail: format!("encode failed: {e}"),
            });
            return;
        }
    };

    // Verify single-line (no embedded newlines).
    if json.contains(&b'\n') {
        results.push(CheckResult {
            name: "record-encoding",
            status: CheckStatus::Fail,
            detail: "encoded record contains a newline".to_string(),
        });
        return;
    }

    // Verify round-trip parse.
    if serde_json::from_slice::<serde_json::Value>(&json).is_err() {
        results.push(CheckResult {
            name: "record-encoding",
            status: CheckStatus::Fail,
            detail: "encoded record does not round-trip".to_string(),
        });
        return;
    }

    // Verify the 256 KiB cap: a line of exactly 262_144 bytes + newline = reject.
    if json.len() + 1 > 262_144 {
        results.push(CheckResult {
            name: "record-encoding",
            status: CheckStatus::Fail,
            detail: format!("encoded record {} + newline exceeds 256 KiB", json.len()),
        });
        return;
    }

    results.push(CheckResult {
        name: "record-encoding",
        status: CheckStatus::Ok,
        detail: String::new(),
    });
}

fn check_rotation_config(config: &Config, results: &mut Vec<CheckResult>) {
    let staging = &config.observations.staging_suffix;
    let sealed = &config.observations.sealed_suffix;
    if staging.ends_with(sealed.as_str()) || sealed.ends_with(staging.as_str()) {
        results.push(CheckResult {
            name: "rotation-config",
            status: CheckStatus::Fail,
            detail: "staging and sealed suffixes overlap".to_string(),
        });
        return;
    }

    // quarantine must be absent or a directory inside the observations dir
    // (the runtime creates it at dir.join("quarantine"); do NOT create it here).
    if config.observations.enabled {
        let q = config.observations.directory.join("quarantine");
        if q.exists() && !q.is_dir() {
            results.push(CheckResult {
                name: "rotation-config",
                status: CheckStatus::Fail,
                detail: "quarantine exists but is not a directory".to_string(),
            });
            return;
        }
    }

    results.push(CheckResult {
        name: "rotation-config",
        status: CheckStatus::Ok,
        detail: String::new(),
    });
}

async fn check_listener_config(config: &Config, results: &mut Vec<CheckResult>) {
    let addr = config.server.listen;
    match tokio::net::TcpListener::bind(addr).await {
        Ok(_) => results.push(CheckResult {
            name: "listener-config",
            status: CheckStatus::Ok,
            detail: String::new(),
        }),
        Err(e) => results.push(CheckResult {
            name: "listener-config",
            status: CheckStatus::Fail,
            detail: format!("bind {addr} failed: {e}"),
        }),
    }
}

/// Returns true if all checks passed (no FAIL).
pub fn all_ok(results: &[CheckResult]) -> bool {
    results.iter().all(|r| r.status != CheckStatus::Fail)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::sources::fixtures::FixtureRunner;
    use std::path::PathBuf;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn valid_config(state_dir: &Path, obs_dir: Option<&Path>, listen: &str) -> String {
        let obs_block = match obs_dir {
            Some(d) => format!("\n[observations]\ndirectory = \"{}\"\n", d.display()),
            None => String::new(),
        };
        format!(
            r#"[router]
instance = "gateway-1"
state_directory = "{}"

[server]
listen = "{listen}"
{obs_block}
[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"

[collectors.services]
services = ["vyos-firewall.service"]
"#,
            state_dir.display()
        )
    }
    #[tokio::test]
    async fn test_check_all_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let obs_dir = tmp.path().join("obs");
        std::fs::create_dir_all(&obs_dir).unwrap();
        let config_path = tmp.path().join("config.toml");
        std::fs::write(
            &config_path,
            valid_config(&state_dir, Some(&obs_dir), "127.0.0.1:0"),
        )
        .unwrap();

        let runner = FixtureRunner::new(fixtures_dir());
        let results = run_checks(&config_path, &runner).await;
        assert!(all_ok(&results), "failures: {results:?}");
        // No observation file created.
        assert!(!obs_dir.join("check-probe.tmp").exists());
    }

    #[tokio::test]
    async fn test_check_absent_obs_dir_passes_like_runtime() {
        // The runtime create_dir_all's the observation directory at startup, so
        // an absent dir with a writable parent must NOT fail the check.
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let obs_dir = tmp.path().join("obs-not-yet"); // does not exist
        let config_path = tmp.path().join("config.toml");
        std::fs::write(
            &config_path,
            valid_config(&state_dir, Some(&obs_dir), "127.0.0.1:0"),
        )
        .unwrap();

        let runner = FixtureRunner::new(fixtures_dir());
        let results = run_checks(&config_path, &runner).await;
        let obs = results
            .iter()
            .find(|r| r.name == "observation-directory")
            .expect("observation-directory check present");
        assert_eq!(obs.status, CheckStatus::Ok, "detail: {}", obs.detail);
        assert!(obs.detail.contains("will create"));
        // The check must not have created the directory.
        assert!(!obs_dir.exists());
    }

    #[tokio::test]
    async fn test_check_bad_config_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("bad.toml");
        std::fs::write(&config_path, "not valid toml {{{").unwrap();
        let runner = FixtureRunner::new(fixtures_dir());
        let results = run_checks(&config_path, &runner).await;
        assert!(!all_ok(&results));
        assert_eq!(results[0].name, "config");
        assert_eq!(results[0].status, CheckStatus::Fail);
    }

    #[tokio::test]
    async fn test_check_no_ndjson_created() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let obs_dir = tmp.path().join("obs");
        std::fs::create_dir_all(&obs_dir).unwrap();
        let config_path = tmp.path().join("config.toml");
        std::fs::write(
            &config_path,
            valid_config(&state_dir, Some(&obs_dir), "127.0.0.1:0"),
        )
        .unwrap();

        let runner = FixtureRunner::new(fixtures_dir());
        let _ = run_checks(&config_path, &runner).await;
        // No .ndjson files in the observation directory.
        let ndjson_count = std::fs::read_dir(&obs_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension() == Some(std::ffi::OsStr::new("ndjson")))
            .count();
        assert_eq!(ndjson_count, 0);
    }

    #[tokio::test]
    async fn test_check_lock_not_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let obs_dir = tmp.path().join("obs");
        std::fs::create_dir_all(&obs_dir).unwrap();
        let config_path = tmp.path().join("config.toml");
        std::fs::write(
            &config_path,
            valid_config(&state_dir, Some(&obs_dir), "127.0.0.1:0"),
        )
        .unwrap();

        let runner = FixtureRunner::new(fixtures_dir());
        let _ = run_checks(&config_path, &runner).await;
        // No lock file.
        assert!(!state_dir.join("lock").exists());
    }

    #[tokio::test]
    async fn test_check_skip_probes_with_no_fixtures() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let obs_dir = tmp.path().join("obs");
        std::fs::create_dir_all(&obs_dir).unwrap();
        // Use a directory with no fixtures so source ops return NotFound -> skip.
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let runner = FixtureRunner::new(empty);
        let config_path = tmp.path().join("config.toml");
        std::fs::write(
            &config_path,
            valid_config(&state_dir, Some(&obs_dir), "127.0.0.1:0"),
        )
        .unwrap();

        let results = run_checks(&config_path, &runner).await;
        // Config must pass (otherwise source probes never run).
        assert_eq!(
            results[0].name, "config",
            "config check should pass, got {results:?}"
        );
        assert_eq!(results[0].status, CheckStatus::Ok);
        // Source probes should be skip (NotFound), not FAIL.
        let source_results: Vec<_> = results
            .iter()
            .filter(|r| r.name.contains('_') && r.name != "record-encoding")
            .collect();
        assert!(
            !source_results.is_empty()
                && source_results.iter().all(|r| r.status == CheckStatus::Skip),
            "expected all skips, got {source_results:?}"
        );
    }

    #[test]
    fn test_result_display() {
        let ok = CheckResult {
            name: "config",
            status: CheckStatus::Ok,
            detail: String::new(),
        };
        assert_eq!(format!("{ok}"), "ok: config");

        let fail = CheckResult {
            name: "config",
            status: CheckStatus::Fail,
            detail: "bad".to_string(),
        };
        assert_eq!(format!("{fail}"), "FAIL: config: bad");

        let skip = CheckResult {
            name: "config",
            status: CheckStatus::Skip,
            detail: "reason".to_string(),
        };
        assert_eq!(format!("{skip}"), "skip: config: reason");
    }
}
