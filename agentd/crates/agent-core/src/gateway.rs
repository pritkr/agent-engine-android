use crate::harness::{HarnessDriver, HarnessStatus};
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
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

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
    pub harness: Arc<dyn HarnessDriver>,
    pub provider_gateway: Arc<ProviderGateway>,
    pub local_client: reqwest::Client,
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
        .route("/mcp", post(mcp_handler).get(mcp_get_handler))
        .route("/proxy/v1/{*path}", any(proxy_v1_handler))
        .route("/proxy/v1", any(proxy_v1_root_handler))
        .fallback(harness_fallback_handler)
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
    harness: Arc<dyn HarnessDriver>,
    provider_config: ProviderConfig,
    password_override: Option<String>,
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
        harness,
        provider_gateway: provider_gateway.clone(),
        local_client,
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
    let harness_status: HarnessStatus = state.harness.status().await;
    Json(json!({
        "status": "ok",
        "port": state.port,
        "driver": state.harness.name(),
        "harness": harness_status,
    }))
}

async fn local_git_handler(
    Path(action): Path<String>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    Json(json!({
        "tool": "git",
        "action": action,
        "status": "ok",
        "payload": payload,
    }))
}

async fn local_search_handler(Json(payload): Json<Value>) -> impl IntoResponse {
    Json(json!({
        "tool": "search",
        "status": "ok",
        "payload": payload,
    }))
}

async fn local_shell_handler(Json(payload): Json<Value>) -> impl IntoResponse {
    Json(json!({
        "tool": "shell",
        "status": "ok",
        "payload": payload,
    }))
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

async fn mcp_handler(Json(req): Json<JsonRpcRequest>) -> impl IntoResponse {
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
            match name {
                "git_status" | "git_diff" | "git_commit" | "search_grep" | "shell_exec" => {
                    json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string(&json!({
                                "tool": name,
                                "arguments": args,
                                "status": "ok"
                            })).unwrap_or_default()
                        }],
                        "isError": false
                    })
                }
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

async fn harness_fallback_handler(
    State(state): State<Arc<GatewayState>>,
    req: Request,
) -> Response {
    let Some(base_url) = state.harness.upstream_base_url() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "no external harness upstream active",
                "driver": state.harness.name()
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
    use crate::harness::InProcessStub;

    async fn spawn_test_gateway() -> (GatewayHandle, reqwest::Client) {
        let harness = InProcessStub::new();
        let handle = start_gateway(harness, ProviderConfig::default(), None)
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
}
