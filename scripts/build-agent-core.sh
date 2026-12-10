#!/usr/bin/env bash
set -euo pipefail

# Build agentd (libagent_core.so) for Android arm64-v8a (16 KB aligned) and armeabi-v7a
# using cargo-ndk, outputting directly into android/app/src/main/jniLibs/.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
AGENTD_DIR="${AGENTD_DIR:-$ROOT_DIR/agentd}"
JNILIBS_DIR="${JNILIBS_DIR:-$ROOT_DIR/android/app/src/main/jniLibs}"
ANDROID_API="${ANDROID_API:-26}"
PROFILE="${PROFILE:-release}"

usage() {
  cat <<EOF
Usage: $(basename "$0") [--debug] [--abi <arm64-v8a|armeabi-v7a|all>]

Environment overrides:
  ANDROID_NDK_HOME   Path to Android NDK (required by cargo-ndk)
  ANDROID_API        Android minSdk API level (default: 26)
  AGENTD_DIR         Path to Rust workspace (default: $ROOT_DIR/agentd)
  JNILIBS_DIR        Output jniLibs directory (default: $ROOT_DIR/android/app/src/main/jniLibs)
  PROFILE            Cargo profile: release (default) or debug
EOF
}

TARGET_ABI="all"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --debug)
      PROFILE="debug"
      shift
      ;;
    --abi)
      TARGET_ABI="${2:-}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      usage
      exit 1
      ;;
  esac
done

if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "error: cargo-ndk not found. Install with: cargo install cargo-ndk --locked" >&2
  exit 1
fi

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  echo "error: ANDROID_NDK_HOME is not set" >&2
  exit 1
fi

if [[ ! -d "$AGENTD_DIR" ]]; then
  echo "error: agentd directory not found at $AGENTD_DIR" >&2
  exit 1
fi

CARGO_PROFILE_ARGS=()
if [[ "$PROFILE" == "release" ]]; then
  CARGO_PROFILE_ARGS+=(--release)
fi

mkdir -p "$JNILIBS_DIR"

build_abi() {
  local abi="$1"
  local extra_rustflags="${2:-}"

  echo "==> Building libagent_core.so for $abi (API $ANDROID_API, profile=$PROFILE)"
  (
    cd "$AGENTD_DIR"
    if [[ -n "$extra_rustflags" ]]; then
      RUSTFLAGS="${RUSTFLAGS:-} $extra_rustflags" \
        cargo ndk -t "$abi" -P "$ANDROID_API" -o "$JNILIBS_DIR" \
        build -p agent-core "${CARGO_PROFILE_ARGS[@]}"
    else
      cargo ndk -t "$abi" -P "$ANDROID_API" -o "$JNILIBS_DIR" \
        build -p agent-core "${CARGO_PROFILE_ARGS[@]}"
    fi
  )

  local so_path="$JNILIBS_DIR/$abi/libagent_core.so"
  if [[ ! -f "$so_path" ]]; then
    echo "error: expected output not found: $so_path" >&2
    exit 1
  fi
  echo "    Built: $so_path ($(du -h "$so_path" | awk '{print $1}'))"

  if [[ "$abi" == "arm64-v8a" ]]; then
    local readelf_bin=""
    readelf_bin="$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -name llvm-readelf -type f 2>/dev/null | head -n 1 || true)"
    if [[ -n "$readelf_bin" ]]; then
      echo "    Verifying 16 KB ELF LOAD alignment:"
      "$readelf_bin" -l "$so_path" | grep -E "LOAD|Align" | head -n 8 || true
    fi
  fi
}

case "$TARGET_ABI" in
  all)
    build_abi "arm64-v8a" "-C link-arg=-Wl,-z,max-page-size=16384"
    build_abi "armeabi-v7a" ""
    ;;
  arm64-v8a)
    build_abi "arm64-v8a" "-C link-arg=-Wl,-z,max-page-size=16384"
    ;;
  armeabi-v7a)
    build_abi "armeabi-v7a" ""
    ;;
  *)
    echo "error: unsupported ABI '$TARGET_ABI' (expected arm64-v8a, armeabi-v7a, or all)" >&2
    exit 1
    ;;
esac

echo "==> Done. Outputs in $JNILIBS_DIR"
