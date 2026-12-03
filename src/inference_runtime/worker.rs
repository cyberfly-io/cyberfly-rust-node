//! Supervised isolated worker process runner and bounded framed IPC.
//!
//! Spawns native inference workers in separate OS processes, communicates via length-prefixed
//! bounded JSON frames on stdin/stdout, enforces execution timeouts and frame size caps,
//! and automatically restarts crashed workers up to configured restart limits.

use crate::error::DbError;
use crate::inference_runtime::{InferenceInput, InferenceOutput, TokenAccounting};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tracing::{error, info, warn};

/// Maximum single IPC frame size (64 MiB) to prevent unbounded memory allocation on malformed peers.
pub const MAX_IPC_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Configuration for a supervised inference worker process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerProcessConfig {
    pub worker_id: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub max_restarts: u32,
    pub request_timeout: Duration,
    pub startup_timeout: Duration,
    pub max_frame_bytes: usize,
}

impl WorkerProcessConfig {
    pub fn for_model(worker_id: impl Into<String>, executable: PathBuf, model_arg: &str) -> Self {
        Self {
            worker_id: worker_id.into(),
            executable,
            args: vec!["--inference-worker".to_string(), model_arg.to_string()],
            working_dir: None,
            max_restarts: 5,
            request_timeout: Duration::from_secs(120),
            startup_timeout: Duration::from_secs(15),
            max_frame_bytes: MAX_IPC_FRAME_BYTES,
        }
    }
}

/// Request sent from coordinator process into an isolated inference worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerIpcRequest {
    Ping,
    Execute {
        request_id: String,
        model_id: String,
        input: InferenceInput,
    },
    Cancel {
        request_id: String,
    },
    Shutdown,
}

/// Response returned from an isolated inference worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerIpcResponse {
    Pong {
        pid: u32,
    },
    Result {
        request_id: String,
        output: InferenceOutput,
        accounting: TokenAccounting,
    },
    Error {
        request_id: Option<String>,
        message: String,
    },
    ShuttingDown,
}

struct ChildHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    pid: u32,
}

/// Supervises a single child worker process with bounded IPC and restart recovery.
pub struct SupervisedWorker {
    config: WorkerProcessConfig,
    inner: Mutex<Option<ChildHandle>>,
    restart_count: AtomicU32,
    stopped: AtomicBool,
}

impl SupervisedWorker {
    pub fn new(config: WorkerProcessConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(None),
            restart_count: AtomicU32::new(0),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn restart_count(&self) -> u32 {
        self.restart_count.load(Ordering::Relaxed)
    }

    pub async fn ensure_started(&self) -> Result<u32, DbError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(DbError::InvalidOperation(
                "Supervised worker has been shut down".to_string(),
            ));
        }

        let mut guard = self.inner.lock().await;
        if let Some(handle) = guard.as_mut() {
            if let Ok(None) = handle.child.try_wait() {
                return Ok(handle.pid);
            }
            warn!(
                worker = %self.config.worker_id,
                pid = handle.pid,
                "Worker process exited unexpectedly; attempting supervised restart"
            );
            *guard = None;
            let count = self.restart_count.fetch_add(1, Ordering::SeqCst) + 1;
            if count > self.config.max_restarts {
                return Err(DbError::InternalError(format!(
                    "Worker '{}' exceeded max restart limit ({})",
                    self.config.worker_id, self.config.max_restarts
                )));
            }
        }

        let handle = self.spawn_child().await?;
        let pid = handle.pid;
        *guard = Some(handle);
        Ok(pid)
    }

    async fn spawn_child(&self) -> Result<ChildHandle, DbError> {
        let mut cmd = Command::new(&self.config.executable);
        cmd.args(&self.config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &self.config.working_dir {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn().map_err(|e| {
            DbError::InternalError(format!(
                "Failed to spawn worker '{}' ({}): {}",
                self.config.worker_id,
                self.config.executable.display(),
                e
            ))
        })?;
        let pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DbError::InternalError("Worker missing stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DbError::InternalError("Worker missing stdout pipe".to_string()))?;

        let mut handle = ChildHandle {
            child,
            stdin,
            stdout,
            pid,
        };

        let ping = tokio::time::timeout(
            self.config.startup_timeout,
            roundtrip_frame(&mut handle.stdin, &mut handle.stdout, &WorkerIpcRequest::Ping, self.config.max_frame_bytes),
        )
        .await
        .map_err(|_| DbError::TimeoutError(format!("Worker '{}' startup handshake timed out", self.config.worker_id)))??;

        match ping {
            WorkerIpcResponse::Pong { .. } => {
                info!(worker = %self.config.worker_id, pid, "Supervised inference worker ready");
                Ok(handle)
            }
            other => Err(DbError::InternalError(format!(
                "Unexpected worker handshake response: {:?}",
                other
            ))),
        }
    }

    /// Execute one request inside the supervised worker with timeout and crash restart.
    pub async fn execute(&self, request: WorkerIpcRequest) -> Result<WorkerIpcResponse, DbError> {
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            self.ensure_started().await?;
            let mut guard = self.inner.lock().await;
            let handle = guard
                .as_mut()
                .ok_or_else(|| DbError::InternalError("Worker handle missing".to_string()))?;

            let res = tokio::time::timeout(
                self.config.request_timeout,
                roundtrip_frame(
                    &mut handle.stdin,
                    &mut handle.stdout,
                    &request,
                    self.config.max_frame_bytes,
                ),
            )
            .await;

            match res {
                Ok(Ok(resp)) => return Ok(resp),
                Ok(Err(e)) => {
                    error!(worker = %self.config.worker_id, error = %e, "Worker IPC failed");
                    let _ = handle.child.kill().await;
                    *guard = None;
                    drop(guard);
                    if attempts >= 2 {
                        return Err(e);
                    }
                }
                Err(_) => {
                    warn!(worker = %self.config.worker_id, "Worker request timed out; killing process");
                    let _ = handle.child.kill().await;
                    *guard = None;
                    return Err(DbError::TimeoutError(format!(
                        "Worker '{}' timed out after {:?}",
                        self.config.worker_id, self.config.request_timeout
                    )));
                }
            }
        }
    }

    /// Gracefully shut down the worker process, falling back to kill on timeout.
    pub async fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let mut guard = self.inner.lock().await;
        if let Some(mut handle) = guard.take() {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                roundtrip_frame(
                    &mut handle.stdin,
                    &mut handle.stdout,
                    &WorkerIpcRequest::Shutdown,
                    self.config.max_frame_bytes,
                ),
            )
            .await;
            let _ = handle.child.kill().await;
            let _ = handle.child.wait().await;
        }
    }
}

