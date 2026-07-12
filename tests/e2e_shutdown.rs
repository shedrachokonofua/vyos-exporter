//! E2e shutdown test: trigger shutdown mid-cycle, assert clean exit.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

#[tokio::test]
async fn test_e2e_shutdown_clean_exit() {
    let rt = common::start_runtime("").await;
    let addr = rt.handle.local_addr();

    // Verify the server is up.
    let _ = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .expect("healthz before shutdown");

    // Trigger shutdown immediately.
    rt.handle.shutdown();

    // The wait should complete within the shutdown_timeout (3s).
    let wait_fut = rt.handle.wait();
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), wait_fut).await;
    assert!(result.is_ok(), "runtime did not shut down within 10s");

    // After shutdown, /healthz should be unreachable.
    let after = reqwest::get(format!("http://{addr}/healthz")).await;
    assert!(
        after.is_err(),
        "server should be unreachable after shutdown"
    );
}
