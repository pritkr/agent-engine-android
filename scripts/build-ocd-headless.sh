#!/usr/bin/env bash
set -euo pipefail

# Build sphinxid/ocd in headless Android mode for aarch64-linux-android (arm64-v8a)
# and armv7-linux-androideabi (armeabi-v7a).
#
# Headless transformations applied in the isolated build checkout ($OCD_SRC_DIR):
#   1. Strip mimalloc from crates/ocd/Cargo.toml & crates/ocd/src/main.rs (use Bionic allocator).
#   2. Strip oc-tui (ratatui/crossterm) from crates/ocd/Cargo.toml & stub TUI commands.
#   3. Omit embedded WebUI archive (OCD_WEB_UI_ARCHIVE unset -> empty ARCHIVE = &[]).
#   4. Disable automatic Bun download on Android in crates/oc-plugin/src/bun.rs.
#   5. Keep rustls + ring + webpki-roots + system getaddrinfo (Android netd DNS).
#   6. Link arm64-v8a with -Wl,-z,max-page-size=16384 for 16 KB page alignment.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

OCD_REPO="${OCD_REPO:-https://github.com/sphinxid/ocd}"
OCD_REF="${OCD_REF:-HEAD}"
OCD_SRC_DIR="${OCD_SRC_DIR:-/tmp/ocd-headless-build}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/build/ocd}"
ANDROID_API="${ANDROID_API:-26}"
TARGET_ABI="${1:-all}"

if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "error: cargo-ndk not found. Install with: cargo install cargo-ndk --locked" >&2
  exit 1
fi

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  echo "error: ANDROID_NDK_HOME is not set" >&2
  exit 1
fi

echo "==> Preparing sphinxid/ocd checkout at $OCD_SRC_DIR"
if [[ ! -d "$OCD_SRC_DIR/.git" ]]; then
  rm -rf "$OCD_SRC_DIR"
  git clone --depth 1 "$OCD_REPO" "$OCD_SRC_DIR"
else
  git -C "$OCD_SRC_DIR" reset --hard "$OCD_REF"
  git -C "$OCD_SRC_DIR" clean -fdx
fi

echo "==> Applying headless Android patches"
python3 - "$OCD_SRC_DIR" <<'PY'
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])

# 1. Remove mimalloc & oc-tui from crates/ocd/Cargo.toml
ocd_toml = root / "crates/ocd/Cargo.toml"
text = ocd_toml.read_text()
text = re.sub(r'^mimalloc\s*=.*\n', '', text, flags=re.MULTILINE)
text = re.sub(r'^oc-tui\s*=.*\n', '', text, flags=re.MULTILINE)
ocd_toml.write_text(text)

# 2. Remove mimalloc global_allocator from crates/ocd/src/main.rs
main_rs = root / "crates/ocd/src/main.rs"
m = main_rs.read_text()
m = re.sub(
    r'#\[global_allocator\]\s*\nstatic GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;\s*\n',
    '// mimalloc stripped for Android Bionic allocator\n',
    m,
)
main_rs.write_text(m)

# 3. Remove mimalloc CFLAGS from .cargo/config.toml so bundled C deps (rusqlite) aren't affected
cargo_cfg = root / ".cargo/config.toml"
if cargo_cfg.exists():
    cargo_cfg.write_text("# Headless Android build: mimalloc CFLAGS stripped\n")

# 4. Stub oc_tui calls in crates/ocd/src/commands/mod.rs
cmds_mod = root / "crates/ocd/src/commands/mod.rs"
if cmds_mod.exists():
    c = cmds_mod.read_text()
    if "oc_tui" in c:
        c = re.sub(
            r'fn tui_options\([\s\S]*?^fn ',
            'fn ',
            c,
            flags=re.MULTILINE,
        )
        # Replace any remaining oc_tui::run / run_mini invocations cleanly
        c = re.sub(r'oc_tui::run_mini\([^;]*\)\.await\?', 'anyhow::bail!("TUI disabled in headless Android build")', c)
        c = re.sub(r'oc_tui::run\([^;]*\)\.await\?', 'anyhow::bail!("TUI disabled in headless Android build")', c)
        cmds_mod.write_text(c)

# 5. Guard Bun auto-download on Android in crates/oc-plugin/src/bun.rs
bun_rs = root / "crates/oc-plugin/src/bun.rs"
if bun_rs.exists():
    b = bun_rs.read_text()
    if 'target_os = "android"' not in b:
        b = b.replace(
            'pub fn archive_name(',
            '#[cfg(target_os = "android")]\npub fn archive_name(_os: &str, _arch: &str, _musl: bool, _baseline: bool) -> Option<String> { None }\n\n#[cfg(not(target_os = "android"))]\npub fn archive_name(',
        )
        bun_rs.write_text(b)
PY

# Ensure WebUI archive is not embedded
unset OCD_WEB_UI_ARCHIVE || true
rm -f "$OCD_SRC_DIR/crates/ocd/web-ui/app-archive.bin"

build_target() {
  local abi="$1"
  local rust_target="$2"
  local extra_flags="${3:-}"

  echo "==> Building headless ocd for $abi ($rust_target, API $ANDROID_API)"
  mkdir -p "$OUT_DIR/$abi"
  (
    cd "$OCD_SRC_DIR"
    RUSTFLAGS="${RUSTFLAGS:-} $extra_flags" \
      cargo ndk -t "$abi" -P "$ANDROID_API" \
      build --release -p ocd --bin ocd
  )
  cp "$OCD_SRC_DIR/target/$rust_target/release/ocd" "$OUT_DIR/$abi/ocd"
  chmod +x "$OUT_DIR/$abi/ocd"
  echo "    Built: $OUT_DIR/$abi/ocd ($(du -h "$OUT_DIR/$abi/ocd" | awk '{print $1}'))"
}

case "$TARGET_ABI" in
  all)
    build_target "arm64-v8a" "aarch64-linux-android" "-C link-arg=-Wl,-z,max-page-size=16384"
    build_target "armeabi-v7a" "armv7-linux-androideabi" ""
    ;;
  arm64-v8a)
    build_target "arm64-v8a" "aarch64-linux-android" "-C link-arg=-Wl,-z,max-page-size=16384"
    ;;
  armeabi-v7a)
    build_target "armeabi-v7a" "armv7-linux-androideabi" ""
    ;;
  *)
    echo "error: unsupported ABI '$TARGET_ABI' (expected all, arm64-v8a, or armeabi-v7a)" >&2
    exit 1
    ;;
esac

echo "==> Done. Headless ocd binaries in $OUT_DIR"
