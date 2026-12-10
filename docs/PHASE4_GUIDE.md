# `agent-engine-android` Phase 1–4 Usage & Deployment Guide

This guide walks through building, running, and configuring `agent-engine-android` (`dev.agentengine.host`) across Phases 1–4, pairing it with unmodified mobile UI clients (`dzianisv/opencode-mobile` or `anomalyco/opencode-mobile`), configuring BYOK and proxies, editing workspaces via `DocumentsProvider`, and hot-deploying native Bionic binaries into `$filesDir/bin`.

---

## Prerequisites

- **Toolchain (host)**:
  - Rust toolchain with `aarch64-linux-android` and `armv7-linux-androideabi` targets
  - `cargo-ndk` (`cargo install cargo-ndk --locked`)
  - Android NDK (`ANDROID_NDK_HOME` set, API 26+) and Android SDK (`compileSdk = 36`)
  - `adb` (Android Platform Tools)
- **Target Device**:
  - **Android 11 / 32-bit (`armeabi-v7a`)**: pair with `dzianisv/opencode-mobile`
  - **Android 13+ / 64-bit (`arm64-v8a`, including 16 KB page-size devices)**: pair with `anomalyco/opencode-mobile`
  - Minimum supported OS: Android 8.0 (API 26)

### Build & Verify Everything

Run the end-to-end integration script from the repository root:

```bash
./scripts/test-integration.sh
```

This runs `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` in `agentd/`, cross-compiles `libagent_core.so` for both `arm64-v8a` (16 KB ELF aligned) and `armeabi-v7a` into `android/app/src/main/jniLibs/`, and builds the debug APK via `./gradlew :app:assembleDebug`.

Install the Engine Host APK onto your device:

```bash
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

---

## Phase 1: Starting `:engine` and Connecting the Mobile Client

`agent-engine-android` uses a **Split-APK** architecture: the Engine Host APK (`dev.agentengine.host`) runs `libagent_core.so` inside an isolated `:engine` `ForegroundService` (`specialUse`), while the UI client connects over loopback HTTP.

### 1. Start the Engine Host

1. Open **Agent Engine Host** (`dev.agentengine.host`).
2. Grant **Notifications** permission (`POST_NOTIFICATIONS` on Android 13+) so the persistent `:engine` notification can stay visible.
3. Tap **Ignore Battery Optimizations** if prompted (`ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`) to prevent Android Doze from killing background streaming or tool execution.
4. Tap **Start**.
   - `AgentForegroundService` binds `127.0.0.1:0` (OS-assigned ephemeral port) and generates a 32-character CSPRNG hex password (`opencode:<password>`).
   - The UI card and persistent notification display the bound endpoint `http://127.0.0.1:<port>` and credentials.

### 2. Connect `opencode-mobile`

Choose the client matching your device and ABI:

- **Android 11 (`armeabi-v7a`)**: Open `dzianisv/opencode-mobile`.
- **Android 13+ (`arm64-v8a`)**: Open `anomalyco/opencode-mobile`.

In the client's server/connection settings:

1. **Server URL**: Enter `http://127.0.0.1:<port>` (copy from the Engine Host UI).
   - **Important**: Always use `127.0.0.1:<port>`, **not** `localhost:<port>`. `agent-core`'s `host_validation_middleware` strictly rejects any `Host` header other than `127.0.0.1:<port>` with `403 Forbidden` to prevent DNS-rebinding attacks.
2. **Authentication**:
   - Username: `opencode`
   - Password: `<32-char hex password>` shown in the Engine Host UI (sent as `Authorization: Basic ...`).
3. Verify connectivity from a host shell (via `adb`) or client status indicator:
   ```bash
   adb shell curl -s -u "opencode:<password>" "http://127.0.0.1:<port>/health"
   ```

---

## Phase 2: BYOK, Custom Endpoints, and HTTP/SOCKS5 Proxy

Outbound LLM and API traffic passes through `ProviderGateway` inside `libagent_core.so`, which uses `rustls` + `ring` + `webpki-roots` (no OpenSSL dependency) and automatically evicts stale connection pools on Wi-Fi/cellular handoffs via `ConnectivityManager.NetworkCallback`.

