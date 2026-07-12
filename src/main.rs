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
            eprintln!(
                "TODO: implement check with config {}",
                config_path.display()
            );
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
