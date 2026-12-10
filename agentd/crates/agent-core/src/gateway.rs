use crate::harness::{HarnessRegistry, HarnessStatus};
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::TryStreamExt;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tools_git::{GitError, GitService};
use tools_search::{SearchError, SearchService};
use tools_shell::{ExecutionContext, ShellError, ShellRunner};

/// Configuration for the upstream LLM provider proxy (`/proxy/v1/*`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Upstream base URL, e.g. "https://api.openai.com/v1" or "https://api.anthropic.com/v1".
    #[serde(default = "default_provider_base_url")]
    pub base_url: String,
    /// Optional BYOK API key injected as Bearer token when forwarding.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Optional header name for API key (defaults to "authorization" with "Bearer ").
    #[serde(default)]
    pub api_key_header: Option<String>,
    /// Optional HTTP, HTTPS, or SOCKS5 proxy URL (e.g. "socks5h://127.0.0.1:9050").
    #[serde(default)]
    pub proxy_url: Option<String>,
    /// Extra static headers to attach to upstream provider requests.
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
}

fn default_provider_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            base_url: default_provider_base_url(),
            api_key: None,
            api_key_header: None,
            proxy_url: None,
            extra_headers: HashMap::new(),
        }
    }
}

/// Manages outbound `reqwest::Client` instances for BYOK / custom base URL /
/// HTTP-SOCKS5 proxy forwarding, with explicit connection-pool eviction on
/// Android network transitions.
pub struct ProviderGateway {
    config: RwLock<ProviderConfig>,
    client: RwLock<reqwest::Client>,
}

impl ProviderGateway {
    pub fn new(config: ProviderConfig) -> Result<Self, String> {
        let client = Self::build_client(&config)?;
        Ok(Self {
            config: RwLock::new(config),
            client: RwLock::new(client),
        })
    }

    fn build_client(config: &ProviderConfig) -> Result<reqwest::Client, String> {
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .pool_max_idle_per_host(8);

        if let Some(proxy_url) = config.proxy_url.as_deref().filter(|s| !s.is_empty()) {
            let proxy = reqwest::Proxy::all(proxy_url)
                .map_err(|e| format!("invalid proxy_url '{proxy_url}': {e}"))?;
            builder = builder.proxy(proxy);
        }

        builder
            .build()
            .map_err(|e| format!("failed to build reqwest client: {e}"))
    }

    /// Evicts all pooled connections by replacing the underlying `reqwest::Client`.
    /// Called from JNI `nativeOnNetworkChanged` when Android switches networks.
    pub fn reset_pools(&self) -> Result<(), String> {
        let cfg = self
            .config
            .read()
            .map_err(|_| "provider config lock poisoned".to_string())?
            .clone();
        let new_client = Self::build_client(&cfg)?;
        let mut guard = self
            .client
            .write()
            .map_err(|_| "provider client lock poisoned".to_string())?;
        *guard = new_client;
        tracing::info!("ProviderGateway connection pools reset");
        Ok(())
    }

    /// Updates provider configuration at runtime and rebuilds the client pool.
    pub fn update_config(&self, new_config: ProviderConfig) -> Result<(), String> {
        let new_client = Self::build_client(&new_config)?;
        {
            let mut cfg_guard = self
                .config
                .write()
                .map_err(|_| "provider config lock poisoned".to_string())?;
            *cfg_guard = new_config;
        }
        let mut client_guard = self
            .client
            .write()
            .map_err(|_| "provider client lock poisoned".to_string())?;
        *client_guard = new_client;
        Ok(())
    }

    /// Returns a snapshot of the current provider configuration.
    pub fn get_config(&self) -> Result<ProviderConfig, String> {
        self.config
            .read()
            .map(|g| g.clone())
            .map_err(|_| "provider config lock poisoned".to_string())
    }

