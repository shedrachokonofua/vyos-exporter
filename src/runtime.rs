//! Runtime supervisor and startup gates execution.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::clock::Clock;
use crate::collectors::{Collector, CollectorCtx};
use crate::config::Config;
use crate::domain::snapshot::{SnapshotMeta, SnapshotStatus};
use crate::error::ErrorClass;
use crate::outputs::http::{HttpState, run_server};
use crate::outputs::observations::DeliveryHandle;
use crate::outputs::prometheus::SelfMetrics;
use crate::outputs::state_store::StateStore;
use crate::sources::SourceRunner;

/// Restricts a directory to owner-only access (mode 0700) on Unix, so sealed
/// observation files (which may contain lease/topology data) are never
/// world-readable regardless of the process umask. No-op on non-Unix.
fn set_dir_private(dir: &std::path::Path) -> Result<(), RuntimeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| RuntimeError::Io(format!("set {} mode 0700: {e}", dir.display())))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Errors that can occur during runtime startup or execution.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("Another instance holds the lock")]
    LockConflict,

    #[error("Configuration validation failed: {0}")]
    Config(String),

    #[error("I/O error: {0}")]
    Io(String),

    #[error("Local source probe failed: {0}")]
    SourceProbeFailed(String),

    #[error("HTTP listener bind failed: {0}")]
    HttpBindFailed(String),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl RuntimeError {
    /// Maps the runtime error to the bounded ErrorClass vocabulary.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::LockConflict => ErrorClass::Permission,
            Self::Config(_) => ErrorClass::Internal,
            Self::Io(_) => ErrorClass::Io,
            Self::SourceProbeFailed(_) => ErrorClass::SourceUnavailable,
            Self::HttpBindFailed(_) => ErrorClass::Io,
            Self::Internal(_) => ErrorClass::Internal,
        }
    }
}

/// Handle to control and monitor the active runtime.
pub struct RuntimeHandle {
    pub local_addr: SocketAddr,
    pub shutdown_tx: watch::Sender<bool>,
    pub supervisor: JoinHandle<()>,
    pub _lock: Option<File>,
}

impl RuntimeHandle {
    /// Returns the bound local address of the HTTP server.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Triggers a graceful shutdown.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Awaits the supervisor task completion.
    pub async fn wait(self) {
        let _ = self.supervisor.await;
    }
}

/// The runtime supervisor managing the exporter lifecycle.
pub struct Runtime;

impl Runtime {
    /// Starts the exporter runtime, executing startup gates 1-8.
    pub async fn start(
        config: Config,
        runner: Arc<dyn SourceRunner>,
        clock: Arc<dyn Clock>,
        collectors: Vec<Arc<dyn Collector>>,
        registry: prometheus_client::registry::Registry,
        self_metrics: SelfMetrics,
    ) -> Result<RuntimeHandle, RuntimeError> {
        let state_dir = &config.router.state_directory;

        // Gate 2: Create state directory and state_directory/state/ if missing (0700)
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder
                .create(state_dir)
                .map_err(|e| RuntimeError::Io(e.to_string()))?;
            builder
                .create(state_dir.join("state"))
                .map_err(|e| RuntimeError::Io(e.to_string()))?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(state_dir).map_err(|e| RuntimeError::Io(e.to_string()))?;
            fs::create_dir_all(state_dir.join("state"))
                .map_err(|e| RuntimeError::Io(e.to_string()))?;
        }

