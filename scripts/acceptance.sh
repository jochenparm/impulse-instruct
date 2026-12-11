#!/usr/bin/env bash
# ─── acceptance.sh ────────────────────────────────────────────────────────────
# The acceptance suite: the real app and its window on a virtual display, with
# a private sound server. Runs the ci_ and local_ scenarios, and the billed_
# ones with --billed. The report and every scenario's evidence go to
# target/acceptance/<UTC stamp>/.
# ──────────────────────────────────────────────────────────────────────────────
set -euo pipefail
cd "$(dirname "$0")/.."

usage="Usage: $0 [--billed]"
tiers=(ci_ local_)
case ${1:-} in
  --billed) tiers+=(billed_) ;;
  -h|--help) echo "$usage"; exit 0 ;;
  '') ;;
  *) echo "$usage" >&2; exit 2 ;;
esac

for tool in pulseaudio pacat pactl parec; do
  if ! command -v "$tool" >/dev/null; then
    echo "Missing $tool. See the acceptance suite packages in docs/dev-setup.md." >&2
    exit 127
  fi
done

# LV2 plugins are scanned only by a helper built with the system's lilv.
helper_features=()
if pkg-config --exists lilv-0 2>/dev/null; then
  helper_features=(--features lv2)
fi
cargo build -p km-host "${helper_features[@]}"
cargo build --test acceptance

# The local_ scenarios play Surge XT in all three formats.
if cargo test --test acceptance -- --ignored --list local_ | grep -q '::local_'; then
  for bundle in "$HOME/.clap/Surge XT.clap" "$HOME/.vst3/Surge XT.vst3" "$HOME/.lv2/Surge XT.lv2" \
    "$HOME/.clap/Surge XT Effects.clap"; do
    if [[ ! -e "$bundle" ]]; then
      echo "Missing $bundle: the local_ scenarios need Surge XT and its effects." >&2
      exit 1
    fi
  done
fi

skip=()
if [[ ! -e /dev/snd/seq ]]; then
  echo "Skipping ci_10 and ci_14 (MIDI): this machine has no ALSA sequencer. The full local run requires one."
  skip=(--skip ci_10 --skip ci_14)
fi

status=0
./scripts/with-xvfb.sh cargo test --test acceptance -- --ignored --test-threads=1 "${tiers[@]}" "${skip[@]}" ||
  status=$?

# UTC stamps sort by time: the last folder is this run's.
shopt -s nullglob
runs=(target/acceptance/*/)
if (( ${#runs[@]} == 0 )); then
  echo "No acceptance run folder was written." >&2
  exit "$(( status == 0 ? 1 : status ))"
fi
run=${runs[-1]%/}
echo "Report: $run/report.md"

if command -v montage >/dev/null; then
  sheet=()
  for shot in "$run"/*/*.png; do
    scenario=$(basename "$(dirname "$shot")")
    # Shrunk as it is read: a hundred full-size screenshots exhaust montage.
    sheet+=('(' -label "$scenario/$(basename "$shot" .png)" "$shot" -thumbnail 480x270 ')')
  done
  if (( ${#sheet[@]} )); then
    montage "${sheet[@]}" -tile 4x -geometry 480x270+4+4 "$run/contact-sheet.png"
    echo "Contact sheet: $run/contact-sheet.png"
  fi
fi
exit "$status"
