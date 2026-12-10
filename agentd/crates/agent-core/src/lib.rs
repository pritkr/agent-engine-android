pub mod gateway;
pub mod harness;
#[cfg(target_os = "android")]
pub mod jni_bridge;

use gateway::{start_gateway, GatewayHandle, ProviderConfig, ProviderGateway};
use harness::{ExternalProcessHarness, HarnessConfig, HarnessDriver, InProcessStub};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::runtime::Runtime;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineConfig {
    #[serde(default)]
    pub provider: ProviderConfig,
    #[serde(default)]
    pub harness: Option<HarnessConfig>,
    #[serde(default)]
    pub password_override: Option<String>,
}

pub struct RunningEngine {
    pub runtime: Runtime,
    pub gateway: GatewayHandle,
    pub harness: Arc<dyn HarnessDriver>,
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

    let harness: Arc<dyn HarnessDriver> = match config.harness.take() {
        Some(mut hcfg) if hcfg.binary_path.as_deref().is_some_and(|p| !p.is_empty()) => {
            hcfg.server_password = password.clone();
            if hcfg.keepalive_pipe_fd.is_none() {
                hcfg.keepalive_pipe_fd = keepalive_fd;
            }
            ExternalProcessHarness::new(hcfg)
        }
        _ => InProcessStub::new(),
    };

    let gateway = runtime.block_on(async {
        harness
            .start()
            .await
            .map_err(|e| format!("failed to start harness: {e}"))?;
        start_gateway(harness.clone(), config.provider, Some(password)).await
    })?;

    let credentials = format!("{}:{}", gateway.port, gateway.password);
    let _ = PROVIDER_GATEWAY.set(gateway.provider_gateway.clone());

    *slot = Some(RunningEngine {
        runtime,
        gateway,
        harness,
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
