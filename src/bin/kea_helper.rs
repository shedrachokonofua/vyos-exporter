//! kea-helper binary for Kea DHCP statistics

#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

const SOCKET_PATH: &str = "/run/kea/dhcp4-ctrl-socket";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB
const REQUEST: &str = r#"{"command":"statistic-get-all"}"#;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();

    if args.len() != 2 {
        eprintln!("Usage: kea-helper statistics");
        return ExitCode::from(2);
    }

    if args[1] != "statistics" {
        eprintln!("Usage: kea-helper statistics");
        eprintln!("Unknown command: {}", args[1]);
        return ExitCode::from(2);
    }

    let mut stream = match UnixStream::connect(SOCKET_PATH) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to connect to Kea socket: {e}");
            return ExitCode::from(1);
        }
    };

    if let Err(e) = stream.write_all(REQUEST.as_bytes()) {
        eprintln!("Failed to send request: {e}");
        return ExitCode::from(1);
    }

    let mut response = Vec::with_capacity(8192);
    let mut buffer = [0u8; 8192];

    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if response.len() + n > MAX_RESPONSE_BYTES {
                    eprintln!("Response exceeds {MAX_RESPONSE_BYTES} bytes");
                    return ExitCode::from(1);
                }
                response.extend_from_slice(&buffer[..n]);
            }
            Err(e) => {
                eprintln!("Failed to read response: {e}");
                return ExitCode::from(1);
            }
        }
    }

    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    if let Err(e) = handle.write_all(&response) {
        eprintln!("Failed to write to stdout: {e}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}
