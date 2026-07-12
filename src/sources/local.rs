//! Production source runner implementation.

use async_trait::async_trait;
use chrono::Utc;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{SourceError, SourcePayload, SourceRunner};
use crate::sources::operations::{OpKind, Operation};

/// Production source runner executing commands or reading files directly.
pub struct ProductionRunner {
    sudo_path: PathBuf,
    semaphore: tokio::sync::Semaphore,
}

impl ProductionRunner {
    /// Creates a new `ProductionRunner`.
    pub fn new(sudo_path: PathBuf, max_concurrent_operations: usize) -> Self {
        Self {
            sudo_path,
            semaphore: tokio::sync::Semaphore::new(max_concurrent_operations),
        }
    }
}

async fn read_stdout<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), std::io::Error> {
    let mut buf = Vec::with_capacity(8192);
    let mut temp = [0u8; 8192];
    let mut too_large = false;
    loop {
        let n = reader.read(&mut temp).await?;
        if n == 0 {
            break;
        }
        if buf.len() + n <= max_bytes {
            buf.extend_from_slice(&temp[..n]);
        } else {
            too_large = true;
        }
    }
    Ok((buf, too_large))
}

async fn read_stderr<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
) -> Result<String, std::io::Error> {
    let mut buf = Vec::new();
    let mut temp = [0u8; 4096];
    loop {
        let n = reader.read(&mut temp).await?;
        if n == 0 {
            break;
        }
        if buf.len() < 4096 {
            let limit = (4096 - buf.len()).min(n);
            buf.extend_from_slice(&temp[..limit]);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[async_trait]
impl SourceRunner for ProductionRunner {
    async fn run(
        &self,
        op: &'static Operation,
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError> {
        self.run_with_args(op, &[], timeout).await
    }

    async fn run_with_args(
        &self,
        op: &'static Operation,
        args: &[String],
        timeout: Duration,
    ) -> Result<SourcePayload, SourceError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|e| SourceError::Io(e.to_string()))?;
        let started_at = Utc::now();
        let start_inst = Instant::now();

        let bytes = match &op.kind {
            OpKind::Command { argv, privileged } => {
                let mut cmd = if *privileged {
                    let mut c = tokio::process::Command::new(&self.sudo_path);
                    c.arg("-n");
                    c.args(*argv);
                    c
                } else {
                    tokio::process::Command::new(argv[0])
                };

                if !*privileged && argv.len() > 1 {
                    cmd.args(&argv[1..]);
                }

                if !args.is_empty() {
                    cmd.args(args);
                }

                cmd.stdin(std::process::Stdio::null());
                cmd.stdout(std::process::Stdio::piped());
                cmd.stderr(std::process::Stdio::piped());
                cmd.kill_on_drop(true);
                cmd.env_clear();
                cmd.env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");

                let mut child = cmd.spawn().map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => SourceError::NotFound(argv[0].to_string()),
                    std::io::ErrorKind::PermissionDenied => {
                        SourceError::Permission(argv[0].to_string())
                    }
                    _ => SourceError::Io(e.to_string()),
                })?;

                let stdout_pipe = child
                    .stdout
                    .take()
                    .ok_or_else(|| SourceError::Io("stdout pipe missing".to_string()))?;
                let stderr_pipe = child
                    .stderr
                    .take()
                    .ok_or_else(|| SourceError::Io("stderr pipe missing".to_string()))?;

                let run_future = async {
                    let stdout_fut = read_stdout(stdout_pipe, op.max_output_bytes);
                    let stderr_fut = read_stderr(stderr_pipe);
                    let wait_fut = child.wait();
                    tokio::join!(stdout_fut, stderr_fut, wait_fut)
                };

                let (stdout_res, stderr_res, status_res) =
                    match tokio::time::timeout(timeout, run_future).await {
                        Ok(res) => res,
                        Err(_) => {
                            let _ = child.start_kill();
                            let _ = child.wait().await;
                            return Err(SourceError::Timeout(timeout));
                        }
                    };

                let (stdout_bytes, too_large) =
                    stdout_res.map_err(|e| SourceError::Io(e.to_string()))?;
                let stderr_str = stderr_res.map_err(|e| SourceError::Io(e.to_string()))?;
                let status = status_res.map_err(|e| SourceError::Io(e.to_string()))?;

                if too_large {
                    return Err(SourceError::TooLarge);
                }

                if !status.success() {
                    let code = status.code().unwrap_or(-1);
                    if *privileged
                        && code == 1
                        && (stderr_str.contains("sudo:")
                            || stderr_str.contains("a password is required"))
                    {
                        return Err(SourceError::Permission(stderr_str));
                    }
                    return Err(SourceError::Exit { code });
                }

                stdout_bytes
            }
            OpKind::File { path } => {
                // Wrap the metadata+read in the timeout: a hung procfs/NFS read
                // must not block the collector past its deadline (parity with the
                // Command / UnixJson / Statvfs paths).
                let read_fut = async {
                    let metadata = tokio::fs::metadata(path)
                        .await
                        .map_err(|e| match e.kind() {
                            std::io::ErrorKind::NotFound => SourceError::NotFound(path.to_string()),
                            std::io::ErrorKind::PermissionDenied => {
                                SourceError::Permission(path.to_string())
                            }
                            _ => SourceError::Io(e.to_string()),
                        })?;

                    let file_len = metadata.len() as usize;
                    if file_len > 0 && file_len > op.max_output_bytes {
                        return Err(SourceError::TooLarge);
                    }

                    let bytes = tokio::fs::read(path).await.map_err(|e| match e.kind() {
                        std::io::ErrorKind::NotFound => SourceError::NotFound(path.to_string()),
                        std::io::ErrorKind::PermissionDenied => {
                            SourceError::Permission(path.to_string())
                        }
                        _ => SourceError::Io(e.to_string()),
                    })?;

                    if bytes.len() > op.max_output_bytes {
                        return Err(SourceError::TooLarge);
                    }
                    Ok(bytes)
                };
                match tokio::time::timeout(timeout, read_fut).await {
                    Ok(res) => res?,
                    Err(_) => return Err(SourceError::Timeout(timeout)),
                }
            }
            OpKind::FileStat { path } => {
                // Metadata-only, but still wrap in the timeout for parity.
                let stat_fut = async {
                    let metadata = tokio::fs::metadata(path)
                        .await
                        .map_err(|e| match e.kind() {
                            std::io::ErrorKind::NotFound => SourceError::NotFound(path.to_string()),
                            std::io::ErrorKind::PermissionDenied => {
                                SourceError::Permission(path.to_string())
                            }
                            _ => SourceError::Io(e.to_string()),
                        })?;

                    let mtime_unix_ms = match metadata.modified() {
                        Ok(mtime) => mtime
                            .duration_since(std::time::SystemTime::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64,
                        Err(_) => 0,
                    };
                    let size = metadata.len();
                    let payload = serde_json::json!({
                        "mtime_unix_ms": mtime_unix_ms,
                        "size": size,
                    });
                    serde_json::to_vec(&payload).map_err(|e| SourceError::Io(e.to_string()))
                };
                match tokio::time::timeout(timeout, stat_fut).await {
                    Ok(res) => res?,
                    Err(_) => return Err(SourceError::Timeout(timeout)),
                }
            }
            OpKind::UnixJson { socket, request } => {
                let socket_fut = async {
                    let mut stream =
                        tokio::net::UnixStream::connect(socket).await.map_err(|e| {
                            match e.kind() {
                                std::io::ErrorKind::NotFound => {
                                    SourceError::NotFound(socket.to_string())
                                }
                                std::io::ErrorKind::PermissionDenied => {
                                    SourceError::Permission(socket.to_string())
                                }
                                _ => SourceError::Io(e.to_string()),
                            }
                        })?;
                    stream
                        .write_all(request.as_bytes())
                        .await
                        .map_err(|e| SourceError::Io(e.to_string()))?;
                    stream
                        .shutdown()
                        .await
                        .map_err(|e| SourceError::Io(e.to_string()))?;

                    let (bytes, too_large) = read_stdout(&mut stream, op.max_output_bytes)
                        .await
                        .map_err(|e| SourceError::Io(e.to_string()))?;
                    if too_large {
                        return Err(SourceError::TooLarge);
                    }
                    Ok(bytes)
                };

                match tokio::time::timeout(timeout, socket_fut).await {
                    Ok(res) => res?,
                    Err(_) => return Err(SourceError::Timeout(timeout)),
                }
            }
            OpKind::Statvfs => {
                #[cfg(unix)]
                {
                    let path_str = args.first().ok_or_else(|| {
                        SourceError::Io("Missing path argument for statvfs".to_string())
                    })?;
                    let path_buf = PathBuf::from(path_str);
                    let stat_fut =
                        tokio::task::spawn_blocking(move || rustix::fs::statvfs(path_buf));

                    let stat_res = match tokio::time::timeout(timeout, stat_fut).await {
                        Ok(join_res) => match join_res {
                            Ok(stat_inner_res) => stat_inner_res,
                            Err(e) => {
                                return Err(SourceError::Io(format!("spawn_blocking failed: {e}")));
                            }
                        },
                        Err(_) => return Err(SourceError::Timeout(timeout)),
                    };

                    let stat = stat_res.map_err(|e| SourceError::Io(e.to_string()))?;

                    let payload = serde_json::json!({
                        "f_bsize": stat.f_bsize,
                        "f_frsize": stat.f_frsize,
                        "f_blocks": stat.f_blocks,
                        "f_bfree": stat.f_bfree,
                        "f_bavail": stat.f_bavail,
                        "f_files": stat.f_files,
                        "f_ffree": stat.f_ffree,
                        "f_favail": stat.f_favail,
                        "f_flag": stat.f_flag.bits(),
                        "f_namemax": stat.f_namemax,
                    });
                    serde_json::to_vec(&payload).map_err(|e| SourceError::Io(e.to_string()))?
                }
                #[cfg(not(unix))]
                {
                    return Err(SourceError::NotFound(
                        "statvfs only supported on unix".to_string(),
                    ));
                }
            }
        };

        Ok(SourcePayload {
            bytes,
            op_name: op.name,
            started_at,
            duration: start_inst.elapsed(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    static CAT_OP: Operation = Operation {
        name: "cat_self",
        kind: OpKind::File { path: "Cargo.toml" },
        max_output_bytes: 8192,
        parser_version: 1,
        compat: "test",
    };

    static STAT_OP: Operation = Operation {
        name: "stat_self",
        kind: OpKind::FileStat { path: "Cargo.toml" },
        max_output_bytes: 1024,
        parser_version: 1,
        compat: "test",
    };

    #[tokio::test]
    #[cfg(unix)]
    async fn test_production_runner_command() {
        let executable = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let executable: &'static str = Box::leak(executable.into_boxed_str());
        let argv: &'static [&'static str] =
            Box::leak(vec![executable, "--help"].into_boxed_slice());
        let op: &'static Operation = Box::leak(Box::new(Operation {
            name: "test_executable",
            kind: OpKind::Command {
                argv,
                privileged: false,
            },
            max_output_bytes: 16 * 1024,
            parser_version: 1,
            compat: "test",
        }));
        let runner = ProductionRunner::new(PathBuf::from("/usr/bin/sudo"), 2);
        let res = runner.run(op, Duration::from_secs(2)).await.unwrap();
        assert!(std::str::from_utf8(&res.bytes).unwrap().contains("Usage:"));
    }

    #[tokio::test]
    async fn test_production_runner_file_read() {
        let runner = ProductionRunner::new(PathBuf::from("/usr/bin/sudo"), 2);
        let res = runner.run(&CAT_OP, Duration::from_secs(2)).await.unwrap();
        let content = std::str::from_utf8(&res.bytes).unwrap();
        assert!(content.contains("[package]"));
    }

    #[tokio::test]
    async fn test_production_runner_file_stat() {
        let runner = ProductionRunner::new(PathBuf::from("/usr/bin/sudo"), 2);
        let res = runner.run(&STAT_OP, Duration::from_secs(2)).await.unwrap();
        let val: serde_json::Value = serde_json::from_slice(&res.bytes).unwrap();
        assert!(val.get("size").unwrap().as_u64().unwrap() > 0);
        assert!(val.get("mtime_unix_ms").unwrap().as_u64().unwrap() > 0);
    }
}
