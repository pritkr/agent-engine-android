#!/usr/bin/env bash
set -euo pipefail

# Build or package Bionic-linked busybox (ash + sed/awk/tar/patch + coreutils)
# for arm64-v8a (16 KB aligned) and armeabi-v7a using the Android NDK clang toolchain.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

BUSYBOX_VERSION="${BUSYBOX_VERSION:-1.36.1}"
BUSYBOX_URL="${BUSYBOX_URL:-https://busybox.net/downloads/busybox-${BUSYBOX_VERSION}.tar.bz2}"
BUSYBOX_SHA256="${BUSYBOX_SHA256:-b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314}"
BUILD_DIR="${BUILD_DIR:-/tmp/busybox-bionic-build}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/build/busybox}"
ANDROID_API="${ANDROID_API:-26}"

usage() {
  cat <<EOF
Usage: $(basename "$0") [--abi <arm64-v8a|armeabi-v7a|all>] [--package-only <prebuilt_dir>]

Environment overrides:
  ANDROID_NDK_HOME   Path to Android NDK (required for building from source)
  ANDROID_API        Android minSdk API level (default: 26)
  BUSYBOX_VERSION    BusyBox version (default: 1.36.1)
  OUT_DIR            Output directory (default: $ROOT_DIR/build/busybox)
EOF
}

TARGET_ABI="all"
PREBUILT_DIR=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --abi)
      TARGET_ABI="${2:-}"
      shift 2
      ;;
    --package-only)
      PREBUILT_DIR="${2:-}"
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

if [[ -n "$PREBUILT_DIR" ]]; then
  for abi in arm64-v8a armeabi-v7a; do
    if [[ "$TARGET_ABI" != "all" && "$TARGET_ABI" != "$abi" ]]; then
      continue
    fi
    src="$PREBUILT_DIR/$abi/busybox"
    if [[ ! -f "$src" ]]; then
      echo "error: prebuilt binary not found: $src" >&2
      exit 1
    fi
    mkdir -p "$OUT_DIR/$abi"
    cp "$src" "$OUT_DIR/$abi/busybox"
    chmod +x "$OUT_DIR/$abi/busybox"
    echo "==> Packaged prebuilt $OUT_DIR/$abi/busybox"
  done
  exit 0
fi

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  echo "error: ANDROID_NDK_HOME is not set" >&2
  exit 1
fi

HOST_TAG="$(ls -1 "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" | head -n 1)"
TOOLCHAIN_BIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST_TAG/bin"
if [[ ! -d "$TOOLCHAIN_BIN" ]]; then
  echo "error: NDK LLVM toolchain not found at $TOOLCHAIN_BIN" >&2
  exit 1
fi

mkdir -p "$BUILD_DIR"
TARBALL="$BUILD_DIR/busybox-${BUSYBOX_VERSION}.tar.bz2"
if [[ ! -f "$TARBALL" ]]; then
  echo "==> Downloading BusyBox ${BUSYBOX_VERSION}"
  curl -fsSL "$BUSYBOX_URL" -o "$TARBALL"
fi
echo "$BUSYBOX_SHA256  $TARBALL" | shasum -a 256 -c -

SRC_DIR="$BUILD_DIR/busybox-${BUSYBOX_VERSION}"

