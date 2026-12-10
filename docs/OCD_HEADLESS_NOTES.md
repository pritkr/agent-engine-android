# `sphinxid/ocd` Headless Android Inspection Notes

Inspected from upstream [`sphinxid/ocd`](https://github.com/sphinxid/ocd) (`version = "2.4.5"`, `edition = "2024"`, workspace of 22 crates under `crates/*`).

## 1. Workspace & Crate Overview

- Root manifest: `/tmp/ocd-inspect/Cargo.toml` (`members = ["crates/*"]`)
- Binary crate: `crates/ocd/Cargo.toml` (`[[bin]] name = "ocd"`, `path = "src/main.rs"`)
- HTTP API server: `crates/oc-server/Cargo.toml` (Axum `0.8` + `tower` `0.5` + `tower-http` `0.6`)
- Core / AI / Storage / Plugins: `oc-core`, `oc-ai`, `oc-storage`, `oc-backend`, `oc-tools`, `oc-config`, `oc-mcp`, `oc-plugin`, `oc-util`, `oc-schema`
- Desktop/interactive crates to strip or stub for headless Android:
  - `oc-tui` (`crates/oc-tui`)
  - `oc-tunnel` (`crates/oc-tunnel`, optional if remote tunnel is not needed)

## 2. Allocator (`mimalloc`)

- **Dependency**: `crates/ocd/Cargo.toml:12`
  ```toml
  mimalloc = { version = "0.1", default-features = false }
  ```
- **Global allocator**: `crates/ocd/src/main.rs:25-26`
  ```rust
  #[global_allocator]
  static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
  ```
- **Build flag**: `.cargo/config.toml:5`
  ```toml
  [env]
  CFLAGS = "-DMI_DEFAULT_ARENA_EAGER_COMMIT=0"
  ```
- **Android action**: Strip `mimalloc` from `crates/ocd/Cargo.toml` and remove the `#[global_allocator]` item in `crates/ocd/src/main.rs` so `ocd` uses Android Bionic's system allocator (`scudo`/`jemalloc`). Also avoid passing `-DMI_DEFAULT_ARENA_EAGER_COMMIT=0` to unrelated NDK C builds (e.g., `libsqlite3` in `rusqlite`).

## 3. TUI (`ratatui` / `crossterm`)

- **Workspace dependencies** (`Cargo.toml:32-33`):
  - `ratatui = { version = "0.30", features = ["unstable-rendered-line-info"] }`
  - `crossterm = { version = "0.29", features = ["event-stream", "bracketed-paste"] }`
- **Usage**:
  - `crates/oc-tui/Cargo.toml:14-15` depends on `ratatui` and `crossterm` (and `tokio-tungstenite = { version = "0.29", features = ["rustls-tls-webpki-roots"] }`).
  - `crates/ocd/Cargo.toml:23` depends on `oc-tui`.
  - `crates/ocd/src/commands/mod.rs` (`tui_options`, `service_hooks`, `updater_hooks`, `oc_tui::run`, `oc_tui::run_mini`) is the integration point in `ocd`.
- **Android action**: Remove `oc-tui` from `crates/ocd/Cargo.toml` and replace the TUI command handlers in `crates/ocd/src/commands/mod.rs` with headless stubs returning an unsupported/CLI-only error.

## 4. WebUI Embedding & Middleware

- **Compile-time embedding**: `crates/ocd/build.rs`
  - Reads `OCD_WEB_UI_ARCHIVE` or `crates/ocd/web-ui/app-archive.bin` and generates `$OUT_DIR/web_ui_archive.rs` (`pub static ARCHIVE: &[u8]`).
  - When neither is present, it emits `pub static ARCHIVE: &[u8] = &[];` (empty archive, identical to `--skip-web-ui`).
- **Runtime loading**: `crates/ocd/src/web_ui.rs`
  - Checks `OCD_WEB_UI` env var, embedded `ARCHIVE`, and `app-archive.bin` beside the executable; falls back to `WebUi::empty()` (`Origin::Missing`).
- **Server layer**: `crates/oc-server/src/webui.rs` & `crates/oc-server/src/server.rs:264`
  - `app.web_ui` is `Option<Arc<WebUi>>`. When `WebUi` is empty or `None`, non-API routes return 404.
  - Note: `crates/oc-server/src/fsread.rs:197,256` imports `crate::webui::unsized_body` and `crate::webui::Bodiless`, so `oc-server/src/webui.rs` itself should remain compiled (just pass `None` or empty `WebUi` from `ocd` without embedding any `app-archive.bin`).

## 5. Bun Downloader & Plugin Sidecar

- **Location**: `crates/oc-plugin/src/bun.rs` (with `crates/oc-plugin/src/zip.rs` for archive extraction, `crates/oc-plugin/src/npm.rs` and `crates/oc-plugin/src/host.rs` for invoking `bun`).
- **Behavior**:
  - Pins `VERSION = "1.4.4"` and `DEFAULT_MIRROR = "https://github.com/oven-sh/bun/releases/download"`.
  - Checks `OCD_BUN_PATH` / `OPENCODE_BUN_PATH` first; otherwise downloads `bun-<os>-<arch>` (macOS, Linux glibc/musl, Windows — **no Android/Bionic target**).
- **Android action**: Disable automatic Bun downloading on `target_os = "android"` in `crates/oc-plugin/src/bun.rs` (return an explicit error unless `OCD_BUN_PATH` / `OPENCODE_BUN_PATH` is provided), preventing failed downloads or executing glibc/musl binaries on Bionic.

## 6. TLS, HTTP, DNS, and SQLite Setup

- **Async runtime**: `tokio = { version = "1", features = ["full"] }` (`Cargo.toml:14`).
- **HTTP & TLS**:
  - `reqwest = { version = "0.12", default-features = false, features = ["json", "stream", "rustls-tls", "gzip", "brotli", "http2"] }` (`Cargo.toml:21`).
  - `rustls = { version = "0.23.46", default-features = false, features = ["ring", "std", "tls12"] }` (`Cargo.toml:22`).
  - `webpki-roots = "1"` (`Cargo.toml:23`), `webpki = { package = "rustls-webpki", version = "0.103", default-features = false, features = ["std"] }` (`Cargo.toml:24`), `rcgen = { version = "0.13", default-features = false, features = ["ring", "pem"] }` (`Cargo.toml:25`).
  - `crates/oc-util/src/http.rs` configures `Trust` using `webpki_roots::TLS_SERVER_ROOTS` + `rustls::crypto::ring::default_provider()`, and builds `reqwest::ClientBuilder` and `tokio_rustls::TlsConnector` (in `oc-ai/src/route/websocket/client.rs`).
- **DNS**: Uses `reqwest` / `hyper` default `GaiResolver` (`getaddrinfo`), which routes through Android Bionic's `netd` DNS resolver automatically. No `hickory-dns` / `trust-dns` crate is used.
- **SQLite**:
  - `rusqlite = { version = "0.37", features = ["bundled", "serde_json"] }` (`Cargo.toml:30`), used in `oc-storage`, `oc-core`, and `oc-backend`.
  - `bundled` compiles SQLite3 from C source via `cc`, requiring `CC_<target>` / `AR_<target>` to point to the Android NDK clang toolchain (handled automatically by `cargo-ndk`).
- **PTY**:
  - `portable-pty = "0.9"` (`Cargo.toml:50`), used in `oc-core` and `oc-persistent-pty`.

## 7. Android NDK Build Requirements

- **Targets**:
  - `aarch64-linux-android` (`arm64-v8a`, minSdk `26`): must link with `-Wl,-z,max-page-size=16384` for Android 15/16 16 KB ELF page alignment.
  - `armv7-linux-androideabi` (`armeabi-v7a`, minSdk `26`).
- See `scripts/build-ocd-headless.sh` for the automated strip-and-build pipeline.
