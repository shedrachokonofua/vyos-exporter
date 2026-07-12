//! E2e metrics test: full runtime with FixtureRunner, assert /metrics contains
//! expected series from multiple collectors, /healthz 200, / contains version.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

#[tokio::test]
async fn test_e2e_metrics_endpoints() {
    let rt = common::start_runtime("").await;
    let addr = rt.handle.local_addr();

    // /healthz returns 200.
    let healthz = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .expect("healthz");
    assert_eq!(healthz.status(), 200);

    // / contains version.
    let root = reqwest::get(format!("http://{addr}/"))
        .await
        .expect("root")
        .text()
        .await
        .expect("root body");
    assert!(
        root.contains("Version:"),
        "root page should contain version: {root}"
    );

    // Wait for first collection cycles across all intervals (15-60s).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(65);
    loop {
        let m = common::scrape_metrics(addr).await;
        if m.contains("vyos_conntrack_entries")
            && m.contains("vyos_dhcp_pool_addresses")
            && m.contains("vyos_memory_bytes")
            && m.contains("vyos_neighbor_entries")
            && m.contains("vyos_system_info")
            && m.contains("vyos_ntp_synchronized")
        {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("metrics never appeared in 65s");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let metrics = common::scrape_metrics(addr).await;

    // Conntrack: entries + limit.
    assert!(
        metrics.contains("vyos_conntrack_entries"),
        "conntrack entries missing"
    );
    assert!(
        metrics.contains("vyos_conntrack_limit"),
        "conntrack limit missing"
    );

    // DHCP: pool addresses.
    assert!(
        metrics.contains("vyos_dhcp_pool_addresses"),
        "dhcp pool addresses missing"
    );

    // System: memory + uptime.
    assert!(
        metrics.contains("vyos_memory_bytes"),
        "system memory missing"
    );

    // Neighbors: entries.
    assert!(
        metrics.contains("vyos_neighbor_entries"),
        "neighbors entries missing"
    );

    // Router info: system_info.
    assert!(
        metrics.contains("vyos_system_info"),
        "router_info system_info missing"
    );

    // NTP: synchronized.
    assert!(
        metrics.contains("vyos_ntp_synchronized"),
        "ntp synchronized missing"
    );

    // Self metrics: build_info + collector_runs.
    assert!(
        metrics.contains("vyos_exporter_build_info"),
        "build_info missing"
    );

    rt.handle.shutdown();
    rt.handle.wait().await;
}
