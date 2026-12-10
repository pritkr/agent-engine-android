# `agent-engine-android` Architecture

`agent-engine-android` is a pure-Rust native Android AI coding engine (`arm64-v8a` + `armeabi-v7a`, Android 8.0–16+) designed to host headless coding harnesses (`sphinxid/ocd`, and future `codex-rs` / `claude-code` / ACP drivers) behind a thin Rust control plane (`libagent_core.so`).

---

## 1. Split-APK Topology

The system separates the native execution host from the user-facing client into two independent APKs communicating exclusively over loopback HTTP:

| Component | Package / Artifact | SDK Targets | Role |
| :--- | :--- | :--- | :--- |
| **Engine Host APK** | `dev.agentengine.host` (`android/`) | `compileSdk = 36`<br>`targetSdk = 28`<br>`minSdk = 26` | Hosts the `:engine` foreground service, `libagent_core.so`, `WorkspacesDocumentsProvider`, and minimal Compose onboarding/status UI. |
| **UI Client APK** | Unmodified `opencode-mobile` / `dzianisv/opencode-mobile` | Upstream | Connects to `http://127.0.0.1:<port>` using HTTP Basic Auth (`opencode:<password>`) copied or shared from the Engine Host UI. |

### Why `targetSdk = 28` + `useLegacyPackaging = true`

- **SELinux `execve()` compatibility (`targetSdk = 28`)**: Android 10+ (`targetSdk >= 29`) places apps in the `untrusted_app` SELinux domain, which blocks `execve()` on binaries written to app-writable directories (`$filesDir/bin`). Pinning `targetSdk = 28` (while compiling against `compileSdk = 36` and disabling `ExpiredTargetSdkVersion` lint) places the app in the Termux-style `untrusted_app_27` domain so `$filesDir/bin` can execute native Bionic ELFs such as headless `ocd`, `busybox`, and fallback `git`.
- **Native library extraction (`useLegacyPackaging = true`)**: Configured in `android/app/build.gradle.kts` so `libagent_core.so` is extracted to the filesystem for reliable loading and APK splitting (`arm64-v8a`, `armeabi-v7a`, plus universal APK).

---

## 2. `:engine` ForegroundService, JNI Bridge & Lifecycle

All native engine state lives in an isolated process (`android:process=":engine"`) defined in `android/app/src/main/AndroidManifest.xml` for `AgentForegroundService`.

```text
+-----------------------------------+        Messenger / Broadcast        +---------------------------------------+
| Main UI Process                   | <---------------------------------> | :engine Process                       |
| MainActivity (Jetpack Compose)    |   ACTION_START / STOP / STATE       | AgentForegroundService (specialUse)   |
+-----------------------------------+                                     |   |-- WakeLock + WifiLock             |
                                                                          |   |-- ConnectivityManager.NetworkCb   |
                                                                          |   |-- JNI (libagent_core.so)          |
                                                                          |         |-- Tokio Runtime             |
                                                                          |         |-- Axum Gateway (127.0.0.1)  |
                                                                          |         '-- HarnessDriver (ocd, etc.) |
                                                                          +---------------------------------------+
```

### `ForegroundService` (`specialUse`)

- Declared with `android:foregroundServiceType="specialUse"` and `<property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="Local AI coding engine control plane" />`.
- Guarded by `isEngineProcess()` (checks `Application.getProcessName()` on API 28+, `/proc/self/cmdline` on API 26–27) before calling `System.loadLibrary("agent_core")`.
- Uses `START_STICKY` for `ACTION_START` and `ACTION_PURGE_MEMORY`, and `START_NOT_STICKY` with `stopForeground(STOP_FOREGROUND_REMOVE)` + `stopSelf()` for `ACTION_STOP`.
- Runs a persistent low-importance notification (`agent_engine_control_plane`) showing the bound `http://127.0.0.1:<port>` address and a `Stop` action.

### Thin JNI Bridge

`AgentForegroundService.kt` declares three `external fun` entry points backed by `agentd/crates/agent-core/src/jni_bridge.rs`:

1. `nativeStartEngine(configJson: String): String` (`Java_dev_agentengine_host_AgentForegroundService_nativeStartEngine`) — initializes `tracing_subscriber`, parses `EngineConfig`, starts the Tokio runtime, optional `HarnessDriver`, and Axum gateway, and returns `"<port>:<password>"` (or JSON `{ "port", "password", "error" }` handling on the Kotlin side).
2. `nativeOnNetworkChanged()` — calls `agent_core::on_network_changed()` to evict stale outbound HTTP/TLS connection pools.
3. `nativePurgeMemory()` — calls `agent_core::purge_memory()` to release unused allocator pages back to the kernel.

### `NetworkCallback` Pool Eviction & Locks

