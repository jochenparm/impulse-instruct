#!/usr/bin/env bash
# Collect LLVM branch outcomes across unit and real-window processes on Linux.
set -euo pipefail

output=$(realpath -m "${1:?usage: branch-coverage.sh OUTPUT.json}")
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
export RUSTUP_TOOLCHAIN=nightly-2026-12-11
head=$(git rev-parse HEAD)
rustc_version=$(rustc --version)
tool_version=$(cargo llvm-cov --version)
[[ "$tool_version" == 'cargo-llvm-cov 0.9.4' ]]
export CARGO_INCREMENTAL=0
export CARGO_TARGET_DIR
CARGO_TARGET_DIR=$(realpath -m "${CARGO_LLVM_COV_TARGET_DIR:-$root/target/branch-coverage}")
export CARGO_LLVM_COV_TARGET_DIR="$CARGO_TARGET_DIR"
mkdir -p "$(dirname "$output")"
coverage_env=$(cargo llvm-cov show-env --sh --branch --continuous-mode)
eval "$coverage_env"
cargo llvm-cov clean --workspace

export KM_HOST="$CARGO_TARGET_DIR/debug/km-host"
cargo build --locked -p km-host -p km-test-plugin
plugin="$CARGO_TARGET_DIR/debug/libkm_test_plugin.so"
test -s "$plugin"
run_units() {
    local manifest=$1
    shift
    cargo test --locked "$@" --tests --no-run --message-format=json-render-diagnostics >"$manifest"
    local binary beside executables
    executables=$(jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable != null) | .executable' "$manifest")
    test -n "$executables"
    # Current Cargo gives each libtest its own output directory. The native
    # tests open the fixture beside their executable, including the window.
    while IFS= read -r binary; do
        beside="${binary%/*}/libkm_test_plugin.so"
        if [[ ! "$beside" -ef "$plugin" ]]; then
            ln -sf "$plugin" "$beside"
        fi
    done <<< "$executables"
    cargo test --locked "$@" --tests
}
workspace_manifest="$CARGO_TARGET_DIR/workspace-tests.jsonl"
run_units "$workspace_manifest" --workspace
# Both feature variants publish debug/km-host. Keep the first coverage map
# alongside the merged profiles when Cargo publishes the LV2-capable helper.
default_host="$CARGO_TARGET_DIR/km-host-default"
cp "$KM_HOST" "$default_host"
cargo build --locked -p km-host --features lv2
run_units "$CARGO_TARGET_DIR/lv2-tests.jsonl" -p km-host --features lv2

# Use Cargo's executable path so the test plugin and helper are resolved
# relative to the same instrumented build that supplied CARGO_BIN_EXE.
acceptance=$(jq -ers '[.[] | select(.reason == "compiler-artifact" and .target.name == "acceptance" and .executable != null) | .executable] | if length == 1 then .[0] else error("missing or ambiguous acceptance executable") end' "$workspace_manifest")
test -s "$(dirname "$acceptance")/libkm_test_plugin.so"
test -x "$KM_HOST"
args=(--tier ci --jobs 1)
if [[ -e /dev/snd/seq ]]; then
    [[ -c /dev/snd/seq && -r /dev/snd/seq && -w /dev/snd/seq ]]
    alsa=true
else
    alsa=false
    export GITHUB_STEP_SUMMARY="${GITHUB_STEP_SUMMARY:-$output.alsa.md}"
    args+=(--report-missing-alsa)
fi
# Return the shared audio slot after each window, including on developer hosts.
cases=$("$acceptance" --ignored --list --format terse | grep -Ec '(^|::)ci_[^:]*: test$')
for ((index = 1; index <= cases; index++)); do
    flock /tmp/km-v258-live.lock scripts/run-acceptance "$acceptance" "${args[@]}" --shard "$index/$cases"
done

# One profile contains every test and subprocess. Libtest builds have different
# symbols, so they also need their own maps to attribute their counters.
llvm_bin="$(dirname "$(rustc --print target-libdir)")/bin"
profiles="$CARGO_TARGET_DIR/profiles.list"
find "$CARGO_TARGET_DIR" -maxdepth 1 -type f -name '*.profraw' -print >"$profiles"
test -s "$profiles"
data="$CARGO_TARGET_DIR/product.profdata"
"$llvm_bin/llvm-profdata" merge --sparse --failure-mode=any --input-files="$profiles" -o "$data"
source_root=$(python3 -c 'import os, re; print(re.escape(os.getcwd()))')
report=("$llvm_bin/llvm-cov" export --skip-functions --instr-profile="$data"
    "$CARGO_TARGET_DIR/debug/kapellmeister" --object="$default_host" --object="$KM_HOST"
    --include-filename-regex="^$source_root/(src|crates/km-(host|ipc)/src)/")
product="$CARGO_TARGET_DIR/production-map.json"
observed="$CARGO_TARGET_DIR/combined-map.json"
"${report[@]}" >"$product"
test_objects=$(jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable != null) | .executable' \
    "$workspace_manifest" "$CARGO_TARGET_DIR/lv2-tests.jsonl" | sort -u)
while IFS= read -r binary; do report+=(--object="$binary"); done <<< "$test_objects"
"${report[@]}" >"$observed"
temporary=$(mktemp "$output.XXXXXXXX")
trap 'rm -f -- "$temporary"' EXIT
python3 .github/ci/product-branches.py "$product" "$observed" "$head" "$rustc_version" "$tool_version" "$alsa" >"$temporary"
mv -- "$temporary" "$output"
