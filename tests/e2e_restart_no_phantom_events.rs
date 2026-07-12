//! E2e restart test: fresh state dir, one complete DHCP cycle, zero phantom events.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

#[tokio::test]
async fn test_e2e_restart_no_phantom_events() {
    let rt = common::start_runtime("").await;
    let addr = rt.handle.local_addr();

    // Wait for at least one DHCP cycle to complete.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let m = common::scrape_metrics(addr).await;
        if m.contains("vyos_dhcp_pool_addresses") {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("DHCP metrics never appeared");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    // Check the observations directory for sealed files.
    if let Some(ref obs_dir) = rt.obs_dir {
        let entries: Vec<_> = std::fs::read_dir(obs_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "ndjson"))
            .collect();

        // At least one sealed file should exist.
        assert!(!entries.is_empty(), "no sealed observation files found");

        // None of the sealed files should contain phantom transition events
        // (appeared/disappeared) on a fresh restart with no prior state.
        for entry in &entries {
            let content = std::fs::read_to_string(entry.path()).unwrap();
            assert!(
                !content.contains("dhcp_lease_started"),
                "phantom dhcp_lease_started event in fresh-state cycle: {}",
                entry.path().display()
            );
            assert!(
                !content.contains("device_neighbor_appeared"),
                "phantom device_neighbor_appeared event in fresh-state cycle"
            );
        }
    }

    rt.handle.shutdown();
    rt.handle.wait().await;
}
