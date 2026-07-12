//! kea-helper — Security-hardened helper to query Kea statistics.
//!
//! Accepts exactly one argument "statistics" and reads from the hardcoded socket.

#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::process;

const SOCKET_PATH: &str = "/run/kea/dhcp4-ctrl-socket";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB cap
const KEA_REQUEST: &[u8] = b"{\"command\":\"statistic-get-all\"}";

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 2 || args[1] != "statistics" {
        let bin_name = args.first().map(|s| s.as_str()).unwrap_or("kea-helper");
        eprintln!("Usage: {bin_name} statistics");
        process::exit(2);
    }

    if let Err(e) = run_helper() {
        eprintln!("Error: {e}");
        process::exit(1);
    }
}

fn run_helper() -> Result<(), String> {
    let mut socket = UnixStream::connect(SOCKET_PATH)
        .map_err(|e| format!("failed to connect to socket {SOCKET_PATH}: {e}"))?;

    socket
        .write_all(KEA_REQUEST)
        .map_err(|e| format!("failed to write request to socket: {e}"))?;

    // Connect to socket and copy response to stdout under limit
    let mut stdout = io::stdout();
    let mut buffer = [0u8; 8192];
    let mut total_bytes = 0;

    loop {
        let n = socket
            .read(&mut buffer)
            .map_err(|e| format!("failed to read from socket: {e}"))?;
        if n == 0 {
            break;
        }

        total_bytes += n;
        if total_bytes > MAX_RESPONSE_BYTES {
            return Err(format!(
                "response size exceeded limit of {MAX_RESPONSE_BYTES} bytes"
            ));
        }

        stdout
            .write_all(&buffer[..n])
            .map_err(|e| format!("failed to write response to stdout: {e}"))?;
    }

    Ok(())
}
