# `agent-core` Gateway & MCP API Reference

`libagent_core.so` runs an Axum HTTP/1.1 gateway bound exclusively to `127.0.0.1:<port>` (ephemeral port `0` assigned by the OS at startup).

---

## 1. Transport, Addressing & Security

Every request to the gateway is validated by two outer middleware layers (`agentd/crates/agent-core/src/gateway.rs`):

1. **Strict `Host` Header Validation (`host_validation_middleware`)**:
   - The `Host` header **must** match `127.0.0.1:<port>` exactly.
   - Requests with any other `Host` (including `localhost:<port>` or missing `Host`) are rejected with `403 Forbidden`:
     ```json
     { "error": "invalid or missing Host header" }
     ```
2. **Constant-Time HTTP Basic Auth (`basic_auth_middleware`)**:
   - Requests **must** include `Authorization: Basic <base64("opencode:<password>")>`, where `<password>` is a 32-character CSPRNG hex string generated at startup (or `password_override`).
   - Verified with `subtle::ConstantTimeEq`. Failures return `401 Unauthorized` with `WWW-Authenticate: Basic realm="agent-core"`:
     ```json
     { "error": "unauthorized" }
     ```

---

## 2. `/mcp` — Streamable HTTP JSON-RPC 2.0

The `/mcp` endpoint implements the Model Context Protocol over Streamable HTTP (`protocolVersion: "2025-03-26"`).

- **`GET /mcp`**: Returns `405 Method Not Allowed` with JSON-RPC error `-32601` (`"Use POST /mcp for Streamable HTTP JSON-RPC"`).
- **`POST /mcp`**: Accepts a JSON-RPC 2.0 request object (`jsonrpc`, `id`, `method`, `params`).

### Supported Methods

| Method | Request `params` | Response / Behavior |
| :--- | :--- | :--- |
| `initialize` | `{}` (optional client info) | Returns `protocolVersion: "2025-03-26"`, `capabilities: { "tools": { "listChanged": false } }`, `serverInfo: { "name": "agent-core-mcp", "version": "<crate-version>" }`. |
| `notifications/initialized` | `{}` | Returns `204 No Content`. |
| `ping` | `{}` | Returns `{}` in `result`. |
| `tools/list` | `{}` | Returns `{ "tools": [...] }` listing all 5 local tools below. |
| `tools/call` | `{ "name": "<tool>", "arguments": { ... } }` | Invokes the named tool and returns `{ "content": [{ "type": "text", "text": "<json>" }], "isError": false }`. Unknown tools return JSON-RPC error `-32602`. |

Unknown methods return JSON-RPC error `-32601` (`"method not found: <method>"`).

### Exposed MCP Tools (`tools/list`)

1. **`git_status`** — Inspect working tree status for a repository using `tools-git`.
   - `inputSchema`: `{ "repo_path": string }` (required: `["repo_path"]`).
2. **`git_diff`** — Compute unified diff for a repository using `tools-git`.
   - `inputSchema`: `{ "repo_path": string, "staged": boolean }` (required: `["repo_path"]`).
3. **`git_commit`** — Create a git commit in the repository using `tools-git`.
   - `inputSchema`: `{ "repo_path": string, "message": string }` (required: `["repo_path", "message"]`).
4. **`search_grep`** — Search workspace files with ripgrep-based `tools-search`.
   - `inputSchema`: `{ "root": string, "pattern": string }` (required: `["root", "pattern"]`).
5. **`shell_exec`** — Execute a cancellable command in `ExecutionContext` via `tools-shell`.
   - `inputSchema`: `{ "command": string, "cwd": string, "timeout_ms": integer }` (required: `["command"]`).

#### Example `tools/list` Request

```http
POST /mcp HTTP/1.1
Host: 127.0.0.1:43210
Authorization: Basic b3BlbmNvZGU6MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=
Content-Type: application/json

{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/list",
  "params": {}
}
```

---

## 3. `/local/*` — Direct Local Tool Endpoints

In addition to `/mcp`, `agent-core` exposes direct `POST` JSON endpoints for local tool execution:

### `POST /local/git/{*action}`

- Dispatches local git operations backed by `tools-git` (`GitService`: `status`, `diff`, `log`, `commit`, and `run_fallback_git` for Bionic `git` ELF delegation).
- Automatically applies `/storage/emulated/0` FUSE overrides (`core.fileMode=false`, `core.symlinks=false`) and 32-bit `armv7` pack limits (`core.packedGitWindowSize=16m`, `core.packedGitLimit=64m`, `pack.windowMemory=32m`).
- **Response** (`gateway.rs` handler):
  ```json
  {
    "tool": "git",
    "action": "<action>",
    "status": "ok",
    "payload": { ... }
  }
  ```

### `POST /local/search`

- Dispatches workspace regex search backed by `tools-search` (`SearchService::search`).
- Caps `WalkBuilder` threads to `2` on `/storage/emulated/0` (FUSE) and disables `mmap` (`MmapChoice::never()`) on 32-bit `armv7` targets.
- **Response** (`gateway.rs` handler):
  ```json
  {
    "tool": "search",
    "status": "ok",
    "payload": { ... }
  }
  ```

### `POST /local/shell`

- Dispatches command execution backed by `tools-shell` (`ShellRunner::exec` in an isolated `ExecutionContext` with `bin_dir` prepended to `PATH`, optional Bionic `busybox` `sh -c`, timeout, and `CancellationToken`).
- **Response** (`gateway.rs` handler):
  ```json
  {
    "tool": "shell",
    "status": "ok",
    "payload": { ... }
  }
  ```

---

## 4. Health, Provider Proxy & Harness Fallback

### `GET /health`

Returns gateway and supervised harness status:

```json
{
  "status": "ok",
  "port": 43210,
  "driver": "in-process-stub",
  "harness": { "state": "stub" }
}
```

When `ExternalProcessHarness` is active, `harness` reports `{"state": "running", "port": <u16|null>, "pid": <u32|null>}` or `{"state": "stopped"}`.

### `ANY /proxy/v1` and `ANY /proxy/v1/{*path}`

Forwards LLM API requests through `ProviderGateway`:
- Target URL: `<ProviderConfig.base_url>/<path>?<query>` (default `https://api.openai.com/v1`).
- Injects `ProviderConfig.api_key` (as `Authorization: Bearer <key>` or custom `api_key_header`) and `extra_headers`, stripping hop-by-hop and incoming `Host`/`Authorization` headers.
- Routes through `ProviderConfig.proxy_url` (HTTP, HTTPS, or SOCKS5) when configured, using `rustls` + `ring` + `webpki-roots`.
- Streams upstream response bytes directly to the client.

### Fallback (`/*`)

Any unmatched route is reverse-proxied to `HarnessDriver::upstream_base_url()` (e.g., headless `sphinxid/ocd` listening on a local port). If no external harness upstream is active (`InProcessStub`), the gateway returns `503 Service Unavailable`:

```json
{
  "error": "no external harness upstream active",
  "driver": "in-process-stub"
}
```
