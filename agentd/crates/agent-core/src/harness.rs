use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HarnessConfig {
    pub binary_path: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_working_dir")]
    pub working_dir: String,
    pub server_password: String,
    #[serde(default)]
    pub upstream_port: Option<u16>,
    #[serde(default)]
    pub keepalive_pipe_fd: Option<i32>,
    #[serde(default)]
    pub extra_env: HashMap<String, String>,
}

fn default_working_dir() -> String {
    ".".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HarnessStatus {
    Running {
        port: Option<u16>,
        pid: Option<u32>,
    },
    Stub,
    Stopped,
}

#[derive(Debug)]
pub struct HarnessError(pub String);

impl std::fmt::Display for HarnessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for HarnessError {}

pub trait HarnessDriver: Send + Sync {
    fn name(&self) -> &str;
    fn start(&self) -> BoxFuture<'_, Result<(), HarnessError>>;
    fn stop(&self) -> BoxFuture<'_, Result<(), HarnessError>>;
    fn upstream_base_url(&self) -> Option<String>;
    fn status(&self) -> BoxFuture<'_, HarnessStatus>;
}

/// In-process stub driver used for testing and standalone control-plane mode
/// when no external harness binary (e.g. `sphinxid/ocd`) is attached.
#[derive(Debug, Default)]
pub struct InProcessStub;

impl InProcessStub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

impl HarnessDriver for InProcessStub {
    fn name(&self) -> &str {
        "in-process-stub"
    }

    fn start(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async { Ok(()) })
    }

    fn upstream_base_url(&self) -> Option<String> {
        None
    }

    fn status(&self) -> BoxFuture<'_, HarnessStatus> {
        Box::pin(async { HarnessStatus::Stub })
    }
}

struct RunningChild {
    child: Child,
    port: Option<u16>,
}

/// External process harness driver (e.g. headless `sphinxid/ocd`, `codex-rs`,
/// or ACP server) managed via `tokio::process::Command` with `OPENCODE_SERVER_PASSWORD`
/// and optional inherited keepalive pipe FD.
pub struct ExternalProcessHarness {
    config: HarnessConfig,
    child: Mutex<Option<RunningChild>>,
}

impl ExternalProcessHarness {
    pub fn new(config: HarnessConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            child: Mutex::new(None),
        })
    }
}

impl HarnessDriver for ExternalProcessHarness {
    fn name(&self) -> &str {
        "external-process"
    }

    fn start(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if guard.is_some() {
                return Ok(());
            }

            let bin = self.config.binary_path.as_deref().ok_or_else(|| {
                HarnessError("ExternalProcessHarness requires binary_path".to_string())
            })?;

            let mut cmd = Command::new(bin);
            cmd.args(&self.config.args)
                .current_dir(&self.config.working_dir)
                .env("OPENCODE_SERVER_PASSWORD", &self.config.server_password)
                .envs(&self.config.extra_env)
                .kill_on_drop(true);

            if let Some(port) = self.config.upstream_port {
                cmd.env("OPENCODE_SERVER_PORT", port.to_string());
            }

            #[cfg(unix)]
            if let Some(fd) = self.config.keepalive_pipe_fd {
                cmd.env("AGENT_KEEPALIVE_FD", fd.to_string());
                // Clear FD_CLOEXEC so the child inherits the keepalive pipe FD.
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            }

            let child = cmd
                .spawn()
                .map_err(|e| HarnessError(format!("failed to spawn harness '{bin}': {e}")))?;

            tracing::info!(
                pid = child.id(),
                port = ?self.config.upstream_port,
                "started external harness process"
            );

            *guard = Some(RunningChild {
                child,
                port: self.config.upstream_port,
            });
            Ok(())
        })
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if let Some(mut running) = guard.take() {
                let _ = running.child.kill().await;
                let _ = running.child.wait().await;
                tracing::info!("stopped external harness process");
            }
            Ok(())
        })
    }

    fn upstream_base_url(&self) -> Option<String> {
        self.config
            .upstream_port
            .map(|p| format!("http://127.0.0.1:{p}"))
    }

    fn status(&self) -> BoxFuture<'_, HarnessStatus> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if let Some(running) = guard.as_mut() {
                match running.child.try_wait() {
                    Ok(None) => HarnessStatus::Running {
                        port: running.port,
                        pid: running.child.id(),
                    },
                    _ => {
                        *guard = None;
                        HarnessStatus::Stopped
                    }
                }
            } else {
                HarnessStatus::Stopped
            }
        })
    }
}
