use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Errors returned by [`ShellRunner::exec`].
#[derive(Debug, Error)]
pub enum ShellError {
    #[error("working directory does not exist: {0}")]
    InvalidCwd(PathBuf),

    #[error("failed to spawn shell command: {0}")]
    Spawn(#[from] std::io::Error),

    #[error("command cancelled")]
    Cancelled { stdout: String, stderr: String },

    #[error("command timed out after {timeout_ms} ms")]
    TimedOut {
        timeout_ms: u64,
        stdout: String,
        stderr: String,
    },
}

/// Output captured from a completed shell command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ShellOutput {
    /// Serializes the command output into a JSON value for MCP/tool responses.
    pub fn to_json(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

/// Backend used by [`ShellRunner`] to spawn shell commands.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShellBackend {
    /// Spawns the platform shell (or BusyBox `sh`) directly.
    #[default]
    PosixSpawn,
    /// Delegates shell execution through a wrapper binary (e.g., Shizuku `rish` or a custom sandbox wrapper).
    WrapperBinary {
        binary: PathBuf,
        base_args: Vec<String>,
    },
}

/// Isolated, per-invocation execution context.
///
/// Never mutates process-global working directory or environment variables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionContext {
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub bin_dir: PathBuf,
    pub busybox_path: Option<PathBuf>,
    #[serde(default)]
    pub backend: ShellBackend,
}

impl ExecutionContext {
    pub fn new(cwd: impl Into<PathBuf>, bin_dir: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            env: HashMap::new(),
            bin_dir: bin_dir.into(),
            busybox_path: None,
            backend: ShellBackend::default(),
        }
    }

    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.env = env;
        self
    }

    pub fn with_busybox(mut self, busybox_path: impl Into<PathBuf>) -> Self {
        self.busybox_path = Some(busybox_path.into());
        self
    }

    pub fn with_backend(mut self, backend: ShellBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Builds the `PATH` value for the child process with `bin_dir` prepended.
    fn build_path(&self) -> String {
        let base_path = self
            .env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();

        let bin = self.bin_dir.to_string_lossy();
        if bin.is_empty() {
            base_path
        } else if base_path.is_empty() {
            bin.into_owned()
        } else {
            format!("{bin}:{base_path}")
        }
    }

    /// Resolves the shell executable and leading arguments for `cmd`.
    fn shell_command(&self, cmd: &str) -> Command {
        let mut command = match &self.backend {
            ShellBackend::WrapperBinary { binary, base_args } => {
                let mut c = Command::new(binary);
                c.args(base_args);
                c.arg(cmd);
                c
            }
            ShellBackend::PosixSpawn => {
                if let Some(ref busybox) = self.busybox_path {
                    let mut c = Command::new(busybox);
                    c.arg("sh").arg("-c").arg(cmd);
                    c
                } else {
                    #[cfg(target_os = "android")]
                    let shell = "/system/bin/sh";
                    #[cfg(not(target_os = "android"))]
                    let shell = "/bin/sh";

                    let mut c = Command::new(shell);
                    c.arg("-c").arg(cmd);
                    c
                }
            }
        };

        command.current_dir(&self.cwd);
        command.env_clear();
        command.envs(&self.env);
        command.env("PATH", self.build_path());
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command.kill_on_drop(true);
        command
    }
}

/// Cancellable shell runner that executes commands inside an [`ExecutionContext`].
pub struct ShellRunner;