configure_bionic_applets() {
  local cfg="$1/.config"
  # Start from allnoconfig or defconfig and tune for Android Bionic headless shell + tools
  make -C "$1" allnoconfig >/dev/null
  python3 - "$cfg" <<'PY'
import pathlib, sys

p = pathlib.Path(sys.argv[1])
text = p.read_text()

enable = [
    "CONFIG_STATIC=y",
    "CONFIG_LFS=y",
    "CONFIG_FEATURE_PREFER_APPLETS=y",
    "CONFIG_FEATURE_SH_STANDALONE=y",
    "CONFIG_ASH=y",
    "CONFIG_SH_IS_ASH=y",
    "CONFIG_ASH_OPTIMIZE_FOR_SIZE=y",
    "CONFIG_ASH_INTERNAL_GLOB=y",
    "CONFIG_ASH_BASH_COMPAT=y",
    "CONFIG_ASH_JOB_CONTROL=y",
    "CONFIG_ASH_ALIAS=y",
    "CONFIG_ASH_GETOPTS=y",
    "CONFIG_ASH_BUILTIN_ECHO=y",
    "CONFIG_ASH_BUILTIN_PRINTF=y",
    "CONFIG_ASH_BUILTIN_TEST=y",
    "CONFIG_ASH_CMDCMD=y",
    "CONFIG_SED=y",
    "CONFIG_AWK=y",
    "CONFIG_TAR=y",
    "CONFIG_FEATURE_TAR_CREATE=y",
    "CONFIG_FEATURE_TAR_AUTODETECT=y",
    "CONFIG_GZIP=y",
    "CONFIG_GUNZIP=y",
    "CONFIG_PATCH=y",
    "CONFIG_CAT=y",
    "CONFIG_CP=y",
    "CONFIG_MV=y",
    "CONFIG_RM=y",
    "CONFIG_MKDIR=y",
    "CONFIG_RMDIR=y",
    "CONFIG_LN=y",
    "CONFIG_LS=y",
    "CONFIG_FIND=y",
    "CONFIG_XARGS=y",
    "CONFIG_GREP=y",
    "CONFIG_EGREP=y",
    "CONFIG_HEAD=y",
    "CONFIG_TAIL=y",
    "CONFIG_WC=y",
    "CONFIG_SORT=y",
    "CONFIG_UNIQ=y",
    "CONFIG_CUT=y",
    "CONFIG_TR=y",
    "CONFIG_ECHO=y",
    "CONFIG_PRINTF=y",
    "CONFIG_TEST=y",
    "CONFIG_TRUE=y",
    "CONFIG_FALSE=y",
    "CONFIG_PWD=y",
    "CONFIG_ENV=y",
    "CONFIG_WHICH=y",
    "CONFIG_BASENAME=y",
    "CONFIG_DIRNAME=y",
    "CONFIG_REALPATH=y",
    "CONFIG_READLINK=y",
    "CONFIG_STAT=y",
    "CONFIG_TOUCH=y",
    "CONFIG_CHMOD=y",
    "CONFIG_DATE=y",
    "CONFIG_SLEEP=y",
    "CONFIG_MKTEMP=y",
    "CONFIG_TEE=y",
    "CONFIG_DIFF=y",
    "CONFIG_EXPR=y",
    "CONFIG_SEQ=y",
    "CONFIG_SHA256SUM=y",
    "CONFIG_BASE64=y",
]

for item in enable:
    key = item.split("=")[0]
    lines = [l for l in text.splitlines() if not l.startswith(f"{key}=") and not l.startswith(f"# {key} is not set")]
    lines.append(item)
    text = "\n".join(lines) + "\n"

p.write_text(text)
PY
  yes "" | make -C "$1" oldconfig >/dev/null 2>&1 || true
}

build_busybox_abi() {
  local abi="$1"
  local clang_triple="$2"
  local extra_ldflags="${3:-}"

  local abi_src="$BUILD_DIR/src-$abi"
  rm -rf "$abi_src"
  mkdir -p "$abi_src"
  tar -xjf "$TARBALL" -C "$abi_src" --strip-components=1

  echo "==> Configuring BusyBox ${BUSYBOX_VERSION} for $abi (Bionic API $ANDROID_API)"
  configure_bionic_applets "$abi_src"

  local cc="${TOOLCHAIN_BIN}/${clang_triple}${ANDROID_API}-clang"
  local ar="${TOOLCHAIN_BIN}/llvm-ar"
  local strip="${TOOLCHAIN_BIN}/llvm-strip"
  local jobs
  jobs="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"

  echo "==> Compiling BusyBox for $abi"
  make -C "$abi_src" -j"$jobs" \
    ARCH="${abi}" \
    CC="$cc" \
    LD="$cc" \
    AR="$ar" \
    STRIP="$strip" \
    HOSTCC=cc \
    EXTRA_CFLAGS="-Os -fPIE -DANDROID -D__ANDROID_API__=${ANDROID_API}" \
    EXTRA_LDFLAGS="-pie ${extra_ldflags}" \
    busybox

  mkdir -p "$OUT_DIR/$abi"
  cp "$abi_src/busybox" "$OUT_DIR/$abi/busybox"
  "$strip" "$OUT_DIR/$abi/busybox"
  chmod +x "$OUT_DIR/$abi/busybox"
  echo "    Built: $OUT_DIR/$abi/busybox ($(du -h "$OUT_DIR/$abi/busybox" | awk '{print $1}'))"
}

case "$TARGET_ABI" in
  all)
    build_busybox_abi "arm64-v8a" "aarch64-linux-android" "-Wl,-z,max-page-size=16384"
    build_busybox_abi "armeabi-v7a" "armv7a-linux-androideabi" ""
    ;;
  arm64-v8a)
    build_busybox_abi "arm64-v8a" "aarch64-linux-android" "-Wl,-z,max-page-size=16384"
    ;;
  armeabi-v7a)
    build_busybox_abi "armeabi-v7a" "armv7a-linux-androideabi" ""
    ;;
  *)
    echo "error: unsupported ABI '$TARGET_ABI' (expected all, arm64-v8a, or armeabi-v7a)" >&2
    exit 1
    ;;
esac

echo "==> Done. Bionic busybox binaries in $OUT_DIR"
