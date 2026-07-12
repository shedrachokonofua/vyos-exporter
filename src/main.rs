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

    // 3. Build source runner + clock.
    let runner = Arc::new(vyos_exporter::sources::local::ProductionRunner::new(
        config.sources.sudo_path.clone(),
        config.router.max_concurrent_operations,
    ));
    let clock = Arc::new(vyos_exporter::clock::SystemClock);

    // 4. Construct all collectors and register their render collectors.
    let mut registry = prometheus_client::registry::Registry::default();
    let self_metrics = vyos_exporter::outputs::prometheus::SelfMetrics::new(&mut registry);

    use vyos_exporter::collectors::Collector;
    use vyos_exporter::collectors::{
        ConnectivityCollector, ConntrackCollector, DhcpCollector, DnsCollector, FirewallCollector,
        LldpCollector, NatCollector, NeighborsCollector, NtpCollector, RouterInfoCollector,
        ServicesCollector, SuricataCollector, SystemCollector,
    };

    let mut collectors: Vec<Arc<dyn Collector>> = Vec::new();

    macro_rules! register {
        ($enabled:expr, $ctor:expr) => {
            if $enabled {
                let (c, r) = $ctor;
                registry.register_collector(Box::new(r));
                collectors.push(Arc::new(c));
            }
        };
    }

    register!(
        config.collectors.conntrack.enabled,
        ConntrackCollector::new()
    );
    register!(config.collectors.nat.enabled, NatCollector::new());
    register!(
        config.collectors.system.enabled,
        SystemCollector::new(config.collectors.system.persistent_filesystems.clone())
    );
    register!(config.collectors.dns.enabled, DnsCollector::new());
    register!(
        config.collectors.router_info.enabled,
        RouterInfoCollector::new()
    );
    register!(
        config.collectors.neighbors.enabled,
        NeighborsCollector::new()
    );
    register!(config.collectors.firewall.enabled, FirewallCollector::new());
    register!(
        config.collectors.services.enabled,
        ServicesCollector::new(
            config.collectors.services.services.clone(),
            config.collectors.services.optional_services.clone(),
        )
    );
    register!(
        config.collectors.suricata.enabled,
        SuricataCollector::new(vec![config.collectors.suricata.interface.clone()])
    );
    register!(config.collectors.time.enabled, NtpCollector::new());
    register!(config.collectors.lldp.enabled, LldpCollector::new());
    register!(config.collectors.dhcp.enabled, DhcpCollector::new());
    register!(
        config.collectors.connectivity.enabled,
        ConnectivityCollector::new(config.collectors.connectivity.wan_interfaces.clone())
    );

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