        // Gate 3: Process lock using flock on lock_file
        let lock_path = state_dir.join("lock");
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| RuntimeError::Io(e.to_string()))?;

        #[cfg(unix)]
        let lock_handle = {
            rustix::fs::flock(
                &lock_file,
                rustix::fs::FlockOperation::NonBlockingLockExclusive,
            )
            .map_err(|_| RuntimeError::LockConflict)?;
            Some(lock_file)
        };
        #[cfg(not(unix))]
        let lock_handle = {
            let _ = lock_file;
            None
        };

        // Gate 4: If observations enabled: verify directory writable, run staging recovery, and spawn delivery writer actor
        let (delivery_tx, delivery_rx) = tokio::sync::mpsc::channel(16);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let delivery_actor_handle = if config.observations.enabled {
            let dir = &config.observations.directory;
            fs::create_dir_all(dir).map_err(|e| RuntimeError::Io(e.to_string()))?;
            set_dir_private(dir)?;

            // Directory writability validation probe
            let probe_name = format!("write-probe{}", config.observations.staging_suffix);
            let probe_path = dir.join(&probe_name);
            let probe_file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&probe_path)
                .map_err(|e| {
                    RuntimeError::Io(format!("Observation directory write check failed: {e}"))
                })?;
            probe_file
                .sync_all()
                .map_err(|e| RuntimeError::Io(e.to_string()))?;
            drop(probe_file);
            fs::remove_file(&probe_path).map_err(|e| RuntimeError::Io(e.to_string()))?;

            // Create quarantine folder
            let quarantine_dir = dir.join("quarantine");
            fs::create_dir_all(&quarantine_dir).map_err(|e| RuntimeError::Io(e.to_string()))?;
            set_dir_private(&quarantine_dir)?;

            // Staging recovery: Move existing *.tmp files to quarantine/
            if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    let is_file = path.is_file();
                    let matches_suffix = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|name| name.ends_with(&config.observations.staging_suffix))
                        .unwrap_or(false);
                    if is_file && matches_suffix {
                        let dest = quarantine_dir.join(entry.file_name());
                        if let Err(e) = tokio::fs::rename(&path, &dest).await {
                            warn!("Failed to quarantine staging file {}: {e}", path.display());
                        } else {
                            warn!("Quarantined orphaned staging file: {}", path.display());
                            self_metrics.observation_staging_quarantined.inc();
                        }
                    }
                }
            }

            let actor_dir = dir.clone();
            let staging = config.observations.staging_suffix.clone();
            let sealed = config.observations.sealed_suffix.clone();
            let actor_metrics = self_metrics.clone();
            let max_bytes = config.observations.emergency_max_bytes;
            let max_age = config.observations.emergency_max_age;
            let max_records = config.observations.max_records_per_file;

            let handle = tokio::spawn(async move {
                crate::outputs::delivery_files::run_delivery_actor(
                    delivery_rx,
                    actor_dir,
                    staging,
                    sealed,
                    actor_metrics,
                    max_bytes,
                    max_age,
                    max_records,
                )
                .await;
            });
            Some(handle)
        } else {
            None
        };

        let delivery_handle = if config.observations.enabled {
            Some(DeliveryHandle::new(
                delivery_tx,
                config.observations.max_open_duration,
            ))
        } else {
            None
        };

        // Gate 5: Bind the HTTP listener - do NOT spawn the serve task yet.
        let listener = TcpListener::bind(config.server.listen)
            .await
            .map_err(|e| RuntimeError::HttpBindFailed(e.to_string()))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| RuntimeError::Io(e.to_string()))?;

        // Gate 6: Probe one cheap unprivileged op (proc_uptime) to prove local source access
        let probe_fut = runner.run(
            &crate::sources::operations::PROC_UPTIME,
            Duration::from_secs(2),
        );
        if let Err(e) = probe_fut.await {
            return Err(RuntimeError::SourceProbeFailed(format!(
                "Local source probe failed (proc_uptime): {e}"
            )));
        }

        // Gate 7: Spawn tasks now that all fallible gates passed
        let ready = Arc::new(AtomicBool::new(true));
        let size_hint = Arc::new(AtomicUsize::new(0));

        // Spawn HTTP server task
        let http_state = HttpState {
            registry: Arc::new(registry),
            ready: ready.clone(),
            size_hint,
        };
        let http_shutdown_rx = shutdown_rx.clone();
        let mut http_handle = tokio::spawn(async move {
            if let Err(e) = run_server(listener, http_state, http_shutdown_rx).await {
                error!("HTTP server exited with error: {e}");
            }
        });

        // Spawn one task per enabled collector
        let mut collector_set = tokio::task::JoinSet::new();
        let state_store = Arc::new(StateStore::new(state_dir.join("state")));
        let instance: Arc<str> = config.router.instance.clone().into();

        let collector_ctx = CollectorCtx {
            runner,
            clock,
            observations: delivery_handle,
            state: state_store,
            self_metrics: self_metrics.clone(),
            instance,
        };

        for col in collectors {
            collector_set.spawn(run_collector(
                col,
                collector_ctx.clone(),
                shutdown_rx.clone(),
            ));
        }

        // Supervisor drops its main copy of context so it doesn't hold an active sender clone
        drop(collector_ctx);

        // Gate 8: Set ready flag, sd_notify(READY=1) + STATUS=running
        let _ = sd_notify::notify(
            false,
            &[
                sd_notify::NotifyState::Ready,
                sd_notify::NotifyState::Status("running"),
            ],
        );

        let shutdown_timeout = config.server.shutdown_timeout;
        let supervisor_shutdown_tx = shutdown_tx.clone();

        // Spawn supervisor loop
        let supervisor = tokio::spawn(async move {
            let mut shutdown_watch = shutdown_rx.clone();

            let watchdog_usec = env::var("WATCHDOG_USEC")
                .ok()
                .and_then(|s| s.parse::<u64>().ok());

            let mut watchdog_interval = watchdog_usec.map(|usec| {
                let dur = Duration::from_micros(usec / 2);
                tokio::time::interval(dur)
            });

            #[cfg(unix)]
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            #[cfg(unix)]
            let mut sigint =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

            loop {
                // Include HTTP server + delivery actor liveness in watchdog
                // verification: if the metrics endpoint dies the exporter is
                // useless, so we must stop heartbeating and let systemd restart us.
                let actor_alive = delivery_actor_handle
                    .as_ref()
                    .map(|h| !h.is_finished())
                    .unwrap_or(true);
                let http_alive = !http_handle.is_finished();
                let liveness = !collector_set.is_empty() && actor_alive && http_alive;

                tokio::select! {
                    Some(res) = collector_set.join_next() => {
                        match res {
                            Ok(name) => warn!("Collector task {name} exited unexpectedly"),
                            Err(e) => error!("Collector task panicked: {e}"),
                        }
                    }
                    http_res = &mut http_handle, if http_alive => {
                        // The HTTP server task ended before shutdown was requested:
                        // the metrics endpoint is gone. Drop readiness and stop
                        // heartbeating so systemd restarts the unit. (The task logs
                        // its own bind/serve error before returning.)
                        match http_res {
                            Ok(()) => error!("HTTP server task exited unexpectedly before shutdown"),
                            Err(e) => error!("HTTP server task panicked: {e}"),
                        }
                        ready.store(false, Ordering::Relaxed);
                        // Tear the runtime down so the process exits and systemd
                        // restarts it; also avoids re-polling a finished handle.
                        let _ = supervisor_shutdown_tx.send(true);
                    }
                    _ = shutdown_watch.changed() => {
                        break;
                    }
                    _ = async {
                        #[cfg(unix)]
                        {
                            let term_fut = async {
                                if let Some(ref mut s) = sigterm {
                                    s.recv().await;
                                } else {
                                    std::future::pending::<()>().await;
                                }
                            };
                            let int_fut = async {
                                if let Some(ref mut s) = sigint {
                                    s.recv().await;
                                } else {
                                    std::future::pending::<()>().await;
                                }
                            };
                            tokio::select! {
                                _ = term_fut => {},
                                _ = int_fut => {},
                            }
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = tokio::signal::ctrl_c().await;
                        }
                    } => {
                        info!("Termination signal received. Starting graceful shutdown...");
                        let _ = supervisor_shutdown_tx.send(true);
                    }
                    _ = async {
                        if let Some(ref mut interval) = watchdog_interval {
                            interval.tick().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        if liveness {
                            let _ = sd_notify::notify(false, &[sd_notify::NotifyState::Watchdog]);
                        } else {
                            error!("Liveness check failed (collectors or writer actor died). Skipping watchdog heartbeat to trigger restart.");
                        }
                    }
                }
            }

            info!("Graceful shutdown initiated. Stopping all collector tasks...");
            let _ = sd_notify::notify(false, &[sd_notify::NotifyState::Stopping]);

            ready.store(false, Ordering::Relaxed);

            // Compute a single shutdown deadline at the start of the supervisor's shutdown block
            let shutdown_deadline = tokio::time::Instant::now() + shutdown_timeout;

            // Wait for collectors to stop naturally up to shutdown_timeout
            let wait_collectors = async { while collector_set.join_next().await.is_some() {} };
            let remaining_collectors = shutdown_deadline
                .checked_duration_since(tokio::time::Instant::now())
                .unwrap_or(Duration::ZERO);
            if tokio::time::timeout(remaining_collectors, wait_collectors)
                .await
                .is_err()
            {
                warn!("Shutdown timeout reached. Aborting remaining collector tasks.");
                collector_set.abort_all();
                while collector_set.join_next().await.is_some() {}
            }

            // Wait for HTTP server to shut down gracefully, aborting if timeout is reached
            let remaining_http = shutdown_deadline
                .checked_duration_since(tokio::time::Instant::now())
                .unwrap_or(Duration::ZERO);
            tokio::select! {
                _ = &mut http_handle => {
                    info!("HTTP server shut down gracefully.");
                }
                _ = tokio::time::sleep(remaining_http) => {
                    warn!("HTTP server graceful shutdown timed out. Aborting.");
                    http_handle.abort();
                    let _ = http_handle.await;
                }
            }

            // Wait for delivery actor to complete draining and exit, aborting if timeout is reached
            if let Some(mut handle) = delivery_actor_handle {
                let remaining_actor = shutdown_deadline
                    .checked_duration_since(tokio::time::Instant::now())
                    .unwrap_or(Duration::ZERO);
                tokio::select! {
                    _ = &mut handle => {
                        info!("Delivery writer actor shut down gracefully.");
                    }
                    _ = tokio::time::sleep(remaining_actor) => {
                        warn!("Delivery writer actor graceful shutdown timed out. Aborting.");
                        handle.abort();
                        let _ = handle.await;
                    }
                }
            }

            info!("Shutdown complete.");
        });

        Ok(RuntimeHandle {
            local_addr,
            shutdown_tx,
            supervisor,
            _lock: lock_handle,
        })
    }
}

