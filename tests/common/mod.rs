//! Shared e2e test harness for integration tests.
//!
//! Constructs a runtime with FixtureRunner, ephemeral port, tempdir state +
//! observations, and provides helpers for scraping the HTTP endpoints.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use prometheus_client::registry::Registry;
use vyos_exporter::clock::FakeClock;
use vyos_exporter::collectors::*;
use vyos_exporter::config::Config;
use vyos_exporter::outputs::prometheus::SelfMetrics;
use vyos_exporter::runtime::{Runtime, RuntimeHandle};
use vyos_exporter::sources::fixtures::FixtureRunner;

/// A test runtime with a live HTTP listener on an ephemeral port.
pub struct TestRuntime {
    pub handle: RuntimeHandle,
    pub runner: Arc<FixtureRunner>,
    pub state_dir: PathBuf,
    pub obs_dir: Option<PathBuf>,
    _tmp: tempfile::TempDir,
}

/// Builds a test runtime with all collectors enabled and FixtureRunner pointing
/// at the repo's `tests/fixtures` directory.
pub async fn start_runtime(config_overrides: &str) -> TestRuntime {
    start_runtime_with_obs(config_overrides, "").await
}

/// Like start_runtime but also injects extra key=value lines into the
/// [observations] table (e.g. emergency_max_bytes = 1).
pub async fn start_runtime_with_obs(config_overrides: &str, obs_overrides: &str) -> TestRuntime {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let obs_dir = tmp.path().join("observations");

    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");

    let config_str = format!(
        r#"[router]
instance = "test-gw"
state_directory = "{state_dir}"

[server]
listen = "127.0.0.1:0"
shutdown_timeout = "3s"

[observations]
directory = "{obs_dir}"
{obs_overrides}

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.suricata]
interface = "eth0"
{config_overrides}
"#,
        state_dir = state_dir.display(),
        obs_dir = obs_dir.display(),
        obs_overrides = obs_overrides,
    );

    let mut config: Config = toml::from_str(&config_str).unwrap();
    config.post_process();

    let runner = Arc::new(FixtureRunner::new(fixtures));
    let clock = Arc::new(FakeClock::new(chrono::Utc::now()));

    let mut registry = Registry::default();
    let self_metrics = SelfMetrics::new(&mut registry);

    let mut collectors: Vec<Arc<dyn vyos_exporter::collectors::Collector>> = Vec::new();

    let (c, r) = ConntrackCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = NatCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = SystemCollector::new(config.collectors.system.persistent_filesystems.clone());
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = DnsCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = RouterInfoCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = NeighborsCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = FirewallCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = ServicesCollector::new(
        config.collectors.services.services.clone(),
        config.collectors.services.optional_services.clone(),
    );
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = SuricataCollector::new(vec![config.collectors.suricata.interface.clone()]);
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = NtpCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = LldpCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = DhcpCollector::new();
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let (c, r) = ConnectivityCollector::new(config.collectors.connectivity.wan_interfaces.clone());
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let handle = Runtime::start(
        config,
        runner.clone(),
        clock,
        collectors,
        registry,
        self_metrics,
    )
    .await
    .expect("runtime start");

    // Wait for readyz.
    wait_for_ready(handle.local_addr()).await;

    TestRuntime {
        handle,
        runner,
        state_dir,
        obs_dir: Some(obs_dir),
        _tmp: tmp,
    }
}

/// Polls /readyz until it returns 200 or times out.
pub async fn wait_for_ready(addr: std::net::SocketAddr) {
    let url = format!("http://{addr}/readyz");
    for _ in 0..50 {
        if reqwest::get(&url)
            .await
            .is_ok_and(|resp| resp.status() == 200)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Fetches /metrics and returns the text body.
pub async fn scrape_metrics(addr: std::net::SocketAddr) -> String {
    let url = format!("http://{addr}/metrics");
    reqwest::get(&url)
        .await
        .expect("metrics scrape")
        .text()
        .await
        .expect("metrics body")
}
