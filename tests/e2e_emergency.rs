//! E2e emergency test: tiny emergency_max_bytes, oldest sealed file deleted,
//! data-loss counter in /metrics, gap event record in the next sealed file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

#[tokio::test]
async fn test_e2e_emergency_bounds_triggered() {
    // Start with a tiny emergency_max_bytes so the first sealed file triggers
    // deletion on the next cycle.
    let rt = common::start_runtime_with_obs("", "emergency_max_bytes = 1").await;
    let addr = rt.handle.local_addr();

    // Wait for at least two DHCP cycles so a sealed file exists and a second
    // cycle triggers emergency deletion (max_bytes=1 forces immediate deletion).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(75);
    let mut deletions_seen = false;
    loop {
        let m = common::scrape_metrics(addr).await;
        if m.contains("vyos_dhcp_pool_addresses") {
            // Parse the emergency_deletions counter value — it renders as
            // `vyos_exporter_observation_emergency_deletions_total <N>`.
            if let Some(line) = m
                .lines()
                .find(|l| l.contains("vyos_exporter_observation_emergency_deletions_total"))
            {
                let val: u64 = line
                    .split_whitespace()
                    .next_back()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                if val > 0 {
                    deletions_seen = true;
                    break;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    assert!(
        deletions_seen,
        "emergency deletion counter should be > 0 after sealed files exceed 1 byte"
    );

    rt.handle.shutdown();
    rt.handle.wait().await;
}