    /// Returns a JSON representation of the current provider configuration with `api_key` redacted.
    pub fn redacted_config(&self) -> Result<Value, String> {
        let cfg = self.get_config()?;
        let has_api_key = cfg.api_key.as_deref().is_some_and(|k| !k.is_empty());
        Ok(json!({
            "base_url": cfg.base_url,
            "api_key": if has_api_key { json!("***REDACTED***") } else { Value::Null },
            "has_api_key": has_api_key,
            "api_key_header": cfg.api_key_header,
            "proxy_url": cfg.proxy_url,
            "extra_headers": cfg.extra_headers,
        }))
    }

    pub async fn forward(&self, subpath: &str, req: Request) -> Response {
        let (cfg, client) = {
            let cfg = match self.config.read() {
                Ok(g) => g.clone(),
                Err(_) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "config lock poisoned")
                        .into_response()
                }
            };
            let client = match self.client.read() {
                Ok(g) => g.clone(),
                Err(_) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "client lock poisoned")
                        .into_response()
                }
            };
            (cfg, client)
        };

        let base = cfg.base_url.trim_end_matches('/');
        let path = subpath.trim_start_matches('/');
        let query = req
            .uri()
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let target_url = if path.is_empty() {
            format!("{base}{query}")
        } else {
            format!("{base}/{path}{query}")
        };

        let method = req.method().clone();
        let incoming_headers = req.headers().clone();

        let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("failed to read request body: {e}"),
                )
                    .into_response();
            }
        };

        let mut upstream = client.request(method, &target_url);

        for (name, value) in &incoming_headers {
            if is_hop_by_hop_or_auth(name) {
                continue;
            }
            upstream = upstream.header(name, value);
        }

        if let Some(api_key) = cfg.api_key.as_deref().filter(|k| !k.is_empty()) {
            if let Some(custom_hdr) = cfg.api_key_header.as_deref().filter(|h| !h.is_empty()) {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(custom_hdr.as_bytes()),
                    HeaderValue::from_str(api_key),
                ) {
                    upstream = upstream.header(hn, hv);
                }
            } else {
                upstream = upstream.header(header::AUTHORIZATION, format!("Bearer {api_key}"));
            }
        }

        for (k, v) in &cfg.extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                upstream = upstream.header(hn, hv);
            }
        }

        if !body_bytes.is_empty() {
            upstream = upstream.body(body_bytes);
        }

        let resp = match upstream.send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, url = %target_url, "upstream provider request failed");
                return (StatusCode::BAD_GATEWAY, format!("upstream error: {e}")).into_response();
            }
        };

        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let mut resp_headers = HeaderMap::new();
        for (name, value) in resp.headers() {
            if !is_hop_by_hop_or_auth(name) {
                resp_headers.insert(name.clone(), value.clone());
            }
        }

        let stream = resp.bytes_stream().map_err(std::io::Error::other);
        let body = Body::from_stream(stream);
        let mut response = Response::new(body);
        *response.status_mut() = status;
        *response.headers_mut() = resp_headers;
        response
    }
}

fn is_hop_by_hop_or_auth(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "host"
            | "authorization"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

#[derive(Clone)]
pub struct GatewayState {
    pub port: u16,
    pub password: String,
    pub harnesses: Arc<HarnessRegistry>,
    pub provider_gateway: Arc<ProviderGateway>,
    pub local_client: reqwest::Client,
    pub workspace_root: Option<PathBuf>,
}

/// Generates a 32-character CSPRNG hex password for `opencode:<password>`.
pub fn generate_csprng_password() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct GatewayHandle {
    pub port: u16,
    pub password: String,
    pub provider_gateway: Arc<ProviderGateway>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl GatewayHandle {
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Builds the Axum router with strict `Host: 127.0.0.1:<port>` and
/// constant-time HTTP Basic Auth (`opencode:<password>`) enforcement.
pub fn build_router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/local/git/{*action}", post(local_git_handler))
        .route("/local/search", post(local_search_handler))
        .route("/local/shell", post(local_shell_handler))
        .route(
            "/local/provider",
            get(get_local_provider_handler).post(post_local_provider_handler),
        )
        .route("/local/harnesses", get(get_local_harnesses_handler))
        .route(
            "/local/harnesses/active",
            post(post_local_harnesses_active_handler),
        )
        .route("/local/workspaces", get(local_workspaces_handler))
        .route("/mcp", post(mcp_handler).get(mcp_get_handler))
        .route("/proxy/v1/{*path}", any(proxy_v1_handler))
        .route("/proxy/v1", any(proxy_v1_root_handler))
        .fallback(proxy_to_harness)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            basic_auth_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            host_validation_middleware,
        ))
        .with_state(state)
}