async fn run_collector(
    collector: Arc<dyn Collector>,
    ctx: CollectorCtx,
    mut shutdown_rx: watch::Receiver<bool>,
) -> &'static str {
    let name = collector.name();
    let interval = collector.interval();
    let timeout_dur = collector.timeout();

    // Jitter startup
    let max_jitter = interval.min(Duration::from_secs(30));
    let jitter_ms = fastrand::u64(0..max_jitter.as_millis() as u64);
    tokio::time::sleep(Duration::from_millis(jitter_ms)).await;

    let mut consecutive_failures: i64 = 0;
    // True once a collector has crossed the 3-failure blind-spot threshold; a
    // subsequent success emits the paired resolved event (REQ §10.1).
    let mut blind_spot_active = false;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let now = ctx.clock.now();
        let meta = SnapshotMeta {
            snapshot_id: ulid::Ulid::from_datetime(now.into()),
            collector: name,
            source_type: collector.source_type().unwrap_or("unknown"),
            source_instance: ctx.instance.clone(),
            started_at: now,
            submitted: Arc::new(AtomicBool::new(false)),
            status: SnapshotStatus::Complete,
            error_class: None,
        };

        let start_inst = ctx.clock.monotonic();
        let cycle_fut = collector.run_cycle(&ctx, &meta);
        let result = tokio::time::timeout(timeout_dur, cycle_fut).await;
        let duration = ctx.clock.monotonic().duration_since(start_inst);

        // 1. Observe execution duration for all outcomes (using clock monotonic duration)
        ctx.self_metrics
            .collector_duration
            .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
            .observe(duration.as_secs_f64());

        let mut last_error_class = ErrorClass::Internal;
        #[allow(clippy::collapsible_if)]
        match result {
            Ok(Ok(_report)) => {
                ctx.self_metrics
                    .collector_runs
                    .get_or_create(&crate::outputs::prometheus::CollectorRunLabels {
                        collector: name,
                        result: "ok",
                    })
                    .inc();
                ctx.self_metrics
                    .collector_last_success
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(now.timestamp());
                ctx.self_metrics
                    .collector_consecutive_failures
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(0);
                consecutive_failures = 0;
                if blind_spot_active {
                    blind_spot_active = false;
                    emit_blind_spot_event(&ctx, name, "telemetry_blind_spot_resolved", "none", 0)
                        .await;
                }
            }
            Ok(Err(err)) => {
                let class = err.class();
                last_error_class = class;
                let class_str = class.as_str();
                warn!("Collector {name} failed: {err} (class: {class_str})");

                ctx.self_metrics
                    .collector_runs
                    .get_or_create(&crate::outputs::prometheus::CollectorRunLabels {
                        collector: name,
                        result: class_str,
                    })
                    .inc();

                consecutive_failures += 1;
                ctx.self_metrics
                    .collector_consecutive_failures
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(consecutive_failures);

                // Write failed control record if EveryCycle and not submitted (passing completed_at from clock)
                let is_every_cycle = collector.observation_policy()
                    == crate::collectors::ObservationPolicy::EveryCycle;
                let not_submitted = !meta.submitted.load(Ordering::SeqCst);
                if is_every_cycle && not_submitted {
                    if let Some(ref obs) = ctx.observations {
                        let failed_meta = meta.failed(class);
                        let completed_at = ctx.clock.now();
                        if let Err(e) = obs.write_snapshot(failed_meta, vec![], completed_at).await
                        {
                            error!(
                                "Failed to write failed control record for collector {name}: {e}"
                            );
                            ctx.self_metrics.observation_write_failures.inc();
                        }
                    }
                }
            }
            Err(_) => {
                warn!("Collector {name} timed out after {timeout_dur:?}");
                last_error_class = ErrorClass::Timeout;

                ctx.self_metrics
                    .collector_runs
                    .get_or_create(&crate::outputs::prometheus::CollectorRunLabels {
                        collector: name,
                        result: "timeout",
                    })
                    .inc();

                consecutive_failures += 1;
                ctx.self_metrics
                    .collector_consecutive_failures
                    .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector: name })
                    .set(consecutive_failures);

                // Write failed control record on timeout if EveryCycle (passing completed_at from clock)
                let is_every_cycle = collector.observation_policy()
                    == crate::collectors::ObservationPolicy::EveryCycle;
                let not_submitted = !meta.submitted.load(Ordering::SeqCst);
                if is_every_cycle && not_submitted {
                    if let Some(ref obs) = ctx.observations {
                        let failed_meta = meta.failed(ErrorClass::Timeout);
                        let completed_at = ctx.clock.now();
                        if let Err(e) = obs.write_snapshot(failed_meta, vec![], completed_at).await
                        {
                            error!(
                                "Failed to write timeout control record for collector {name}: {e}"
                            );
                            ctx.self_metrics.observation_write_failures.inc();
                        }
                    }
                }
            }
        }

        // Blind-spot detection: crossing the 3-consecutive-failure threshold
        // emits a started event once (REQ §10.1); the paired resolved event
        // fires on the next success above.
        if !blind_spot_active && consecutive_failures >= 3 {
            blind_spot_active = true;
            emit_blind_spot_event(
                &ctx,
                name,
                "telemetry_blind_spot_started",
                last_error_class.as_str(),
                consecutive_failures,
            )
            .await;
        }

        tokio::select! {
            _ = tokio::time::sleep(interval) => {},
            _ = shutdown_rx.changed() => {
                break;
            }
        }
    }

    name
}

