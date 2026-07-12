//! Deterministic seal demo — runs one DHCP collector cycle against
//! FixtureRunner and writes sealed NDJSON into a directory given as argv[1].
//!
//! Usage: `cargo run --example seal_demo --features fixtures -- <output_dir>`
//!
//! Produces deterministic observation files for contract test scripts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use prometheus_client::registry::Registry;
use vyos_exporter::clock::FakeClock;
use vyos_exporter::collectors::DhcpCollector;
use vyos_exporter::config::Config;
use vyos_exporter::outputs::prometheus::SelfMetrics;
use vyos_exporter::runtime::Runtime;

fn main() {
    let output_dir = std::env::args()
        .nth(1)
        .expect("Usage: seal_demo <output_dir>");

    let output_path = PathBuf::from(&output_dir);
    std::fs::create_dir_all(&output_path).expect("create output dir");

    let state_dir = output_path.join("state");
    std::fs::create_dir_all(&state_dir).expect("create state dir");

    let config_str = format!(
        r#"[router]
instance = "seal-demo"
state_directory = "{state}"

[server]
listen = "127.0.0.1:0"

[observations]
directory = "{obs}"

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.suricata]
interface = "eth0"
"#,
        state = state_dir.display(),
        obs = output_path.display(),
    );

    let mut config: Config = toml::from_str(&config_str).expect("parse config");
    config.post_process();

    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let runner = Arc::new(vyos_exporter::sources::fixtures::FixtureRunner::new(
        fixtures,
    ));
    let clock = Arc::new(FakeClock::new(Utc::now()));

    let mut registry = Registry::default();
    let self_metrics = SelfMetrics::new(&mut registry);

    let (collector, _render) = DhcpCollector::new(
        std::time::Duration::from_secs(30),
        std::time::Duration::from_secs(5),
    );
    let collectors: Vec<Arc<dyn vyos_exporter::collectors::Collector>> = vec![Arc::new(collector)];

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    rt.block_on(async {
        let handle = Runtime::start(config, runner, clock, collectors, registry, self_metrics)
            .await
            .expect("runtime start");

        tokio::time::sleep(std::time::Duration::from_secs(35)).await;

        handle.shutdown();
        handle.wait().await;
    });

    eprintln!("Sealed NDJSON files written to {output_dir}");
}