/// Binds `127.0.0.1:0` and spawns the Axum gateway onto the current Tokio runtime.
pub async fn start_gateway(
    harnesses: Arc<HarnessRegistry>,
    provider_config: ProviderConfig,
    password_override: Option<String>,
) -> Result<GatewayHandle, String> {
    start_gateway_with_workspace(harnesses, provider_config, password_override, None).await
}

/// Binds `127.0.0.1:0` and spawns the Axum gateway with an optional workspace root.
pub async fn start_gateway_with_workspace(
    harnesses: Arc<HarnessRegistry>,
    provider_config: ProviderConfig,
    password_override: Option<String>,
    workspace_root: Option<PathBuf>,
) -> Result<GatewayHandle, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind 127.0.0.1:0: {e}"))?;
    let addr: SocketAddr = listener
        .local_addr()
        .map_err(|e| format!("failed to get local_addr: {e}"))?;
    let port = addr.port();
    let password = password_override.unwrap_or_else(generate_csprng_password);
    let provider_gateway = Arc::new(ProviderGateway::new(provider_config)?);
    let local_client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("failed to build local harness client: {e}"))?;

    let state = Arc::new(GatewayState {
        port,
        password: password.clone(),
        harnesses,
        provider_gateway: provider_gateway.clone(),
        local_client,
        workspace_root,
    });

    let app = build_router(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        });
        if let Err(e) = server.await {
            tracing::error!(error = %e, "axum gateway exited with error");
        }
    });

    tracing::info!(port, "agent-core gateway listening on 127.0.0.1");

    Ok(GatewayHandle {
        port,
        password,
        provider_gateway,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn host_validation_middleware(
    State(state): State<Arc<GatewayState>>,
    req: Request,
    next: Next,
) -> Response {
    let expected_host = format!("127.0.0.1:{}", state.port);
    let host_ok = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h == expected_host)
        .unwrap_or(false);

    if !host_ok {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "invalid or missing Host header" })),
        )
            .into_response();
    }

    next.run(req).await
}

async fn basic_auth_middleware(
    State(state): State<Arc<GatewayState>>,
    req: Request,
    next: Next,
) -> Response {
    let expected = format!("opencode:{}", state.password);
    let authorized = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Basic "))
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .map(|decoded| bool::from(decoded.as_slice().ct_eq(expected.as_bytes())))
        .unwrap_or(false);

    if !authorized {
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"agent-core\""),
        );
        return resp;
    }

    next.run(req).await
}

async fn health_handler(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    let (driver_name, harness_status) = match state.harnesses.active_driver() {
        Some(driver) => (driver.name().to_string(), driver.status().await),
        None => ("none".to_string(), HarnessStatus::Stopped),
    };
    Json(json!({
        "status": "ok",
        "port": state.port,
        "driver": driver_name,
        "harness": harness_status,
    }))
}

#[derive(Deserialize)]
struct SwitchHarnessRequest {
    name: String,
}

async fn get_local_harnesses_handler(State(state): State<Arc<GatewayState>>) -> Response {
    let active = state.harnesses.active_name();
    let harnesses = state.harnesses.list_status().await;
    Json(json!({
        "active": active,
        "harnesses": harnesses,
    }))
    .into_response()
}

