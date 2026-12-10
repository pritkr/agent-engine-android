#!/usr/bin/env bash
set -euo pipefail

# End-to-end integration verification for agent-engine-android:
#   1. Rust workspace unit & integration tests (agentd/)
#   2. Rust clippy lint check with -D warnings (agentd/)
#   3. Android NDK cross-compilation of libagent_core.so (arm64-v8a + armeabi-v7a)
#   4. Android Host APK debug build (:app:assembleDebug)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
AGENTD_DIR="$ROOT_DIR/agentd"
ANDROID_DIR="$ROOT_DIR/android"
JNILIBS_DIR="$ANDROID_DIR/app/src/main/jniLibs"

echo "==> [1/4] Running cargo test --workspace in $AGENTD_DIR"
(
  cd "$AGENTD_DIR"
  cargo test --workspace
)

echo "==> [2/4] Running cargo clippy --workspace --all-targets -- -D warnings in $AGENTD_DIR"
(
  cd "$AGENTD_DIR"
  cargo clippy --workspace --all-targets -- -D warnings
)

echo "==> [3/4] Building libagent_core.so for arm64-v8a and armeabi-v7a"
(
  cd "$ROOT_DIR"
  ./scripts/build-agent-core.sh
)

for abi in arm64-v8a armeabi-v7a; do
  so_path="$JNILIBS_DIR/$abi/libagent_core.so"
  if [[ ! -s "$so_path" ]]; then
    echo "error: expected non-empty native library at $so_path" >&2
    exit 1
  fi
  echo "    Verified: $so_path ($(du -h "$so_path" | awk '{print $1}'))"
done

echo "==> [4/4] Running Android unit tests & building debug APK (./gradlew testDebugUnitTest :app:assembleDebug)"
(
  cd "$ANDROID_DIR"
  ./gradlew testDebugUnitTest :app:assembleDebug
)

echo "==> All integration checks passed."