/// Write a length-prefixed JSON frame followed by reading one length-prefixed response frame.
async fn roundtrip_frame(
    stdin: &mut ChildStdin,
    stdout: &mut ChildStdout,
    req: &WorkerIpcRequest,
    max_frame_bytes: usize,
) -> Result<WorkerIpcResponse, DbError> {
    write_frame(stdin, req, max_frame_bytes).await?;
    read_frame(stdout, max_frame_bytes).await
}

/// Encode and write a length-prefixed JSON frame.
pub async fn write_frame<W: AsyncWriteExt + Unpin, T: Serialize>(
    writer: &mut W,
    msg: &T,
    max_frame_bytes: usize,
) -> Result<(), DbError> {
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > max_frame_bytes {
        return Err(DbError::InvalidData(format!(
            "IPC payload {} bytes exceeds max frame limit {} bytes",
            payload.len(),
            max_frame_bytes
        )));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read and decode one bounded length-prefixed JSON frame.
pub async fn read_frame<R: AsyncReadExt + Unpin, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> Result<T, DbError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_frame_bytes {
        return Err(DbError::InvalidData(format!(
            "Invalid IPC frame length {} (max {})",
            len, max_frame_bytes
        )));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let parsed: T = serde_json::from_slice(&buf)?;
    Ok(parsed)
}

/// Run a child-process worker stdio loop when invoked in `--inference-worker` mode.
pub async fn run_stdio_worker_loop<F>(handler: F) -> Result<(), DbError>
where
    F: Fn(WorkerIpcRequest) -> futures::future::BoxFuture<'static, WorkerIpcResponse> + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();

    loop {
        let req: WorkerIpcRequest = match read_frame(&mut stdin, MAX_IPC_FRAME_BYTES).await {
            Ok(r) => r,
            Err(_) => break,
        };
        let is_shutdown = matches!(req, WorkerIpcRequest::Shutdown);
        let resp = match req {
            WorkerIpcRequest::Ping => WorkerIpcResponse::Pong {
                pid: std::process::id(),
            },
            WorkerIpcRequest::Shutdown => WorkerIpcResponse::ShuttingDown,
            other => handler(other).await,
        };
        write_frame(&mut stdout, &resp, MAX_IPC_FRAME_BYTES).await?;
        if is_shutdown {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn test_bounded_ipc_frame_roundtrip_and_limit() {
        let (mut tx, mut rx) = duplex(4096);
        let req = WorkerIpcRequest::Ping;
        write_frame(&mut tx, &req, 1024).await.unwrap();
        let decoded: WorkerIpcRequest = read_frame(&mut rx, 1024).await.unwrap();
        assert!(matches!(decoded, WorkerIpcRequest::Ping));

        // Oversized payload must be rejected cleanly
        let big = WorkerIpcRequest::Execute {
            request_id: "r1".into(),
            model_id: "m1".into(),
            input: InferenceInput::GenericJson {
                payload: serde_json::json!({ "text": "x".repeat(2048) }),
            },
        };
        let err = write_frame(&mut tx, &big, 256).await.unwrap_err();
        assert!(err.to_string().contains("exceeds max frame limit"));
    }

    #[tokio::test]
    async fn test_supervised_worker_rejects_oversized_frame_header() {
        let (mut tx, mut rx) = duplex(128);
        tx.write_all(&((MAX_IPC_FRAME_BYTES as u32 + 1).to_be_bytes()))
            .await
            .unwrap();
        let err = read_frame::<_, WorkerIpcRequest>(&mut rx, MAX_IPC_FRAME_BYTES)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Invalid IPC frame length"));
    }
}
