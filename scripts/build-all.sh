#!/usr/bin/env bash
# ─── build-all.sh ─────────────────────────────────────────────────────────────
# Build the release binaries — the app and its plugin helper — into dist/.
#
#   FEATURES=link ./scripts/build-all.sh   # optional cargo features for the app
# ──────────────────────────────────────────────────────────────────────────────
set -euo pipefail
cd "$(dirname "$0")/.."

FEATURES="${FEATURES:-}"
FEATURE_FLAGS=()
[[ -n "$FEATURES" ]] && FEATURE_FLAGS=(--features "$FEATURES")

DIST="dist"
# Start clean so stale files never ship.
rm -rf "$DIST"
mkdir -p "$DIST"

cargo build --release --bin kapellmeister "${FEATURE_FLAGS[@]}"
cargo build --release -p km-host --features lv2

for bin in kapellmeister km-host; do
  cp "target/release/$bin" "$DIST/$bin"
  strip "$DIST/$bin"
done
cp scripts/dist-start.sh "$DIST/start.sh"
chmod +x "$DIST/start.sh"
# User-tunable configuration and the template for the API keys.
cp config.json styles.json .env.example "$DIST/"

echo "✓ ${DIST}/kapellmeister ($(du -sh "$DIST/kapellmeister" | cut -f1)), ${DIST}/km-host ($(du -sh "$DIST/km-host" | cut -f1))"