/// Emits a telemetry blind-spot event through the shared observation writer
/// (skipped when observations are disabled). Written as a
/// `source_type="vyos_exporter"` event keyed by the affected collector name.
async fn emit_blind_spot_event(
    ctx: &CollectorCtx,
    collector: &'static str,
    event: &'static str,
    error_class: &str,
    failures: i64,
) {
    let Some(obs) = &ctx.observations else {
        return;
    };
    let now = ctx.clock.now();
    let snapshot_id = ulid::Ulid::from_datetime(now.into());
    let content_key = format!("{event}:{failures}");
    let observation_id = crate::domain::identity::derive_observation_id(
        &ctx.instance,
        "vyos_exporter",
        "event",
        &snapshot_id.to_string(),
        collector,
        &content_key,
    );
    let mut attributes = serde_json::Map::new();
    attributes.insert("collector".to_string(), serde_json::json!(collector));
    attributes.insert("error_class".to_string(), serde_json::json!(error_class));
    attributes.insert("failures".to_string(), serde_json::json!(failures));

    let record = crate::domain::observation::ObservationRecord {
        timestamp: now,
        schema_version: 1,
        observation_id,
        snapshot_id: snapshot_id.to_string(),
        source_instance: ctx.instance.clone(),
        source_type: "vyos_exporter",
        kind: "event",
        event: Some(event),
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
        attributes,
    };

    let meta = SnapshotMeta {
        snapshot_id,
        collector: "telemetry",
        source_type: "vyos_exporter",
        source_instance: ctx.instance.clone(),
        started_at: now,
        submitted: Arc::new(AtomicBool::new(false)),
        status: SnapshotStatus::Complete,
        error_class: None,
    };
    if let Err(e) = obs.write_snapshot(meta, vec![record], now).await {
        error!("Failed to write blind-spot event for {collector}: {e}");
        ctx.self_metrics.observation_write_failures.inc();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::sources::fixtures::FixtureRunner;
    use async_trait::async_trait;
    use prometheus_client::registry::Registry;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct MockCollector {
        name: &'static str,
        interval: Duration,
        timeout: Duration,
        run_count: Arc<std::sync::atomic::AtomicU64>,
        concurrent_count: Arc<std::sync::atomic::AtomicU64>,
        sleep_dur: Duration,
    }

    #[async_trait]
    impl Collector for MockCollector {
        fn name(&self) -> &'static str {
            self.name
        }
        fn interval(&self) -> Duration {
            self.interval
        }
        fn timeout(&self) -> Duration {
            self.timeout
        }
        fn source_type(&self) -> Option<&'static str> {
            None
        }
        fn observation_policy(&self) -> crate::collectors::ObservationPolicy {
            crate::collectors::ObservationPolicy::MetricsOnly
        }
        async fn run_cycle(
            &self,
            _ctx: &CollectorCtx,
            _meta: &SnapshotMeta,
        ) -> Result<crate::collectors::CycleReport, crate::collectors::CollectorError> {
            self.run_count.fetch_add(1, Ordering::SeqCst);
            let concurrent = self.concurrent_count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(concurrent, 0, "Overlap detected!");
            tokio::time::sleep(self.sleep_dur).await;
            self.concurrent_count.fetch_sub(1, Ordering::SeqCst);
            Ok(crate::collectors::CycleReport { records_emitted: 0 })
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn test_runtime_lock_conflict() {
        let temp = TempDir::new().unwrap();
        let state_dir = temp.path().to_path_buf();

        let mut config1 = Config {
            server: crate::config::ServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                shutdown_timeout: Duration::from_secs(5),
            },
            router: crate::config::RouterConfig {
                instance: "gw1".to_string(),
                command_timeout: Duration::from_secs(5),
                max_concurrent_operations: 2,
                state_directory: state_dir.clone(),
            },
            sources: crate::config::SourcesConfig::default(),
            observations: crate::config::ObservationsConfig::default(),
            collectors: crate::config::CollectorsConfig::default(),
        };
        config1.observations.enabled = false;

        let mut config2 = config1.clone();

        let runner = Arc::new(FixtureRunner::new(PathBuf::from("tests/fixtures")));
        // Setup probe fixture for proc_uptime
        runner.with_payload("proc_uptime", b"123.45 678.90".to_vec());

        let clock = Arc::new(FakeClock::new(chrono::Utc::now()));

        let mut r1 = Registry::default();
        let m1 = SelfMetrics::new(&mut r1);
        let h1 = Runtime::start(config1, runner.clone(), clock.clone(), vec![], r1, m1)
            .await
            .unwrap();

        // Second startup with same state directory should lock conflict
        let mut r2 = Registry::default();
        let m2 = SelfMetrics::new(&mut r2);

        config2.server.listen = h1.local_addr();
        let res = Runtime::start(config2, runner.clone(), clock.clone(), vec![], r2, m2).await;

        let err = match res {
            Ok(h) => {
                h.shutdown();
                h.wait().await;
                panic!("Expected LockConflict error");
            }
            Err(e) => e,
        };

        assert!(matches!(err, RuntimeError::LockConflict));

        h1.shutdown();
        h1.wait().await;
    }

    #[tokio::test]
    async fn test_runtime_scheduler_no_overlap() {
        let temp = TempDir::new().unwrap();
        let state_dir = temp.path().to_path_buf();

        let mut config = Config {
            server: crate::config::ServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                shutdown_timeout: Duration::from_secs(5),
            },
            router: crate::config::RouterConfig {
                instance: "gw1".to_string(),
                command_timeout: Duration::from_secs(5),
                max_concurrent_operations: 2,
                state_directory: state_dir.clone(),
            },
            sources: crate::config::SourcesConfig::default(),
            observations: crate::config::ObservationsConfig::default(),
            collectors: crate::config::CollectorsConfig::default(),
        };
        config.observations.enabled = false;

        let runner = Arc::new(FixtureRunner::new(PathBuf::from("tests/fixtures")));
        runner.with_payload("proc_uptime", b"123.45 678.90".to_vec());
        let clock = Arc::new(FakeClock::new(chrono::Utc::now()));

        let run_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let concurrent_count = Arc::new(std::sync::atomic::AtomicU64::new(0));

        let col = Arc::new(MockCollector {
            name: "test_col",
            interval: Duration::from_millis(10),
            timeout: Duration::from_secs(5),
            run_count: run_count.clone(),
            concurrent_count,
            sleep_dur: Duration::from_millis(25),
        });

        let mut r = Registry::default();
        let m = SelfMetrics::new(&mut r);
        let h = Runtime::start(config, runner, clock, vec![col], r, m)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(80)).await;

        h.shutdown();
        h.wait().await;

        // Ensure it ran at least once
        assert!(run_count.load(Ordering::SeqCst) > 0);
    }
}
