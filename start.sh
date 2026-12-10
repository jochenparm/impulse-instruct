#!/usr/bin/env bash
# ─── start.sh ─────────────────────────────────────────────────────────────────
# Build and launch Kapellmeister.
# Usage:
#   ./start.sh               # release build
#   ./start.sh --dev         # debug build + verbose logging
#   ./start.sh --port 9000   # any other option goes to the program (see --help)
# ──────────────────────────────────────────────────────────────────────────────
set -euo pipefail
cd "$(dirname "$0")"

BUILD_MODE="release"
LOG_LEVEL="info"
EXTRA_ARGS=()

for arg in "$@"; do
  case "$arg" in
    --dev)
      BUILD_MODE="debug"
      LOG_LEVEL="debug"
      ;;
    *)
      EXTRA_ARGS+=("$arg")
      ;;
  esac
done

if [[ "$BUILD_MODE" == "release" ]]; then
  CARGO_BUILD_FLAG="--release"
else
  CARGO_BUILD_FLAG=""
fi

echo "→ Building (${BUILD_MODE})…"
# The app and its plugin helper are built together; the app looks for
# km-host next to its own binary.
cargo build $CARGO_BUILD_FLAG --bin kapellmeister --bin km-host 2>&1

echo "→ Starting Kapellmeister…"
exec "./target/${BUILD_MODE}/kapellmeister" --log "${LOG_LEVEL}" "${EXTRA_ARGS[@]}"
