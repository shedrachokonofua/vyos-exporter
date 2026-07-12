//! vyos-exporter main binary

use std::process::ExitCode;

use vyos_exporter::cli::{Command, parse_args};

fn main() -> ExitCode {
    match parse_args() {
        Ok(Command::Version) => {
            println!(
                "vyos-exporter {} ({})",
                env!("VYOS_EXPORTER_BUILD_VERSION"),
                env!("VYOS_EXPORTER_GIT_REV")
            );
            println!("observation schema 1");
            ExitCode::SUCCESS
        }
        Ok(Command::Run { config_path }) => {
            // Multi-threaded runtime (2 workers per Performance standards).
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("failed to start runtime: {e}");
                    return ExitCode::from(1);
                }
            };
            rt.block_on(async move { run_exporter(config_path).await })
        }
        Ok(Command::Check { config_path }) => {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("failed to start runtime: {e}");
                    return ExitCode::from(1);
                }
            };
            let results = rt.block_on(async {
                // Parse the config first so the runner can honor the configured
                // sudo path and concurrency; fall back to defaults on error
                // (the config check itself will report the failure).
                let (sudo, max_conc) = match vyos_exporter::config::load_config(&config_path) {
                    Ok(cfg) => (
                        cfg.sources.sudo_path.clone(),
                        cfg.router.max_concurrent_operations,
                    ),
                    Err(_) => (std::path::PathBuf::from("/usr/bin/sudo"), 2),
                };
                let runner = vyos_exporter::sources::local::ProductionRunner::new(sudo, max_conc);
                vyos_exporter::check::run_checks(&config_path, &runner).await
            });
            let all_ok = vyos_exporter::check::all_ok(&results);
            for r in &results {
                println!("{r}");
            }
            if all_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

/// Loads config, inits tracing, constructs all collectors, starts the runtime,
/// and awaits shutdown. Returns exit code 0 on clean shutdown, 1 on fatal error.
async fn run_exporter(config_path: std::path::PathBuf) -> ExitCode {
    use std::sync::Arc;

    // 1. Load + validate config.
    let config = match vyos_exporter::config::load_config(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = vyos_exporter::config::validate_config(&config) {
        eprintln!("config validation error: {e}");
        return ExitCode::from(1);
    }

    // 2. Init tracing.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // 3. Build source runner + clock. With `--features fixtures`, honor
    //    VYOS_EXPORTER_FIXTURES_DIR to swap in the FixtureRunner (dev/smoke only;
    //    the feature is never enabled in release artifacts shipped to a router).
    let runner: Arc<dyn vyos_exporter::sources::SourceRunner> = {
        #[cfg(feature = "fixtures")]
        {
            if let Ok(dir) = std::env::var("VYOS_EXPORTER_FIXTURES_DIR") {
                tracing::warn!("using FixtureRunner rooted at {dir} (fixtures feature)");
                Arc::new(vyos_exporter::sources::fixtures::FixtureRunner::new(
                    std::path::PathBuf::from(dir),
                ))
            } else {
                Arc::new(vyos_exporter::sources::local::ProductionRunner::new(
                    config.sources.sudo_path.clone(),
                    config.router.max_concurrent_operations,
                ))
            }
        }
        #[cfg(not(feature = "fixtures"))]
        {
            Arc::new(vyos_exporter::sources::local::ProductionRunner::new(
                config.sources.sudo_path.clone(),
                config.router.max_concurrent_operations,
            ))
        }
    };
    let clock = Arc::new(vyos_exporter::clock::SystemClock);

    // 4. Construct all enabled collectors and register their render collectors.
    let mut registry = prometheus_client::registry::Registry::default();
    let self_metrics = vyos_exporter::outputs::prometheus::SelfMetrics::new(&mut registry);

    let collectors = vyos_exporter::collectors::build_collectors(&config, &mut registry);

    // 5. Start the runtime.
    match vyos_exporter::runtime::Runtime::start(
        config,
        runner,
        clock,
        collectors,
        registry,
        self_metrics,
    )
    .await
    {
        Ok(handle) => {
            handle.wait().await;
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("runtime startup failed: {e}");
            ExitCode::from(1)
        }
    }
}