impl ShellRunner {
    /// Executes `cmd` inside `ctx` with a millisecond timeout and [`CancellationToken`].
    ///
    /// Pass `timeout_ms == 0` to disable the timeout (cancellation still applies).
    pub async fn exec(
        ctx: &ExecutionContext,
        cmd: &str,
        timeout_ms: u64,
        cancel_token: CancellationToken,
    ) -> Result<ShellOutput, ShellError> {
        if !ctx.cwd.is_dir() {
            return Err(ShellError::InvalidCwd(ctx.cwd.clone()));
        }

        if cancel_token.is_cancelled() {
            return Err(ShellError::Cancelled {
                stdout: String::new(),
                stderr: String::new(),
            });
        }

        let mut command = ctx.shell_command(cmd);
        let mut child = command.spawn()?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut out) = stdout_pipe {
                let _ = out.read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).into_owned()
        });

        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut err) = stderr_pipe {
                let _ = err.read_to_end(&mut buf).await;
            }
            String::from_utf8_lossy(&buf).into_owned()
        });

        let timeout_fut = async {
            if timeout_ms > 0 {
                tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        enum WaitOutcome {
            Exited(std::io::Result<std::process::ExitStatus>),
            Cancelled,
            TimedOut,
        }

        let outcome = tokio::select! {
            res = child.wait() => WaitOutcome::Exited(res),
            _ = cancel_token.cancelled() => WaitOutcome::Cancelled,
            _ = timeout_fut => WaitOutcome::TimedOut,
        };

        match outcome {
            WaitOutcome::Exited(status_res) => {
                let status = status_res?;
                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();
                Ok(ShellOutput {
                    exit_code: status.code().unwrap_or(-1),
                    stdout,
                    stderr,
                })
            }
            WaitOutcome::Cancelled => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();
                Err(ShellError::Cancelled { stdout, stderr })
            }
            WaitOutcome::TimedOut => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();
                Err(ShellError::TimedOut {
                    timeout_ms,
                    stdout,
                    stderr,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn executes_command_with_virtualized_cwd_and_env() {
        let temp_dir = std::env::temp_dir().canonicalize().unwrap();
        let mut env = HashMap::new();
        env.insert("AGENT_TEST_VAR".to_string(), "hello_android".to_string());

        let ctx = ExecutionContext::new(&temp_dir, &temp_dir).with_env(env);
        let original_cwd = std::env::current_dir().unwrap();

        let out = ShellRunner::exec(
            &ctx,
            "pwd && printf '%s' \"$AGENT_TEST_VAR\"",
            5_000,
            CancellationToken::new(),
        )
        .await
        .expect("command should succeed");

        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains(temp_dir.to_string_lossy().as_ref()));
        assert!(out.stdout.contains("hello_android"));
        assert!(out.stderr.is_empty());

        // Verify global process state was not mutated.
        assert_eq!(std::env::current_dir().unwrap(), original_cwd);
        assert!(std::env::var("AGENT_TEST_VAR").is_err());
    }

    #[tokio::test]
    async fn captures_stderr_and_nonzero_exit_code() {
        let temp_dir = std::env::temp_dir();
        let ctx = ExecutionContext::new(&temp_dir, &temp_dir);

        let out = ShellRunner::exec(
            &ctx,
            "echo err_msg >&2; exit 42",
            5_000,
            CancellationToken::new(),
        )
        .await
        .expect("non-zero exit should still return ShellOutput");

        assert_eq!(out.exit_code, 42);
        assert_eq!(out.stderr.trim(), "err_msg");
    }

    #[tokio::test]
    async fn cancels_running_command_via_token() {
        let temp_dir = std::env::temp_dir();
        let ctx = ExecutionContext::new(&temp_dir, &temp_dir);
        let token = CancellationToken::new();
        let cancel_handle = token.clone();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_handle.cancel();
        });

        let start = Instant::now();
        let err = ShellRunner::exec(&ctx, "sleep 10", 10_000, token)
            .await
            .expect_err("command should be cancelled");

        assert!(matches!(err, ShellError::Cancelled { .. }));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "cancellation should abort promptly"
        );
    }

    #[tokio::test]
    async fn times_out_long_running_command() {
        let temp_dir = std::env::temp_dir();
        let ctx = ExecutionContext::new(&temp_dir, &temp_dir);

        let err = ShellRunner::exec(&ctx, "sleep 5", 100, CancellationToken::new())
            .await
            .expect_err("command should time out");

        assert!(matches!(err, ShellError::TimedOut { timeout_ms: 100, .. }));
    }

    #[tokio::test]
    async fn rejects_missing_cwd() {
        let missing = PathBuf::from("/nonexistent_agent_engine_cwd_12345");
        let ctx = ExecutionContext::new(&missing, &missing);

        let err = ShellRunner::exec(&ctx, "echo hi", 1_000, CancellationToken::new())
            .await
            .expect_err("missing cwd should fail");

        assert!(matches!(err, ShellError::InvalidCwd(_)));
    }

    #[tokio::test]
    async fn wrapper_binary_executes_and_cancels() {
        let temp_dir = std::env::temp_dir();
        let ctx = ExecutionContext::new(&temp_dir, &temp_dir).with_backend(
            ShellBackend::WrapperBinary {
                binary: PathBuf::from("/bin/sh"),
                base_args: vec!["-c".to_string()],
            },
        );

        let out = ShellRunner::exec(
            &ctx,
            "printf '%s' wrapped_ok",
            5_000,
            CancellationToken::new(),
        )
        .await
        .expect("wrapper binary command should succeed");

        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, "wrapped_ok");
        assert!(out.stderr.is_empty());

        let token = CancellationToken::new();
        let cancel_handle = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_handle.cancel();
        });

        let start = Instant::now();
        let err = ShellRunner::exec(&ctx, "sleep 10", 10_000, token)
            .await
            .expect_err("wrapper binary command should be cancelled");

        assert!(matches!(err, ShellError::Cancelled { .. }));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "cancellation should abort promptly"
        );
    }
}
