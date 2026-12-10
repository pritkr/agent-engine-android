#!/usr/bin/env bash
set -euo pipefail

# Push compiled binaries to /data/local/tmp/agent-spike on a connected Android device
# via adb to verify:
#   1. 16 KB ELF page alignment (arm64-v8a)
#   2. execve() execution permissions
#   3. Android netd DNS resolution
#   4. Resident Set Size (VmRSS / VmHWM) of headless ocd

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

DEVICE_DIR="${DEVICE_DIR:-/data/local/tmp/agent-spike}"
OCD_DIR="${OCD_DIR:-$ROOT_DIR/build/ocd}"
BUSYBOX_DIR="${BUSYBOX_DIR:-$ROOT_DIR/build/busybox}"
JNILIBS_DIR="${JNILIBS_DIR:-$ROOT_DIR/android/app/src/main/jniLibs}"

if ! command -v adb >/dev/null 2>&1; then
  echo "error: adb not found in PATH" >&2
  exit 1
fi

echo "==> Waiting for adb device..."
adb wait-for-device
ABI="$(adb shell getprop ro.product.cpu.abi | tr -d '\r\n')"
API="$(adb shell getprop ro.build.version.sdk | tr -d '\r\n')"
PAGESIZE="$(adb shell getconf PAGESIZE 2>/dev/null | tr -d '\r\n' || echo "unknown")"
echo "    Device ABI=$ABI, SDK=$API, PAGESIZE=$PAGESIZE"

adb shell "mkdir -p '$DEVICE_DIR'"

# 1. Check 16 KB alignment locally with llvm-readelf if NDK is available
if [[ -n "${ANDROID_NDK_HOME:-}" ]]; then
  READELF="$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -name llvm-readelf -type f 2>/dev/null | head -n 1 || true)"
  if [[ -n "$READELF" ]]; then
    for bin in "$JNILIBS_DIR/$ABI/libagent_core.so" "$OCD_DIR/$ABI/ocd" "$BUSYBOX_DIR/$ABI/busybox"; do
      if [[ -f "$bin" ]]; then
        echo "==> ELF LOAD alignment for $(basename "$bin") ($ABI):"
        "$READELF" -l "$bin" | grep -E "LOAD|Align" | head -n 6 || true
      fi
    done
  fi
fi

# 2. Push & verify busybox execve()
if [[ -f "$BUSYBOX_DIR/$ABI/busybox" ]]; then
  echo "==> Pushing busybox ($ABI) -> $DEVICE_DIR/busybox"
  adb push "$BUSYBOX_DIR/$ABI/busybox" "$DEVICE_DIR/busybox" >/dev/null
  adb shell "chmod 0755 '$DEVICE_DIR/busybox'"
  echo "    execve() check:"
  adb shell "'$DEVICE_DIR/busybox' ash -c 'echo busybox-ash-ok && uname -m'"
else
  echo "==> Skipping busybox (not built at $BUSYBOX_DIR/$ABI/busybox)"
fi

# 3. Verify netd DNS resolution
echo "==> Verifying netd DNS resolution on device"
adb shell "ping -c 1 -W 3 api.anthropic.com >/dev/null 2>&1 && echo '    netd DNS + ICMP ok' || getprop net.dns1"

# 4. Push & verify ocd execve() + RSS
if [[ -f "$OCD_DIR/$ABI/ocd" ]]; then
  echo "==> Pushing ocd ($ABI) -> $DEVICE_DIR/ocd"
  adb push "$OCD_DIR/$ABI/ocd" "$DEVICE_DIR/ocd" >/dev/null
  adb shell "chmod 0755 '$DEVICE_DIR/ocd'"
  echo "    ocd --version:"
  adb shell "'$DEVICE_DIR/ocd' --version || true"

  echo "==> Measuring headless ocd RSS (5s smoke run)"
  adb shell "
    HOME='$DEVICE_DIR' '$DEVICE_DIR/ocd' serve --hostname 127.0.0.1 --port 0 >/dev/null 2>&1 &
    PID=\$!
    sleep 3
    if [ -d \"/proc/\$PID\" ]; then
      grep -E 'Name:|VmRSS:|VmHWM:' \"/proc/\$PID/status\" || true
      kill \"\$PID\" 2>/dev/null || true
    else
      echo 'ocd exited before RSS check'
    fi
  "
else
  echo "==> Skipping ocd (not built at $OCD_DIR/$ABI/ocd)"
fi

echo "==> Spike verification complete."