- **Network transitions**: `AgentForegroundService` registers a default callback via `ConnectivityManager.registerDefaultNetworkCallback(...)`. On `onAvailable`, `onLost`, or `onCapabilitiesChanged`, it dispatches `nativeOnNetworkChanged()` on a single-thread executor, which calls `ProviderGateway::reset_pools()` to replace the underlying `reqwest::Client` and drop dead sockets from Wi-Fi/cellular handoffs.
- **WakeLock & WifiLock**:
  - `PowerManager.PARTIAL_WAKE_LOCK` (`$packageName:EngineWakeLock`, non-reference-counted) keeps CPU scheduling alive during background LLM streaming and tool execution.
  - `WifiManager.WifiLock` (`WIFI_MODE_FULL_LOW_LATENCY` on Android 10+/API 29+, `WIFI_MODE_FULL_HIGH_PERF` on API 26–28) prevents Wi-Fi power-save stalls.
  - Both locks are released in `onDestroy()`.
- **Battery Optimization**: `MainActivity` checks `PowerManager.isIgnoringBatteryOptimizations` and offers a one-tap `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` prompt to exempt `:engine` from Doze kills.

---

## 3. `libagent_core.so` Control Plane

The Rust workspace (`agentd/Cargo.toml`) compiles into `libagent_core.so` (`agent-core`) plus three native tool crates (`tools-git`, `tools-search`, `tools-shell`).

### Axum Loopback Gateway (`agent-core/src/gateway.rs`)

- Binds `127.0.0.1:0` (OS-assigned ephemeral port) with `no_proxy()` for internal harness calls.
- Enforces two outer Tower middlewares on every route:
  1. `host_validation_middleware`: Rejects any request whose `Host` header is not strictly `127.0.0.1:<port>` (`403 Forbidden`), blocking DNS-rebinding and `localhost` spoofing.
  2. `basic_auth_middleware`: Enforces HTTP Basic Auth (`opencode:<32-char CSPRNG hex password>`) using `subtle::ConstantTimeEq` (`401 Unauthorized` + `WWW-Authenticate: Basic realm="agent-core"`).
- Exposes `/health`, `/mcp`, `/local/git/{*action}`, `/local/search`, `/local/shell`, `/proxy/v1/*`, and a fallback reverse-proxy to the active `HarnessDriver` (see [`MCP_API.md`](./MCP_API.md)).

### `ProviderGateway`

- Manages an `RwLock<ProviderConfig>` and `RwLock<reqwest::Client>` built with `.use_rustls_tls()` (`rustls` + `ring` + `webpki-roots`, zero OpenSSL dependency) and `.pool_max_idle_per_host(8)`.
- Supports BYOK `api_key` injection (default `Authorization: Bearer <key>` or custom `api_key_header`), custom `base_url`, `extra_headers`, and optional HTTP/HTTPS/SOCKS5 `proxy_url` (`reqwest::Proxy::all`).
- Strips hop-by-hop and incoming `Host`/`Authorization` headers before forwarding requests and streams response bodies back via `Body::from_stream`.

### `HarnessDriver` (`agent-core/src/harness.rs`)

- Trait abstracting the supervised coding agent runtime (`name`, `start`, `stop`, `upstream_base_url`, `status`):
  - `InProcessStub`: Standalone control-plane mode when no external harness binary is configured.
  - `ExternalProcessHarness`: Spawns headless `sphinxid/ocd` (or future `codex-rs` / ACP binaries) via `tokio::process::Command` with `kill_on_drop(true)`, `OPENCODE_SERVER_PASSWORD`, optional `OPENCODE_SERVER_PORT`, and optional inherited `AGENT_KEEPALIVE_FD` (clearing `FD_CLOEXEC` in `pre_exec`).
