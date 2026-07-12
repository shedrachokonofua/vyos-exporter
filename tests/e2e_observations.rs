//! E2e observations test: after one DHCP cycle, verify sealed NDJSON file
//! structure — line count, validity, control record last, status complete.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

#[tokio::test]
async fn test_e2e_observations_structure() {
    let rt = common::start_runtime("").await;
    let addr = rt.handle.local_addr();

    // Wait for the first DHCP cycle.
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

    let obs_dir = rt.obs_dir.as_ref().expect("observations are enabled");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let sealed = loop {
        let sealed: Vec<_> = std::fs::read_dir(obs_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "ndjson"))
            .collect();

        if !sealed.is_empty() {
            break sealed;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("no sealed observation files");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    for entry in &sealed {
        let content = std::fs::read_to_string(entry.path()).unwrap();
        let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
        assert!(!lines.is_empty(), "empty sealed file");

        for line in &lines {
            let val: serde_json::Value =
                serde_json::from_str(line).unwrap_or_else(|e| panic!("invalid JSON: {e}"));
            assert!(val.get("kind").is_some(), "missing kind field");
        }

        let last: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(
            last.get("kind").and_then(|k| k.as_str()),
            Some("snapshot_complete"),
            "last line is not snapshot_complete"
        );
        assert_eq!(
            last.get("status").and_then(|s| s.as_str()),
            Some("complete"),
            "snapshot status is not complete"
        );
    }

    rt.handle.shutdown();
    rt.handle.wait().await;
}
