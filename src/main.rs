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
            eprintln!("TODO: implement run with config {}", config_path.display());
            ExitCode::from(1)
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