- Headless `sphinxid/ocd` builds (`scripts/build-ocd-headless.sh`) strip `mimalloc` (using Bionic's system allocator), strip `oc-tui` (`ratatui`/`crossterm`), omit the embedded WebUI archive, and disable automatic Bun downloads on `target_os = "android"`.

### Local Tool Crates

- **`tools-git` (`agentd/crates/tools-git`)**: Pure-Rust `gix` (`gitoxide`) implementation for `status`, `diff` (Histogram unified diffs), `log`, and `commit`, paired with `run_fallback_git` to shell out to a Bionic `git` ELF for operations like `push`, `rebase`, or `merge`.
- **`tools-search` (`agentd/crates/tools-search`)**: `ignore::WalkBuilder` + `grep-searcher` (`ripgrep`) regex line search respecting `.gitignore` and binary detection.
- **`tools-shell` (`agentd/crates/tools-shell`)**: `ShellRunner::exec` running inside an isolated `ExecutionContext` (`cwd`, `env_clear()` + `envs`, `PATH` prepended with `bin_dir`, optional Bionic `busybox` `sh -c`, otherwise `/system/bin/sh -c` on Android) with `tokio::select!` timeout and `CancellationToken` support without mutating process-global `cwd` or `env`.

---

## 4. Dual-Tier Storage Architecture

Android's scoped storage model creates a sharp performance and semantics divide between app-private storage and shared external storage. `MainActivity` exposes both modes via `WorkspaceMode`:

| Tier | Mode | Path | Characteristics & Mitigations |
| :--- | :--- | :--- | :--- |
| **Tier 1: Fast Native FS** | `FAST_NATIVE` (default) | `$filesDir/workspaces` | Native ext4/f2fs performance, full POSIX permissions and symlinks, zero FUSE overhead. Exposed to external Android editors/file managers via `WorkspacesDocumentsProvider`. |
| **Tier 2: Mounted Storage** | `MOUNTED_STORAGE` | `/storage/emulated/0/...` | Requires `MANAGE_EXTERNAL_STORAGE` (`Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION`). Backed by Android FUSE, which has high syscall/stat latency and lacks POSIX mode/symlink support. |

### `WorkspacesDocumentsProvider` (`android/.../WorkspacesDocumentsProvider.kt`)

- Registered under authority `dev.agentengine.host.documents` (`android.permission.MANAGE_DOCUMENTS`, `DOCUMENTS_PROVIDER` intent filter).
- Exposes `$filesDir/workspaces` as `workspaces_root` with `FLAG_SUPPORTS_CREATE`, `FLAG_LOCAL_ONLY`, `FLAG_SUPPORTS_IS_CHILD`, directory creation, file read/write (`openDocument`), rename, and recursive delete.
- Canonicalizes every resolved path in `getFileForDocId` and `getDocIdForFile` against `workspacesDir.canonicalFile` to block path-traversal attacks.

### `/storage/emulated/0` FUSE Throttling & Git Overrides

- **Search throttling (`tools-search`)**: `SearchService::thread_count_for_root` detects paths prefixed with `/storage/emulated/0` and caps `WalkBuilder` parallel walker threads to `FUSE_MAX_THREADS = 2` (vs. `min(available_parallelism, 8)` on native FS) to avoid FUSE lock contention.
- **Git FUSE overrides (`tools-git`)**: Both `GitService::open_options` (for `gix`) and `GitService::build_fallback_args` (for the fallback `git` binary) automatically inject `core.fileMode=false` and `core.symlinks=false` when operating under `/storage/emulated/0`.

---

## 5. `arm64-v8a` 16 KB Alignment & `armv7` 32-Bit Caps

### `arm64-v8a` 16 KB Page Alignment (Android 15/16)

- Android 15+ devices with 16 KB kernel page sizes require all `LOAD` ELF segments in `arm64-v8a` shared libraries and executables to be 16 KB aligned.
- Configured in `agentd/.cargo/config.toml`, `scripts/build-agent-core.sh`, and `scripts/build-ocd-headless.sh` via:
  ```text
  -C link-arg=-Wl,-z,max-page-size=16384
  ```
- `scripts/build-agent-core.sh` verifies alignment on `android/app/src/main/jniLibs/arm64-v8a/libagent_core.so` using `llvm-readelf -l`.

### `armeabi-v7a` (`armv7`) 32-Bit Address Space Caps

32-bit `armv7-linux-androideabi` processes are constrained to a ~3 GB virtual address space where aggressive `mmap` allocations and large thread pools cause OOM/address-space exhaustion. The engine enforces the following caps:

| Subsystem | Mitigation | Location |
| :--- | :--- | :--- |
| **Tokio Runtime** | Caps worker threads to `2` (`#[cfg(target_pointer_width = "32")] builder.worker_threads(2)`). | `agentd/crates/agent-core/src/lib.rs` |
| **Ripgrep (`tools-search`)** | Disables `mmap` (`MmapChoice::never()`) on 32-bit targets; uses `MmapChoice::auto()` on 64-bit. | `agentd/crates/tools-search/src/lib.rs` |
| **Git (`tools-git`)** | Bounds `gix` packfile windows via `core.packedGitWindowSize=16m`, `core.packedGitLimit=64m`, `pack.windowMemory=32m`. | `agentd/crates/tools-git/src/lib.rs` |
| **SQLite (`rusqlite`)** | Set `PRAGMA mmap_size = 0` on SQLite connections in 32-bit `armv7` builds so SQLite does not map database files into the 32-bit virtual address space. | Headless `ocd` / SQLite storage |
| **Bionic Allocator Purge** | `agent_core::purge_memory()` invokes `libc::mallopt(-101, 0)` (`M_PURGE = -101` on Android Bionic) when triggered by `onTrimMemory(level >= TRIM_MEMORY_RUNNING_LOW)`, `ACTION_PURGE_MEMORY`, or `onDestroy()`. | `agentd/crates/agent-core/src/lib.rs` |
