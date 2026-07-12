//! E2e isolation test: one collector fails, others still serve metrics.
//!
//! Errors are injected BEFORE runtime start to avoid the first-cycle race
//! where the firewall collector may complete one cycle before the error lands.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;
use vyos_exporter::sources::SourceError;

#[tokio::test]
async fn test_e2e_isolation_firewall_fails_dhcp_ok() {
    let fixtures = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let runner = Arc::new(vyos_exporter::sources::fixtures::FixtureRunner::new(
        fixtures,
    ));
    runner.with_error("nft_vyos_filter", SourceError::Permission("no sudo".into()));
    runner.with_error(
        "nft_vyos_filter6",
        SourceError::Permission("no sudo".into()),
    );

    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let obs_dir = tmp.path().join("observations");
    let config_str = format!(
        r#"[router]
instance = "test-gw"
state_directory = "{state_dir}"

[server]
listen = "127.0.0.1:0"
shutdown_timeout = "3s"

[observations]
directory = "{obs_dir}"

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.suricata]
interface = "eth0"
"#,
        state_dir = state_dir.display(),
        obs_dir = obs_dir.display(),
    );
    let mut config: vyos_exporter::config::Config = toml::from_str(&config_str).unwrap();
    config.post_process();

    let clock = Arc::new(vyos_exporter::clock::FakeClock::new(chrono::Utc::now()));
    let mut registry = prometheus_client::registry::Registry::default();
    let self_metrics = vyos_exporter::outputs::prometheus::SelfMetrics::new(&mut registry);

    // Build DHCP + firewall + conntrack directly (isolation test needs a small,
    // fixed set with pre-injected firewall errors).
    use vyos_exporter::collectors::{ConntrackCollector, DhcpCollector, FirewallCollector};
    let mut collectors: Vec<Arc<dyn vyos_exporter::collectors::Collector>> = Vec::new();
    let (c, r) = DhcpCollector::new(Duration::from_secs(30), Duration::from_secs(5));
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));
    let (c, r) = FirewallCollector::new(Duration::from_secs(30), Duration::from_secs(5));
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));
    let (c, r) = ConntrackCollector::new(Duration::from_secs(15), Duration::from_secs(5));
    registry.register_collector(Box::new(r));
    collectors.push(Arc::new(c));

    let handle = vyos_exporter::runtime::Runtime::start(
        config,
        runner.clone(),
        clock,
        collectors,
        registry,
        self_metrics,
    )
    .await
    .expect("runtime start");
    let addr = handle.local_addr();
    common::wait_for_ready(addr).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let m = common::scrape_metrics(addr).await;
        if m.contains("vyos_dhcp_pool_addresses") {
            assert!(
                !m.contains("vyos_firewall_rule_packets"),
                "firewall should be absent"
            );
            assert!(
                m.contains("vyos_exporter_collector_runs"),
                "self-metrics present"
            );
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("DHCP metrics never appeared in 45s");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    handle.shutdown();
    handle.wait().await;
}
