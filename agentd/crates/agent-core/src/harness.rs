use harness_acp::{
    read_acp_message, write_acp_message, AcpConfig, AcpMessage, AcpToSseMapper, SseEvent,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex};
use tokio::task::JoinHandle;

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
    fn as_acp(&self) -> Option<&AcpHarnessDriver> {
        None
    }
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
    stdin: Mutex<Option<ChildStdin>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    mapper: Arc<Mutex<AcpToSseMapper>>,
    sse_tx: broadcast::Sender<String>,
    next_rpc_id: AtomicI64,
    next_session_seq: AtomicU64,
}

impl AcpHarnessDriver {
    /// Creates a new [`AcpHarnessDriver`] from the given [`AcpConfig`].
    pub fn new(config: AcpConfig) -> Arc<Self> {
        let (sse_tx, _) = broadcast::channel(256);
        Arc::new(Self {
            config,
            child: Mutex::new(None),
            stdin: Mutex::new(None),
            reader_task: Mutex::new(None),
            stderr_task: Mutex::new(None),
            mapper: Arc::new(Mutex::new(AcpToSseMapper::new("default", "msg-0"))),
            sse_tx,
            next_rpc_id: AtomicI64::new(1),
            next_session_seq: AtomicU64::new(1),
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

    /// Subscribes to mapped OpenCode-compatible [`SseEvent`] JSON strings.
    pub fn subscribe_sse(&self) -> broadcast::Receiver<String> {
        self.sse_tx.subscribe()
    }

    /// Creates a new logical ACP session and binds the SSE mapper to it.
    pub async fn create_session(&self) -> Result<String, HarnessError> {
        let seq = self.next_session_seq.fetch_add(1, Ordering::Relaxed);
        let session_id = format!("ses-{seq}");
        *self.mapper.lock().await = AcpToSseMapper::new(&session_id, "msg-0");
        Ok(session_id)
    }

    /// Sends a JSON-RPC `session/prompt` request to the ACP child process `stdin`.
    pub async fn send_prompt(&self, session_id: &str, text: &str) -> Result<String, HarnessError> {
        let mut stdin_guard = self.stdin.lock().await;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| HarnessError("ACP process is not running".to_string()))?;

        let rpc_id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let message_id = format!("msg-{rpc_id}");
        *self.mapper.lock().await = AcpToSseMapper::new(session_id, &message_id);

        let req = AcpMessage::request(
            rpc_id,
            "session/prompt",
            Some(serde_json::json!({
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": text }],
            })),
        );
        write_acp_message(stdin, &req)
            .await
            .map_err(|e| HarnessError(format!("failed to write ACP prompt: {e}")))?;
        Ok(message_id)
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

            if let Some(handle) = self.reader_task.lock().await.take() {
                handle.abort();
            }
            if let Some(handle) = self.stderr_task.lock().await.take() {
                handle.abort();
            }

            let mut child = self
                .config
                .spawn()
                .map_err(|e| HarnessError(format!("failed to spawn ACP harness: {e}")))?;

            let child_stdin = child.stdin.take();
            let child_stdout = child.stdout.take();
            let child_stderr = child.stderr.take();

            *self.stdin.lock().await = child_stdin;

            if let Some(stdout) = child_stdout {
                let mapper = self.mapper.clone();
                let sse_tx = self.sse_tx.clone();
                let handle = tokio::spawn(async move {
                    let mut reader = BufReader::new(stdout);
                    loop {
                        match read_acp_message(&mut reader).await {
                            Ok(Some(msg)) => {
                                let events = mapper.lock().await.map_message(&msg);
                                for ev in events {
                                    if let Ok(json_str) = serde_json::to_string(&ev) {
                                        let _ = sse_tx.send(json_str);
                                    }
                                }
                            }
                            Ok(None) => {
                                tracing::debug!("ACP stdout reached EOF");
                                break;
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "error reading ACP message from stdout");
                                break;
                            }
                        }
                    }
                });
                *self.reader_task.lock().await = Some(handle);
            }

            if let Some(stderr) = child_stderr {
                let handle = tokio::spawn(async move {
                    let mut reader = BufReader::new(stderr);
                    let mut line = String::new();
                    while let Ok(n) = reader.read_line(&mut line).await {
                        if n == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            tracing::debug!(acp_stderr = %trimmed, "ACP stderr");
                        }
                        line.clear();
                    }
                });
                *self.stderr_task.lock().await = Some(handle);
            }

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
            *self.stdin.lock().await = None;
            let mut guard = self.child.lock().await;
            if let Some(mut child) = guard.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                tracing::info!("stopped ACP harness process");
            }
            if let Some(handle) = self.reader_task.lock().await.take() {
                handle.abort();
            }
            if let Some(handle) = self.stderr_task.lock().await.take() {
                handle.abort();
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

    fn as_acp(&self) -> Option<&AcpHarnessDriver> {
        Some(self)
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

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_harness_driver_streams_live_mock_acp_to_sse() {
        let script = r#"IFS= read -r _req && printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello from mock acp"}}}}'"#;
        let cfg = AcpConfig::new("sh").with_args(["-c", script]);
        let driver = AcpHarnessDriver::new(cfg);

        let mut rx = driver.subscribe_sse();
        driver.start().await.expect("start mock acp process");

        let sid = driver.create_session().await.expect("create session");
        let _msg_id = driver
            .send_prompt(&sid, "hello")
            .await
            .expect("send prompt to stdin");

        let raw_event = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for SSE event")
            .expect("broadcast channel should yield event");

        let sse: SseEvent = serde_json::from_str(&raw_event).expect("parse SseEvent JSON");
        assert_eq!(sse.event, "message.part.updated");
        assert_eq!(
            sse.data["properties"]["part"]["text"],
            "hello from mock acp"
        );
        assert_eq!(sse.data["properties"]["part"]["sessionID"], sid);

        driver.stop().await.expect("stop mock acp process");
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
