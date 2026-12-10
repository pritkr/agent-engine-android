use harness_acp::{AcpConfig, AcpMessage, AcpToSseMapper, SseEvent};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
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

/// ACP (Agent Client Protocol) stdio harness driver wrapping [`AcpConfig`] and
/// [`AcpToSseMapper`].
pub struct AcpHarnessDriver {
    config: AcpConfig,
    child: Mutex<Option<Child>>,
    mapper: Mutex<AcpToSseMapper>,
}

impl AcpHarnessDriver {
    /// Creates a new [`AcpHarnessDriver`] from the given [`AcpConfig`].
    pub fn new(config: AcpConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            child: Mutex::new(None),
            mapper: Mutex::new(AcpToSseMapper::new("default", "msg-0")),
        })
    }

    /// Returns a reference to the underlying [`AcpConfig`].
    pub fn config(&self) -> &AcpConfig {
        &self.config
    }

    /// Returns the proxy base URL if this driver exposes one (none for stdio ACP).
    pub fn proxy_base_url(&self) -> Option<String> {
        None
    }

    /// Resets the internal [`AcpToSseMapper`] for a new assistant message turn.
    pub async fn start_turn(&self, message_id: impl Into<String>) {
        self.mapper.lock().await.start_turn(message_id);
    }

    /// Translates an [`AcpMessage`] into OpenCode-compatible [`SseEvent`]s.
    pub async fn map_message(&self, msg: &AcpMessage) -> Vec<SseEvent> {
        self.mapper.lock().await.map_message(msg)
    }

    /// Translates a standalone ACP `session/update` payload into [`SseEvent`]s.
    pub async fn map_update(&self, update: &serde_json::Value) -> Vec<SseEvent> {
        self.mapper.lock().await.map_update(update)
    }
}

impl HarnessDriver for AcpHarnessDriver {
    fn name(&self) -> &str {
        "acp"
    }