async fn post_local_harnesses_active_handler(
    State(state): State<Arc<GatewayState>>,
    Json(payload): Json<SwitchHarnessRequest>,
) -> Response {
    let name = payload.name.trim();
    if name.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "missing 'name'");
    }
    match state.harnesses.switch_active(name) {
        Ok(()) => Json(json!({
            "status": "ok",
            "active": name,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::NOT_FOUND, e.to_string()),
    }
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

async fn run_git_action(action: &str, payload: &Value) -> Result<Value, (StatusCode, String)> {
    let repo_path = payload
        .get("repo_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "missing 'repo_path'".to_string()))?
        .to_string();

    match action {
        "status" => {
            let res = tokio::task::spawn_blocking(move || GitService::status(&repo_path))
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(|e| {
                    let st = if matches!(e, GitError::InvalidRepo(_)) {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    (st, e.to_string())
                })?;
            serde_json::to_value(res)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        "diff" => {
            let staged_filter = payload.get("staged").and_then(|v| v.as_bool());
            let mut diffs = tokio::task::spawn_blocking(move || GitService::diff(&repo_path))
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(|e| {
                    let st = if matches!(e, GitError::InvalidRepo(_)) {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    (st, e.to_string())
                })?;
            if let Some(staged) = staged_filter {
                diffs.retain(|d| d.staged == staged);
            }
            serde_json::to_value(diffs)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        "log" => {
            let limit = payload
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20) as usize;
            let commits =
                tokio::task::spawn_blocking(move || GitService::log(&repo_path, limit))
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                    .map_err(|e| {
                        let st = if matches!(e, GitError::InvalidRepo(_)) {
                            StatusCode::BAD_REQUEST
                        } else {
                            StatusCode::INTERNAL_SERVER_ERROR
                        };
                        (st, e.to_string())
                    })?;
            serde_json::to_value(commits)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        "commit" => {
            let message = payload
                .get("message")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or((StatusCode::BAD_REQUEST, "missing 'message'".to_string()))?
                .to_string();
            let commit =
                tokio::task::spawn_blocking(move || GitService::commit(&repo_path, &message))
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                    .map_err(|e| {
                        let st = if matches!(e, GitError::InvalidRepo(_)) {
                            StatusCode::BAD_REQUEST
                        } else {
                            StatusCode::INTERNAL_SERVER_ERROR
                        };
                        (st, e.to_string())
                    })?;
            serde_json::to_value(commit)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        "fallback" => {
            let args: Vec<String> = payload
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let git_bin_path = payload
                .get("git_bin_path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("git");
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = GitService::run_fallback_git(&repo_path, &arg_refs, git_bin_path)
                .await
                .map_err(|e| {
                    let st = if matches!(e, GitError::InvalidRepo(_)) {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    (st, e.to_string())
                })?;
            serde_json::to_value(out)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        other => Err((
            StatusCode::BAD_REQUEST,
            format!("unknown git action: {other}"),
        )),
    }
}

async fn run_search(payload: &Value) -> Result<Value, (StatusCode, String)> {
    let root = payload
        .get("root")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "missing 'root'".to_string()))?
        .to_string();
    let pattern = payload
        .get("pattern")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "missing 'pattern'".to_string()))?
        .to_string();
    let max_results = payload
        .get("max_results")
        .and_then(|v| v.as_u64())
        .unwrap_or(100) as usize;

    let matches =
        tokio::task::spawn_blocking(move || SearchService::search(&root, &pattern, max_results))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| {
                let st = match e {
                    SearchError::InvalidRoot(_) | SearchError::InvalidPattern(_) => {
                        StatusCode::BAD_REQUEST
                    }
                    SearchError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                (st, e.to_string())
            })?;

    serde_json::to_value(matches).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn run_shell(state: &GatewayState, payload: &Value) -> Result<Value, (StatusCode, String)> {
    let cmd = payload
        .get("command")
        .or_else(|| payload.get("cmd"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "missing 'command'".to_string()))?
        .to_string();

    let cwd = payload
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| state.workspace_root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir()));

    let bin_dir = payload
        .get("bin_dir")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_default();

    let mut ctx = ExecutionContext::new(cwd, bin_dir);
    if let Some(env_obj) = payload.get("env").and_then(|v| v.as_object()) {
        let env_map: HashMap<String, String> = env_obj
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect();
        ctx = ctx.with_env(env_map);
    }
    if let Some(busybox) = payload
        .get("busybox_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        ctx = ctx.with_busybox(busybox);
    }

    let timeout_ms = payload
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(30_000);

    let out = ShellRunner::exec(&ctx, &cmd, timeout_ms, Default::default())
        .await
        .map_err(|e| {
            let st = match e {
                ShellError::InvalidCwd(_) => StatusCode::BAD_REQUEST,
                ShellError::TimedOut { .. } => StatusCode::GATEWAY_TIMEOUT,
                ShellError::Cancelled { .. } => StatusCode::REQUEST_TIMEOUT,
                ShellError::Spawn(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (st, e.to_string())
        })?;

    serde_json::to_value(out).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn local_git_handler(
    Path(action): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let action = action.trim_start_matches('/');
    match run_git_action(action, &payload).await {
        Ok(result) => Json(json!({
            "tool": "git",
            "action": action,
            "status": "ok",
            "result": result,
        }))
        .into_response(),
        Err((status, msg)) => json_error(status, msg),
    }
}

async fn local_search_handler(Json(payload): Json<Value>) -> Response {
    match run_search(&payload).await {
        Ok(matches) => Json(json!({
            "tool": "search",
            "status": "ok",
            "matches": matches,
        }))
        .into_response(),
        Err((status, msg)) => json_error(status, msg),
    }
}

async fn local_shell_handler(
    State(state): State<Arc<GatewayState>>,
    Json(payload): Json<Value>,
) -> Response {
    match run_shell(&state, &payload).await {
        Ok(result) => Json(json!({
            "tool": "shell",
            "status": "ok",
            "result": result,
        }))
        .into_response(),
        Err((status, msg)) => json_error(status, msg),
    }
}

async fn get_local_provider_handler(State(state): State<Arc<GatewayState>>) -> Response {
    match state.provider_gateway.redacted_config() {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_local_provider_handler(
    State(state): State<Arc<GatewayState>>,
    Json(new_config): Json<ProviderConfig>,
) -> Response {
    if let Err(e) = state.provider_gateway.update_config(new_config) {
        return json_error(StatusCode::BAD_REQUEST, e);
    }
    match state.provider_gateway.redacted_config() {
        Ok(cfg) => Json(json!({
            "status": "ok",
            "provider": cfg,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn local_workspaces_handler(State(state): State<Arc<GatewayState>>) -> Response {
    let Some(root) = state.workspace_root.as_ref() else {
        return Json(json!({
            "workspace_root": Value::Null,
            "workspaces": [],
        }))
        .into_response();
    };

    let mut workspaces = Vec::new();
    if root.is_dir() {
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let path = entry.path().to_string_lossy().into_owned();
                    workspaces.push(json!({
                        "name": name,
                        "path": path,
                    }));
                }
            }
        }
    }
    workspaces.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });

    Json(json!({
        "workspace_root": root.to_string_lossy(),
        "workspaces": workspaces,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

async fn mcp_get_handler() -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({
            "jsonrpc": "2.0",
            "error": { "code": -32601, "message": "Use POST /mcp for Streamable HTTP JSON-RPC" }
        })),
    )
}

async fn mcp_handler(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<JsonRpcRequest>,
) -> impl IntoResponse {
    let id = req.id.clone().unwrap_or(Value::Null);

    let result = match req.method.as_str() {
        "initialize" => json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "agent-core-mcp",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
        "notifications/initialized" => {
            return StatusCode::NO_CONTENT.into_response();
        }
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": mcp_tool_definitions()
        }),
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = req.params.get("arguments").cloned().unwrap_or(json!({}));
            let tool_result = match name {
                "git_status" => run_git_action("status", &args).await,
                "git_diff" => run_git_action("diff", &args).await,
                "git_commit" => run_git_action("commit", &args).await,
                "search_grep" => run_search(&args).await,
                "shell_exec" => run_shell(&state, &args).await,
                _ => {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32602,
                                "message": format!("unknown tool: {name}")
                            }
                        })),
                    )
                        .into_response();
                }
            };

            match tool_result {
                Ok(val) => json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string(&val).unwrap_or_default()
                    }],
                    "isError": false
                }),
                Err((_status, err_msg)) => json!({
                    "content": [{
                        "type": "text",
                        "text": err_msg
                    }],
                    "isError": true
                }),
            }
        }
        other => {
            return (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("method not found: {other}")
                    }
                })),
            )
                .into_response();
        }
    };

    Json(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    }))
    .into_response()
}

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "git_status",
            "description": "Inspect working tree status for a repository using tools-git",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "description": "Path to git repository" }
                },
                "required": ["repo_path"]
            }
        },
        {
            "name": "git_diff",
            "description": "Compute unified diff for a repository using tools-git",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "staged": { "type": "boolean" }
                },
                "required": ["repo_path"]
            }
        },
        {
            "name": "git_commit",
            "description": "Create a git commit in the repository using tools-git",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["repo_path", "message"]
            }
        },
        {
            "name": "search_grep",
            "description": "Search workspace files with ripgrep-based tools-search",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "root": { "type": "string" },
                    "pattern": { "type": "string" }
                },
                "required": ["root", "pattern"]
            }
        },
        {
            "name": "shell_exec",
            "description": "Execute a cancellable command in ExecutionContext via tools-shell",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeout_ms": { "type": "integer" }
                },
                "required": ["command"]
            }
        }
    ])
}