### Configuring in the Engine Host UI

Before tapping **Start** (or after tapping **Stop** to apply changes):

1. **Provider Base URL (`provider_url`)**:
   - Leave default for standard upstream endpoints, or enter any OpenAI-compatible / Anthropic-compatible / self-hosted base URL (e.g., `https://openrouter.ai/api/v1`, `https://api.openai.com/v1`, or a LAN Ollama/vLLM URL).
2. **API Key (`api_key`)**:
   - Enter your BYOK key. `ProviderGateway` strips incoming client `Host` and `Authorization` headers and injects your configured credential (`Authorization: Bearer <key>` by default, or a custom `api_key_header` in `ProviderConfig`) when forwarding `/proxy/v1/*` requests.
3. **Model ID (`model_id`)**:
   - Set the default model identifier passed in the engine configuration JSON.
4. **Proxy URL (`proxy_url`, optional)**:
   - Supports HTTP, HTTPS, and SOCKS5 proxies via `reqwest::Proxy::all`, for example:
     - `http://127.0.0.1:8080`
     - `socks5://127.0.0.1:1080`
     - `socks5h://user:pass@proxy.example.com:1080`

> [!NOTE]
> `agent-core` binds its own internal harness calls with `no_proxy()` so loopback communication between `libagent_core.so` and a local harness binary is never routed through your outbound `proxy_url`.

---

## Phase 3: Dual-Tier Workspaces & `DocumentsProvider` (Acode / Material Files)

`MainActivity` supports two storage tiers under `WorkspaceMode`:

| Mode | Path | Best For |
| :--- | :--- | :--- |
| **Fast Native FS (`FAST_NATIVE`, default)** | `$filesDir/workspaces` | Git repos, Rust/JS/Python builds, `ripgrep` search, full POSIX permissions and symlinks with zero FUSE overhead. |
| **Mounted Storage (`MOUNTED_STORAGE`)** | `/storage/emulated/0/...` | Existing folders on shared internal storage. Requires `MANAGE_EXTERNAL_STORAGE` (*All files access*). `tools-search` caps walker threads to 2 and `tools-git` injects `core.fileMode=false` + `core.symlinks=false` to mitigate Android FUSE overhead. |

### Accessing `$filesDir/workspaces` from Acode and Material Files

`WorkspacesDocumentsProvider` exposes `$filesDir/workspaces` to any Android app supporting the Storage Access Framework (SAF) under authority `dev.agentengine.host.documents` (root ID `workspaces_root`).

#### With **Material Files**
1. Open **Material Files** and tap the navigation drawer (top-left).
2. Tap **Add storage** → **External storage** (or look under **Providers** in the drawer).
3. Select **Agent Engine Workspaces** (`dev.agentengine.host.documents`).
4. You can now browse, copy, rename, create, and delete project files inside `$filesDir/workspaces` at native ext4/f2fs speed.

#### With **Acode**
1. Open **Acode** and open the left sidebar → **Open folder** → **Add path** / **Select folder**.
2. In the Android system file picker, open the top-left hamburger menu and select **Agent Engine Workspaces**.
3. Pick an existing project folder (or create one) and tap **Use this folder**.
4. Edits saved in Acode are immediately visible on disk to `agent-core` (`tools-git`, `tools-search`, `tools-shell`) and the active harness.

---

## Phase 4: Hot-Deploying Binaries into `$filesDir/bin`

Because `android/app/build.gradle.kts` sets `targetSdk = 28` (and `useLegacyPackaging = true`), the Engine Host APK runs in the `untrusted_app_27` SELinux domain, permitting `execve()` on native Bionic ELF binaries placed in `$filesDir/bin` (`/data/data/dev.agentengine.host/files/bin`).

When the engine starts, `MainActivity` passes `"bin_dir": "<filesDir>/bin"` in `configJson`, and `tools-shell` (`ShellRunner::exec`) automatically prepends `bin_dir` to `PATH` inside its isolated `ExecutionContext`.

### 1. Build or Obtain Target Binaries

