#!/usr/bin/env bash
# Build the app, private test plugin and helper, then run each scenario on its own display.
set -euo pipefail
cd "$(dirname "$0")/.."

usage="Usage: $0 [--ci-only] [--billed] [--jobs N]"
local_tier=(--tier local)
billed_tier=()
jobs=2
while (( $# )); do
  case $1 in
    --ci-only) local_tier=(); shift ;;
    --billed) billed_tier=(--tier billed); shift ;;
    --jobs) [[ $# -ge 2 && $2 =~ ^[1-9][0-9]*$ ]] || { echo "$usage" >&2; exit 2; }; jobs=$2; shift 2 ;;
    -h|--help) echo "$usage"; exit 0 ;;
    *) echo "$usage" >&2; exit 2 ;;
  esac
done

for tool in pulseaudio pacat pactl parec; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. See the acceptance suite packages in docs/dev-setup.md." >&2
    exit 127
  fi
done

helper_features=()
if pkg-config --exists lilv-0 2>/dev/null; then
  helper_features=(--features lv2)
fi
cargo build -p km-host "${helper_features[@]}"
binary=$(cargo build --test acceptance --message-format=json-render-diagnostics | python3 -c '
import json, sys
for line in sys.stdin:
    obj = json.loads(line)
    if obj.get("executable") and obj["target"]["name"] == "acceptance":
        print(obj["executable"])
')
[[ -x $binary ]] || { echo 'Cargo did not produce the acceptance executable.' >&2; exit 1; }

if (( ${#local_tier[@]} )); then
  for bundle in "$HOME/.clap/Surge XT.clap" "$HOME/.vst3/Surge XT.vst3" "$HOME/.lv2/Surge XT.lv2" \
    "$HOME/.clap/Surge XT Effects.clap"; do
    if [[ ! -e "$bundle" ]]; then
      echo "Missing $bundle. See the acceptance suite packages in docs/dev-setup.md." >&2
      exit 1
    fi
  done
fi
exec ./scripts/run-acceptance "$binary" --tier ci "${local_tier[@]}" "${billed_tier[@]}" --jobs "$jobs" --contact-sheet