    fn start(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if let Some(existing) = guard.as_mut() {
                if matches!(existing.try_wait(), Ok(None)) {
                    return Ok(());
                }
                *guard = None;
            }

            let child = self
                .config
                .spawn()
                .map_err(|e| HarnessError(format!("failed to spawn ACP harness: {e}")))?;

            tracing::info!(
                pid = child.id(),
                binary = %self.config.binary_path.display(),
                "started ACP harness process"
            );

            *guard = Some(child);
            Ok(())
        })
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if let Some(mut child) = guard.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                tracing::info!("stopped ACP harness process");
            }
            Ok(())
        })
    }

    fn upstream_base_url(&self) -> Option<String> {
        self.proxy_base_url()
    }

    fn status(&self) -> BoxFuture<'_, HarnessStatus> {
        Box::pin(async {
            let mut guard = self.child.lock().await;
            if let Some(child) = guard.as_mut() {
                match child.try_wait() {
                    Ok(None) => HarnessStatus::Running {
                        port: None,
                        pid: child.id(),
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

/// Status snapshot for a single registered harness driver.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HarnessEntryStatus {
    pub name: String,
    pub active: bool,
    pub status: HarnessStatus,
}

struct HarnessRegistryInner {
    drivers: HashMap<String, Arc<dyn HarnessDriver>>,
    order: Vec<String>,
    active: Option<String>,
}

/// Thread-safe registry of [`HarnessDriver`] instances with an active driver selection.
#[derive(Clone)]
pub struct HarnessRegistry {
    inner: Arc<RwLock<HarnessRegistryInner>>,
}

impl Default for HarnessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessRegistry {
    /// Creates an empty [`HarnessRegistry`].
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HarnessRegistryInner {
                drivers: HashMap::new(),
                order: Vec::new(),
                active: None,
            })),
        }
    }

    /// Registers a [`HarnessDriver`]. The first registered driver becomes active by default.
    pub fn register(&self, driver: Arc<dyn HarnessDriver>) {
        let name = driver.name().to_string();
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !inner.drivers.contains_key(&name) {
            inner.order.push(name.clone());
        }
        inner.drivers.insert(name.clone(), driver);
        if inner.active.is_none() {
            inner.active = Some(name);
        }
    }

    /// Returns the name of the currently active driver, if any.
    pub fn active_name(&self) -> Option<String> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.active.clone()
    }

    /// Returns the currently active driver, if any.
    pub fn active_driver(&self) -> Option<Arc<dyn HarnessDriver>> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner
            .active
            .as_ref()
            .and_then(|name| inner.drivers.get(name).cloned())
    }

    /// Looks up a registered driver by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn HarnessDriver>> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.drivers.get(name).cloned()
    }

    /// Switches the active driver to `name`, returning an error if `name` is not registered.
    pub fn switch_active(&self, name: &str) -> Result<(), HarnessError> {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !inner.drivers.contains_key(name) {
            return Err(HarnessError(format!("unknown harness driver: {name}")));
        }
        inner.active = Some(name.to_string());
        Ok(())
    }

    /// Lists all registered drivers along with their active flag and current status.
    pub async fn list_status(&self) -> Vec<HarnessEntryStatus> {
        let snapshot: Vec<(String, Arc<dyn HarnessDriver>, bool)> = {
            let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
            inner
                .order
                .iter()
                .filter_map(|name| {
                    inner.drivers.get(name).map(|driver| {
                        let active = inner.active.as_deref() == Some(name.as_str());
                        (name.clone(), driver.clone(), active)
                    })
                })
                .collect()
        };

        let mut results = Vec::with_capacity(snapshot.len());
        for (name, driver, active) in snapshot {
            let status = driver.status().await;
            results.push(HarnessEntryStatus {
                name,
                active,
                status,
            });
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn acp_harness_driver_basics_and_mapper() {
        let cfg = AcpConfig::new("/nonexistent/acp-binary");
        let driver = AcpHarnessDriver::new(cfg);

        assert_eq!(driver.name(), "acp");
        assert_eq!(driver.upstream_base_url(), None);
        assert_eq!(driver.proxy_base_url(), None);
        assert_eq!(driver.status().await, HarnessStatus::Stopped);

        let err = driver.start().await.unwrap_err();
        assert!(err.to_string().contains("failed to spawn ACP harness"));

        driver.start_turn("msg-1").await;
        let notif = AcpMessage::notification(
            "session/update",
            Some(json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "hello" }
                }
            })),
        );
        let events = driver.map_message(&notif).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "message.part.updated");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_harness_driver_process_lifecycle() {
        let cfg = AcpConfig::new("sleep").with_args(["10"]);
        let driver = AcpHarnessDriver::new(cfg);

        driver.start().await.expect("start sleep process");
        match driver.status().await {
            HarnessStatus::Running { port, pid } => {
                assert_eq!(port, None);
                assert!(pid.is_some());
            }
            other => panic!("expected Running status, got {other:?}"),
        }

        driver.stop().await.expect("stop sleep process");
        assert_eq!(driver.status().await, HarnessStatus::Stopped);
    }

    #[tokio::test]
    async fn harness_registry_register_switch_and_reject_unknown() {
        let registry = HarnessRegistry::new();
        assert_eq!(registry.active_name(), None);
        assert!(registry.active_driver().is_none());

        let stub = InProcessStub::new();
        let acp = AcpHarnessDriver::new(AcpConfig::new("/usr/bin/env"));

        registry.register(stub);
        assert_eq!(registry.active_name().as_deref(), Some("in-process-stub"));

        registry.register(acp);
        assert_eq!(registry.active_name().as_deref(), Some("in-process-stub"));

        let statuses = registry.list_status().await;
        assert_eq!(
            statuses,
            vec![
                HarnessEntryStatus {
                    name: "in-process-stub".to_string(),
                    active: true,
                    status: HarnessStatus::Stub,
                },
                HarnessEntryStatus {
                    name: "acp".to_string(),
                    active: false,
                    status: HarnessStatus::Stopped,
                },
            ]
        );

        registry.switch_active("acp").expect("switch to acp");
        assert_eq!(registry.active_name().as_deref(), Some("acp"));
        assert_eq!(
            registry.active_driver().map(|d| d.name().to_string()),
            Some("acp".to_string())
        );

        let err = registry
            .switch_active("does-not-exist")
            .expect_err("unknown driver should fail");
        assert!(err.to_string().contains("unknown harness driver"));
        assert_eq!(registry.active_name().as_deref(), Some("acp"));
    }
}