Match the ABI of your device (`arm64-v8a` for 64-bit Android 13+, `armeabi-v7a` for 32-bit Android 11):

- **Headless `sphinxid/ocd` (`ocd` / `libocd`)**:
  ```bash
  ./scripts/build-ocd-headless.sh arm64-v8a   # or armeabi-v7a, or omit for both
  # Output: build/ocd/<abi>/ocd
  ```
- **Bionic `busybox` (`ash` + coreutils)**:
  ```bash
  ./scripts/build-busybox-bionic.sh --abi arm64-v8a   # or armeabi-v7a, or all
  # Output: build/busybox/<abi>/busybox
  ```
  `tools-shell` automatically uses `$filesDir/bin/busybox sh -c` when present (falling back to `/system/bin/sh -c` otherwise).
- **`codex-rs` / `git` (Bionic ELF)**:
  Cross-compile with `cargo-ndk` (linking `arm64-v8a` with `-C link-arg=-Wl,-z,max-page-size=16384` for Android 15/16 16 KB page alignment) or extract a Bionic-linked `git` binary matching your device ABI.

### 2. Hot-Deploy into `$filesDir/bin` via `adb`

For debuggable builds (`app-debug.apk`), push binaries to `/data/local/tmp` and copy them into the app's private `files/bin` directory using `run-as`:

```bash
ABI=arm64-v8a   # or armeabi-v7a

# 1. Push binaries to /data/local/tmp
adb push "build/ocd/$ABI/ocd" /data/local/tmp/ocd
adb push "build/busybox/$ABI/busybox" /data/local/tmp/busybox
# Optional:
# adb push path/to/codex /data/local/tmp/codex-rs
# adb push path/to/git   /data/local/tmp/git

# 2. Install into $filesDir/bin with executable permissions
adb shell run-as dev.agentengine.host mkdir -p files/bin
adb shell run-as dev.agentengine.host cp /data/local/tmp/ocd files/bin/ocd
adb shell run-as dev.agentengine.host cp /data/local/tmp/busybox files/bin/busybox
adb shell run-as dev.agentengine.host chmod 755 files/bin/ocd files/bin/busybox

# Optional BusyBox applet symlinks (useful for scripts invoking sh/awk/sed directly)
adb shell run-as dev.agentengine.host sh -c '
  cd files/bin && for app in sh ash sed awk tar patch; do ln -sf busybox "$app"; done
'

# Clean up staging files
adb shell rm -f /data/local/tmp/ocd /data/local/tmp/busybox
```

### 3. Verify Deployed Binaries on Device

Confirm the binaries are executable under the app's UID and report the expected architecture:

```bash
adb shell run-as dev.agentengine.host ls -la files/bin
adb shell run-as dev.agentengine.host ./files/bin/busybox --help | head -n 3
adb shell run-as dev.agentengine.host ./files/bin/ocd --version
```

Restart the engine (**Stop** → **Start** in the Engine Host UI) whenever you replace a running harness binary such as `ocd` or `codex-rs` so `HarnessDriver` spawns the updated executable.

---

## Troubleshooting

- **`403 Forbidden` (`invalid or missing Host header`)**: Ensure the client URL uses `http://127.0.0.1:<port>` rather than `localhost:<port>`.
- **`401 Unauthorized`**: Re-copy the 32-character password from the Engine Host UI; a new CSPRNG password is generated on each cold start unless `password_override` is set.
- **Permission denied (`EACCES`) executing `$filesDir/bin/*`**: Verify `chmod 755` was applied inside `files/bin` and that the APK was built with `targetSdk = 28` (already configured in `android/app/build.gradle.kts`).
- **64-bit Android 15/16 ELF load failure**: Ensure any custom `arm64-v8a` binary or `.so` was linked with `-Wl,-z,max-page-size=16384` (verified automatically by `scripts/build-agent-core.sh` and `scripts/build-ocd-headless.sh`).
- **Logs**: Inspect live `:engine` and `libagent_core.so` logs with:
  ```bash
  adb logcat -s AgentForegroundService:D RustStdoutStderr:D
  ```