async fn proxy_v1_handler(
    State(state): State<Arc<GatewayState>>,
    Path(path): Path<String>,
    req: Request,
) -> Response {
    state.provider_gateway.forward(&path, req).await
}

async fn proxy_v1_root_handler(State(state): State<Arc<GatewayState>>, req: Request) -> Response {
    state.provider_gateway.forward("", req).await
}

async fn proxy_to_harness(State(state): State<Arc<GatewayState>>, req: Request) -> Response {
    let Some(driver) = state.harnesses.active_driver() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "no active harness driver"
            })),
        )
            .into_response();
    };
    let Some(base_url) = driver.upstream_base_url() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "no external harness upstream active",
                "driver": driver.name()
            })),
        )
            .into_response();
    };

    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("{}{}", base_url.trim_end_matches('/'), path_and_query);
    let method: Method = req.method().clone();
    let incoming_headers = req.headers().clone();

    let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("failed to read request body: {e}"),
            )
                .into_response();
        }
    };

    let mut upstream = state.local_client.request(method, &target_url);
    for (name, value) in &incoming_headers {
        if name != header::HOST {
            upstream = upstream.header(name, value);
        }
    }
    if !body_bytes.is_empty() {
        upstream = upstream.body(body_bytes);
    }

    let resp = match upstream.send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("harness upstream error: {e}") })),
            )
                .into_response();
        }
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp_headers = HeaderMap::new();
    for (name, value) in resp.headers() {
        if !is_hop_by_hop_or_auth(name) {
            resp_headers.insert(name.clone(), value.clone());
        }
    }
    let stream = resp.bytes_stream().map_err(std::io::Error::other);
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = resp_headers;
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{AcpHarnessDriver, InProcessStub};
    use harness_acp::AcpConfig;

    fn test_registry() -> Arc<HarnessRegistry> {
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(InProcessStub::new());
        registry
    }

    async fn spawn_test_gateway() -> (GatewayHandle, reqwest::Client) {
        let harnesses = test_registry();
        let handle = start_gateway(harnesses, ProviderConfig::default(), None)
            .await
            .expect("gateway should start");
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client should build");
        (handle, client)
    }

    #[tokio::test]
    async fn enforces_basic_auth() {
        let (mut handle, client) = spawn_test_gateway().await;
        let url = format!("http://127.0.0.1:{}/health", handle.port);

        // Missing auth -> 401
        let res = client.get(&url).send().await.unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Wrong password -> 401
        let res = client
            .get(&url)
            .basic_auth("opencode", Some("wrong-password"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Valid auth -> 200
        let res = client
            .get(&url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["port"], handle.port);

        handle.shutdown();
    }

    #[tokio::test]
    async fn enforces_strict_host_header() {
        let (mut handle, client) = spawn_test_gateway().await;
        let url = format!("http://127.0.0.1:{}/health", handle.port);

        // Spoofed Host header -> 403 Forbidden
        let res = client
            .get(&url)
            .header(reqwest::header::HOST, "evil.example.com:8080")
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::FORBIDDEN);

        // localhost instead of 127.0.0.1:<port> -> 403 Forbidden
        let res = client
            .get(&url)
            .header(reqwest::header::HOST, format!("localhost:{}", handle.port))
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::FORBIDDEN);

        handle.shutdown();
    }

    #[tokio::test]
    async fn mcp_tools_list_returns_local_tools() {
        let (mut handle, client) = spawn_test_gateway().await;
        let url = format!("http://127.0.0.1:{}/mcp", handle.port);

        let res = client
            .post(&url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": {}
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);

        let tools = body["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"git_status"));
        assert!(names.contains(&"git_diff"));
        assert!(names.contains(&"git_commit"));
        assert!(names.contains(&"search_grep"));
        assert!(names.contains(&"shell_exec"));

        handle.shutdown();
    }

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agent_core_gw_{name}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn mcp_tools_call_search_grep_finds_matches() {
        let (mut handle, client) = spawn_test_gateway().await;
        let dir = make_temp_dir("search");
        std::fs::write(
            dir.join("sample.rs"),
            "fn agent_core_test_marker() {}\nfn other() {}\n",
        )
        .unwrap();

        let url = format!("http://127.0.0.1:{}/mcp", handle.port);
        let res = client
            .post(&url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "search_grep",
                    "arguments": {
                        "root": dir.to_string_lossy(),
                        "pattern": "agent_core_test_marker"
                    }
                }
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false);

        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        let matches: Vec<Value> = serde_json::from_str(text).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["line_number"], 1);
        assert!(matches[0]["line_text"]
            .as_str()
            .unwrap()
            .contains("agent_core_test_marker"));

        let _ = std::fs::remove_dir_all(&dir);
        handle.shutdown();
    }

    #[tokio::test]
    async fn mcp_tools_call_shell_exec_runs_command() {
        let (mut handle, client) = spawn_test_gateway().await;
        let dir = make_temp_dir("shell");

        let url = format!("http://127.0.0.1:{}/mcp", handle.port);
        let res = client
            .post(&url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "shell_exec",
                    "arguments": {
                        "command": "echo hello_mcp_shell",
                        "cwd": dir.to_string_lossy(),
                        "timeout_ms": 5000
                    }
                }
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false);

        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        let out: Value = serde_json::from_str(text).unwrap();
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "hello_mcp_shell");

        let _ = std::fs::remove_dir_all(&dir);
        handle.shutdown();
    }

    #[tokio::test]
    async fn local_provider_get_redacts_api_key_and_post_updates_config() {
        let harnesses = test_registry();
        let initial = ProviderConfig {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: Some("sk-secret-initial".to_string()),
            ..Default::default()
        };
        let mut handle = start_gateway(harnesses, initial, None)
            .await
            .expect("gateway should start");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{}/local/provider", handle.port);

        let get_res = client
            .get(&url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(get_res.status(), reqwest::StatusCode::OK);
        let get_body: Value = get_res.json().await.unwrap();
        assert_eq!(get_body["base_url"], "https://api.openai.com/v1");
        assert_eq!(get_body["has_api_key"], true);
        assert_ne!(get_body["api_key"], "sk-secret-initial");
        assert_eq!(get_body["api_key"], "***REDACTED***");

        let post_res = client
            .post(&url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({
                "base_url": "https://api.anthropic.com/v1",
                "api_key": "sk-updated-secret",
                "api_key_header": "x-api-key"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(post_res.status(), reqwest::StatusCode::OK);
        let post_body: Value = post_res.json().await.unwrap();
        assert_eq!(post_body["status"], "ok");
        assert_eq!(
            post_body["provider"]["base_url"],
            "https://api.anthropic.com/v1"
        );
        assert_eq!(post_body["provider"]["api_key"], "***REDACTED***");

        let verify_res = client
            .get(&url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        let verify_body: Value = verify_res.json().await.unwrap();
        assert_eq!(verify_body["base_url"], "https://api.anthropic.com/v1");
        assert_eq!(verify_body["api_key_header"], "x-api-key");
        assert_eq!(verify_body["has_api_key"], true);
        assert_eq!(verify_body["api_key"], "***REDACTED***");

        handle.shutdown();
    }

    #[tokio::test]
    async fn local_workspaces_lists_subdirectories() {
        let root = make_temp_dir("workspaces");
        std::fs::create_dir(root.join("alpha")).unwrap();
        std::fs::create_dir(root.join("beta")).unwrap();
        std::fs::write(root.join("not_a_dir.txt"), "hi").unwrap();

        let harnesses = test_registry();
        let mut handle = start_gateway_with_workspace(
            harnesses,
            ProviderConfig::default(),
            None,
            Some(root.clone()),
        )
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{}/local/workspaces", handle.port);

        let res = client
            .get(&url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        let names: Vec<&str> = body["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["name"].as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);

        let _ = std::fs::remove_dir_all(&root);
        handle.shutdown();
    }

    #[tokio::test]
    async fn local_harnesses_lists_and_switches_active_driver() {
        let harnesses = Arc::new(HarnessRegistry::new());
        harnesses.register(InProcessStub::new());
        harnesses.register(AcpHarnessDriver::new(AcpConfig::new("codex").with_args(["acp"])));

        let mut handle = start_gateway(harnesses, ProviderConfig::default(), None)
            .await
            .expect("gateway should start");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let list_url = format!("http://127.0.0.1:{}/local/harnesses", handle.port);
        let switch_url = format!("http://127.0.0.1:{}/local/harnesses/active", handle.port);

        let list_res = client
            .get(&list_url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(list_res.status(), reqwest::StatusCode::OK);
        let list_body: Value = list_res.json().await.unwrap();
        assert_eq!(list_body["active"], "in-process-stub");
        let entries = list_body["harnesses"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["name"], "in-process-stub");
        assert_eq!(entries[0]["active"], true);
        assert_eq!(entries[1]["name"], "acp");
        assert_eq!(entries[1]["active"], false);

        // Switch active driver to "acp"
        let switch_res = client
            .post(&switch_url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({ "name": "acp" }))
            .send()
            .await
            .unwrap();
        assert_eq!(switch_res.status(), reqwest::StatusCode::OK);
        let switch_body: Value = switch_res.json().await.unwrap();
        assert_eq!(switch_body["status"], "ok");
        assert_eq!(switch_body["active"], "acp");

        // Verify GET /local/harnesses reflects the switch
        let verify_res = client
            .get(&list_url)
            .basic_auth("opencode", Some(&handle.password))
            .send()
            .await
            .unwrap();
        assert_eq!(verify_res.status(), reqwest::StatusCode::OK);
        let verify_body: Value = verify_res.json().await.unwrap();
        assert_eq!(verify_body["active"], "acp");
        assert_eq!(verify_body["harnesses"][0]["active"], false);
        assert_eq!(verify_body["harnesses"][1]["active"], true);

        // Reject unknown driver with 404 Not Found
        let bad_res = client
            .post(&switch_url)
            .basic_auth("opencode", Some(&handle.password))
            .json(&json!({ "name": "nonexistent" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_res.status(), reqwest::StatusCode::NOT_FOUND);

        handle.shutdown();
    }
}
