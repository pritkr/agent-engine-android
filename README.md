# agent-engine-android

Pure-Rust native Android AI coding engine (`arm64-v8a` + `armeabi-v7a`, Android 8.0–16+) designed to run headless `sphinxid/ocd` and future harnesses (`codex-rs`, `claude-code`, ACP drivers) behind a thin Rust control plane (`libagent_core.so`), paired with unmodified `opencode-mobile` / `dzianisv/opencode-mobile`.

## Architecture
- **Android Host (`android/`)**: `compileSdk = 36`, `targetSdk = 28`, `minSdk = 26`. Runs `:engine` `ForegroundService` (`specialUse`) loading `libagent_core.so` via 15-line JNI, `DocumentsProvider` for `$filesDir/workspaces`, `MANAGE_EXTERNAL_STORAGE` for `/storage/emulated/0` mounting, and `ConnectivityManager.NetworkCallback` pool eviction.
- **Rust Control Plane (`agentd/`)**:
  - `agent-core`: Axum `127.0.0.1:<ephemeral>` gateway (HTTP Basic Auth + `Host` validation), `ProviderGateway` (BYOK, custom URLs, HTTP/SOCKS5 proxy, `rustls` + `ring` + `webpki-roots`), `/mcp` Streamable HTTP server, and `HarnessDriver` supervisor.
  - `tools-git`: `gix` (`gitoxide`) for fast local reads/diffs/commits + Bionic `git` ELF fallback.
  - `tools-search`: `ignore` + `grep-searcher` (`ripgrep`) with `armv7` 32-bit no-mmap guards and FUSE throttling.
  - `tools-shell`: Cancellable, virtualized `ExecutionContext` shell runner (`posix_spawn` + Bionic `busybox`).
- **Build Scripts (`scripts/`)**: `cargo-ndk` build scripts (`arm64-v8a` with 16 KB page alignment + `armeabi-v7a`), headless `sphinxid/ocd` strip/build script, and Bionic `busybox` build script.
