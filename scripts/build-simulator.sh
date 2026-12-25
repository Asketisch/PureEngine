#!/usr/bin/env bash
# 本地自编译 Cocos 式 PureEngine 模拟器（macOS / Linux）。
# 仅在引擎源码（Cargo.toml / Cargo.lock / crates/*/Cargo.toml / crates/*/src/**）变化或传 --force 时重编；
# 修改脚本项目、examples/ 或资产不会触发重编。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

PROFILE="release"
TARGET=""
DYNAMIC_LINKING="false"
FORCE="false"
BUNDLE_APP="false"
OUT_DIR=""

usage() {
  cat <<'EOF'
Usage: scripts/build-simulator.sh [options]

Options:
  --target <triple>   Rust target triple (default: host triple from `rustc -vV`)
  --release           Build optimised release simulator (default)
  --dev               Build dev simulator (faster engine rebuilds)
  --dynamic-linking   Enable `dynamic-linking` feature (dev-only engine iteration)
  --bundle-app        On macOS, also create PureSimulator.app bundle
  --out <dir>         Output directory (default: dist/simulator/<target>)
  --force             Rebuild even if engine fingerprint is unchanged
  -h, --help          Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      [[ $# -ge 2 ]] || { echo "error: --target requires a value" >&2; exit 2; }
      TARGET="$2"
      shift 2
      ;;
    --release)
      PROFILE="release"
      shift
      ;;
    --dev)
      PROFILE="dev"
      shift
      ;;
    --dynamic-linking)
      DYNAMIC_LINKING="true"
      shift
      ;;
    --bundle-app)
      BUNDLE_APP="true"
      shift
      ;;
    --out)
      [[ $# -ge 2 ]] || { echo "error: --out requires a value" >&2; exit 2; }
      OUT_DIR="$2"
      shift 2
      ;;
    --force)
      FORCE="true"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

HOST_TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
if [[ -z "$TARGET" ]]; then
  TARGET="$HOST_TRIPLE"
fi
if [[ -z "$OUT_DIR" ]]; then
  OUT_DIR="$REPO_ROOT/dist/simulator/$TARGET"
fi

sha256_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 | awk '{print $1}'
  else
    echo "error: neither sha256sum nor shasum found" >&2
    exit 1
  fi
}

compute_fingerprint() {
  local files=()
  [[ -f Cargo.toml ]] && files+=("Cargo.toml")
  [[ -f Cargo.lock ]] && files+=("Cargo.lock")
  while IFS= read -r f; do
    files+=("$f")
  done < <(find crates -maxdepth 2 -name Cargo.toml -type f | LC_ALL=C sort)
  while IFS= read -r f; do
    files+=("$f")
  done < <(find crates -path 'crates/*/src/*' -type f | LC_ALL=C sort)

  {
    printf 'target=%s\nprofile=%s\ndynamic_linking=%s\n' "$TARGET" "$PROFILE" "$DYNAMIC_LINKING"
    for f in "${files[@]}"; do
      printf 'file=%s\n' "$f"
      sha256_stdin < "$f"
    done
  } | sha256_stdin
}

FINGERPRINT="$(compute_fingerprint)"
BIN_NAME="pure-simulator"
if [[ "$TARGET" == *windows* ]]; then
  BIN_NAME="pure-simulator.exe"
fi
OUT_BIN="$OUT_DIR/$BIN_NAME"
FP_FILE="$OUT_DIR/fingerprint.txt"
EXPECTED_FP="$(printf 'target=%s\nprofile=%s\ndynamic_linking=%s\nfingerprint=%s\n' "$TARGET" "$PROFILE" "$DYNAMIC_LINKING" "$FINGERPRINT")"

if [[ "$FORCE" == "false" && -f "$OUT_BIN" && -f "$FP_FILE" ]]; then
  ACTUAL_FP="$(cat "$FP_FILE")"
  if [[ "$ACTUAL_FP" == "$EXPECTED_FP" ]]; then
    if [[ "$BUNDLE_APP" == "true" && "$(uname -s)" == "Darwin" && ! -d "$OUT_DIR/PureSimulator.app" ]]; then
      : # Fall through only to generate the missing .app wrapper below.
    else
      echo "Simulator is up to date (engine unchanged), skipping build: $OUT_BIN"
      exit 0
    fi
  fi
fi

NEED_BUILD="true"
if [[ "$FORCE" == "false" && -f "$OUT_BIN" && -f "$FP_FILE" && "$(cat "$FP_FILE")" == "$EXPECTED_FP" ]]; then
  NEED_BUILD="false"
fi

if [[ "$NEED_BUILD" == "true" ]]; then
  CARGO_ARGS=(build -p pureengine_cli --bin pure-simulator)
  PROFILE_DIR="debug"
  if [[ "$PROFILE" == "release" ]]; then
    CARGO_ARGS+=(--release)
    PROFILE_DIR="release"
  fi
  if [[ "$TARGET" != "$HOST_TRIPLE" ]]; then
    CARGO_ARGS+=(--target "$TARGET")
    BUILT_BIN="$REPO_ROOT/target/$TARGET/$PROFILE_DIR/$BIN_NAME"
  else
    BUILT_BIN="$REPO_ROOT/target/$PROFILE_DIR/$BIN_NAME"
  fi
  if [[ "$DYNAMIC_LINKING" == "true" ]]; then
    CARGO_ARGS+=(--features pureengine_cli/dynamic-linking)
    echo "note: --dynamic-linking is intended for local dev engine iteration; output depends on target/ shared libs" >&2
  fi

  echo "Building $BIN_NAME ($TARGET, $PROFILE)..."
  cargo "${CARGO_ARGS[@]}"

  mkdir -p "$OUT_DIR"
  cp "$BUILT_BIN" "$OUT_BIN"
  chmod +x "$OUT_BIN"
  printf '%s\n' "$EXPECTED_FP" > "$FP_FILE"
  echo "Wrote simulator: $OUT_BIN"
fi

if [[ "$BUNDLE_APP" == "true" ]]; then
  if [[ "$(uname -s)" == "Darwin" ]]; then
    APP_DIR="$OUT_DIR/PureSimulator.app"
    mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
    cp "$OUT_BIN" "$APP_DIR/Contents/MacOS/pure-simulator"
    chmod +x "$APP_DIR/Contents/MacOS/pure-simulator"
    cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>pure-simulator</string>
  <key>CFBundleIdentifier</key>
  <string>org.pureengine.simulator</string>
  <key>CFBundleName</key>
  <string>PureSimulator</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST
    echo "Wrote macOS app bundle: $APP_DIR"
  else
    echo "note: --bundle-app is only supported on macOS; skipped" >&2
  fi
fi
