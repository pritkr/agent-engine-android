pub mod gateway;
pub mod harness;
#[cfg(target_os = "android")]
pub mod jni_bridge;

use gateway::{start_gateway_with_dirs, GatewayHandle, ProviderConfig, ProviderGateway};
use harness::{
    AcpHarnessDriver, BoxFuture, ExternalProcessHarness, HarnessConfig, HarnessDriver,
    HarnessError, HarnessRegistry, HarnessStatus, InProcessStub,
};
use harness_acp::AcpConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, OnceLock};
use tokio::runtime::Runtime;

static TRACING_INIT: Once = Once::new();

fn init_tracing() {
    TRACING_INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .with_ansi(false)
            .try_init();
    });
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineConfig {
    #[serde(default)]
    pub provider: ProviderConfig,
    #[serde(default)]
    pub harness: Option<HarnessConfig>,
    #[serde(default)]
    pub password_override: Option<String>,
    #[serde(default)]
    pub workspace_root: Option<PathBuf>,
    #[serde(default)]
    pub bin_dir: Option<PathBuf>,
    #[serde(default)]
    pub ocd_bin_path: Option<String>,
}

pub struct RunningEngine {
    pub runtime: Runtime,
    pub gateway: GatewayHandle,
    pub harnesses: Arc<HarnessRegistry>,
}

struct OcdHarnessDriver(Arc<ExternalProcessHarness>);

impl HarnessDriver for OcdHarnessDriver {
    fn name(&self) -> &str {
        "ocd"
    }

    fn start(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        self.0.start()
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), HarnessError>> {
        self.0.stop()
    }

    fn upstream_base_url(&self) -> Option<String> {
        self.0.upstream_base_url()
    }

    fn status(&self) -> BoxFuture<'_, HarnessStatus> {
        self.0.status()
    }
}

fn resolve_bin(bin_dir: Option<&PathBuf>, name: &str) -> String {
    if let Some(dir) = bin_dir {
        let candidate = dir.join(name);
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    name.to_string()
}

static ENGINE_STATE: OnceLock<Mutex<Option<RunningEngine>>> = OnceLock::new();
static PROVIDER_GATEWAY: OnceLock<Arc<ProviderGateway>> = OnceLock::new();

fn engine_slot() -> &'static Mutex<Option<RunningEngine>> {
    ENGINE_STATE.get_or_init(|| Mutex::new(None))
}

/// Builds the Tokio multi-threaded runtime.
/// On 32-bit targets (e.g. `armv7-linux-androideabi`), caps worker threads to 2
/// to conserve virtual address space and thread stack memory.
pub fn build_tokio_runtime() -> Result<Runtime, String> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    #[cfg(target_pointer_width = "32")]
    builder.worker_threads(2);
    builder
        .thread_name("agent-core-rt")
        .enable_all()
        .build()
        .map_err(|e| format!("failed to build tokio runtime: {e}"))
}

/// Starts the Tokio runtime, optional external harness, and Axum gateway,
/// returning `"<port>:<password>"`.
pub fn start_engine(mut config: EngineConfig, keepalive_fd: Option<i32>) -> Result<String, String> {
    init_tracing();

    let mut slot = engine_slot()
        .lock()
        .map_err(|_| "engine state lock poisoned".to_string())?;

    if let Some(existing) = slot.as_ref() {
        return Ok(format!("{}:{}", existing.gateway.port, existing.gateway.password));
    }

    let runtime = build_tokio_runtime()?;

    let password = config
        .password_override
        .take()
        .unwrap_or_else(gateway::generate_csprng_password);

    let harnesses = Arc::new(HarnessRegistry::new());
    harnesses.register(InProcessStub::new());

    let gateway = runtime.block_on(async {
        let gateway = start_gateway_with_dirs(
            harnesses.clone(),
            config.provider,
            Some(password.clone()),
            config.workspace_root.clone(),
            config.bin_dir.clone(),
        )
        .await?;

        let provider_gateway_url = format!("http://127.0.0.1:{}/proxy/v1", gateway.port);

        let explicit_ocd = config
            .ocd_bin_path
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(str::to_string);

        let mut ocd_cfg = config.harness.take().unwrap_or_else(|| HarnessConfig {
            binary_path: None,
            args: Vec::new(),
            working_dir: config
                .workspace_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".".to_string()),
            server_password: password.clone(),
            upstream_port: None,
            keepalive_pipe_fd: keepalive_fd,
            extra_env: HashMap::new(),
        });

        let has_explicit_harness_bin = ocd_cfg
            .binary_path
            .as_deref()
            .is_some_and(|p| !p.is_empty());

        if let Some(ref ocd_path) = explicit_ocd {
            ocd_cfg.binary_path = Some(ocd_path.clone());
        } else if !has_explicit_harness_bin {
            ocd_cfg.binary_path = Some(resolve_bin(config.bin_dir.as_ref(), "ocd"));
        }

        ocd_cfg.server_password = password.clone();
        if ocd_cfg.keepalive_pipe_fd.is_none() {
            ocd_cfg.keepalive_pipe_fd = keepalive_fd;
        }
        ocd_cfg
            .extra_env
            .entry("OPENCODE_SERVER_PASSWORD".to_string())
            .or_insert_with(|| password.clone());
        ocd_cfg
            .extra_env
            .entry("OPENAI_BASE_URL".to_string())
            .or_insert_with(|| provider_gateway_url.clone());
        ocd_cfg
            .extra_env
            .entry("PROVIDER_GATEWAY_URL".to_string())
            .or_insert(provider_gateway_url);

        harnesses.register(Arc::new(OcdHarnessDriver(ExternalProcessHarness::new(
            ocd_cfg,
        ))));

        let codex_bin = resolve_bin(config.bin_dir.as_ref(), "codex");
        let mut acp_cfg = AcpConfig::new(codex_bin).with_args(["acp"]);
        if let Some(ref ws) = config.workspace_root {
            acp_cfg = acp_cfg.with_cwd(ws);
        }
        harnesses.register(AcpHarnessDriver::new(acp_cfg));

        if explicit_ocd.is_some() || has_explicit_harness_bin {
            harnesses
                .switch_active("ocd")
                .map_err(|e| format!("failed to activate ocd harness: {e}"))?;
        } else {
            harnesses
                .switch_active("in-process-stub")
                .map_err(|e| format!("failed to activate in-process-stub harness: {e}"))?;
        }

        if let Some(active) = harnesses.active_driver() {
            active
                .start()
                .await
                .map_err(|e| format!("failed to start harness: {e}"))?;
        }

        Ok::<GatewayHandle, String>(gateway)
    })?;

    let credentials = format!("{}:{}", gateway.port, gateway.password);
    let _ = PROVIDER_GATEWAY.set(gateway.provider_gateway.clone());

    *slot = Some(RunningEngine {
        runtime,
        gateway,
        harnesses,
    });

    Ok(credentials)
}

/// Evicts pooled outbound HTTP/TLS connections in `ProviderGateway`.
pub fn on_network_changed() -> Result<(), String> {
    if let Some(pg) = PROVIDER_GATEWAY.get() {
        pg.reset_pools()?;
    }
    Ok(())
}

/// Purges unused allocator pages on Android Bionic (`mallopt(M_PURGE, 0)`).
pub fn purge_memory() -> i32 {
    #[cfg(target_os = "android")]
    {
        extern "C" {
            fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
        }
        // Bionic M_PURGE = -101
        const BIONIC_M_PURGE: libc::c_int = -101;
        unsafe { mallopt(BIONIC_M_PURGE, 0) }
    }
    #[cfg(not(target_os = "android"))]
    {
        0
    }
}
