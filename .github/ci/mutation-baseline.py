"""Measure all workspace mutants and the LV2 build of the plugin host, using unit tests."""

import argparse
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile
import time


TOOL = "cargo-mutants 27.1.0"
CONFIGS = {
    "workspace": (["--workspace"], []),
    "lv2": (["--package=km-host"], ["--features=km-host/lv2"]),
}
PRODUCT = {"kapellmeister", "km-host", "km-ipc"}
# First applicable outcome wins when the same change was tested in both builds.
CLASSIFY = {"CaughtMutant": "caught", "Timeout": "timeout", "MissedMutant": "missed",
            "Unviable": "unviable"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def write(path, data):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(data, sort_keys=True) + "\n")
    temporary.replace(path)


def read(path):
    return json.loads(path.read_text())


def output(args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def metadata(cwd):
    tool = output(["cargo-mutants", "mutants", "--version"], cwd)
    require(tool == TOOL, f"expected {TOOL}, got {tool}")
    return {"tool": tool, "cargo": output(["cargo", "--version"], cwd),
            "rustc": output(["rustc", "--version"], cwd)}


def snapshot(cwd, head):
    # Both the pristine controls and the mutated tests use this exact tree.
    # An interrupted in-place mutation can only affect the temporary copy.
    with subprocess.Popen(["git", "archive", head], stdout=subprocess.PIPE) as archive:
        subprocess.run(["tar", "-xf", "-", "-C", cwd], stdin=archive.stdout, check=True)
        archive.stdout.close()
        require(archive.wait() == 0, "could not export the measured commit")


def command(config):
    packages, features = CONFIGS[config]
    return ["cargo-mutants", "mutants", "--no-config", "--test-workspace=true",
            "--cap-lints=false", "--cargo-arg=--locked", *packages, *features]


def matrix(manifest):
    rows = []
    for config, names in manifest["candidates"].items():
        size = manifest["per_shard"]
        count = (len(names) + size - 1) // size
        rows.extend({"config": config, "index": i, "shard": f"{i}/{count}"} for i in range(count))
    require(0 < len(rows) <= 256, f"GitHub cannot run this matrix of {len(rows)} shards")
    return rows


def inventory(out, per_shard):
    require(per_shard > 0, "--per-shard must be positive")
    head = output(["git", "rev-parse", "HEAD"])
    with tempfile.TemporaryDirectory() as source:
        snapshot(source, head)
        manifest = {"schema": 1, "head": head, **metadata(source),
                    "per_shard": per_shard, "candidates": {}, "packages": {}}
        for config in CONFIGS:
            rows = json.loads(output([*command(config), "--list", "--json"], source))
            names = [row["name"] for row in rows]
            require(names and len(set(names)) == len(names), f"empty or duplicate {config} inventory")
            for row in rows:
                owner = manifest["packages"].setdefault(row["name"], row["package"])
                require(owner == row["package"], f"candidate package changed: {row['name']}")
            manifest["candidates"][config] = names
    write(out / "matrix.json", {"include": matrix(manifest)})
    write(out / "inventory.json", manifest)


def identity(directory):
    path = directory / "inventory.json"
    return read(path), hashlib.sha256(path.read_bytes()).hexdigest()


def phases(row):
    return [(step["phase"], step["process_status"]) for step in row["phase_results"]]


def verified_result(row, raw):
    name = row["scenario"]["Mutant"]["name"]
    outcome = CLASSIFY.get(row["summary"])
    require(outcome is not None, f"inconclusive result: {name} ({row['summary']})")
    steps = phases(row)
    if outcome in ("timeout", "missed"):
        test_status = "Timeout" if outcome == "timeout" else "Success"
        require(steps == [("Build", "Success"), ("Test", test_status)],
                f"{name}: {outcome} without a successful build and recorded test {test_status}")
        return outcome
    before_failure = [("Build", "Success")] if outcome == "caught" else []
    failure_phase = "Test" if outcome == "caught" else "Build"
    require(steps and steps[:-1] == before_failure and steps[-1][0] == failure_phase
            and isinstance(steps[-1][1], dict) and steps[-1][1].get("Failure", 0) > 0,
            f"{name}: {outcome} without a {failure_phase} failure")
    # Cargo also exits 101 on a compiler crash, disk exhaustion, or a broken
    # test launcher. Do not turn those into a kill or a smaller denominator.
    log = (raw / row["log_path"]).read_text(errors="replace").split("*** cargo ", 1)[-1]
    if outcome == "unviable":
        witness = re.search(r"^error(?:\[E\d{4}\])?: [^\n]+\n\s*--> ", log, re.M)
    else:
        witness = re.search(r"^test result: FAILED\.|process didn't exit successfully: .*"
                            r"\(signal: \d+, SIG(?:ABRT|BUS|FPE|ILL|SEGV)", log, re.M)
    require(witness, f"{name}: {outcome} without a compiler diagnostic or failing test")
    return outcome


def shard(out, directory, config, part):
    manifest, digest = identity(directory)
    report = {"inventory": digest, "config": config, "shard": part, "status": "incomplete"}
    path = out / "shard.json"
    write(path, report)
    try:
        require(output(["git", "rev-parse", "HEAD"]) == manifest["head"], "inventory has another HEAD")
        require(any(row["config"] == config and row["shard"] == part for row in matrix(manifest)),
                f"unplanned shard {config} {part}")
        index, count = map(int, part.split("/"))
        expected = set(manifest["candidates"][config][index::count])
        with tempfile.TemporaryDirectory() as source:
            snapshot(source, manifest["head"])
            require(metadata(source) == {k: manifest[k] for k in ("tool", "cargo", "rustc")},
                    "toolchain differs from inventory")
            env = dict(os.environ, CI="true", CARGO_TARGET_DIR=str(Path(source) / "target"))
            # Tests must load the freshly built (potentially mutated) helper beside them.
            env["CARGO_TERM_COLOR"] = "never"
            env.pop("KM_HOST", None)
            env.pop("CARGO_MUTANTS_JOBS", None)
            features = CONFIGS[config][1]
            with (out / "pristine.log").open("w") as log:
                tests = ["cargo", "test", "--locked", "--workspace", *features]
                for args in (["cargo", "build", "--locked", "-p", "km-host", *features],
                             [*tests, "--no-run"], tests):
                    print("+", *args, file=log, flush=True)
                    started = time.monotonic()
                    subprocess.run(args, cwd=source, env=env, stdout=log, stderr=subprocess.STDOUT,
                                   check=True)
                test_seconds = time.monotonic() - started
            # The tool estimates time from only packages containing this shard's
            # mutants. The actual trials execute the entire workspace.
            minimum = max(20, math.ceil(5 * test_seconds))
            report.update(pristine="passed", pristine_test_seconds=test_seconds,
                          minimum_test_timeout=minimum)
            write(path, report)
            args = [*command(config), "--in-place", "--sharding=round-robin",
                    "--shard", part, "--minimum-test-timeout", str(minimum), "--output", str(out)]
            with (out / "mutation.log").open("w") as log:
                print("+", *args, file=log, flush=True)
                code = subprocess.run(args, cwd=source, env=env, stdout=log,
                                      stderr=subprocess.STDOUT).returncode
        report["exit"] = code
        require(code in (0, 2, 3), f"cargo-mutants exited {code}; see mutation.log and mutants.out")
        raw = out / "mutants.out"
        run = read(raw / "outcomes.json")
        require(run["cargo_mutants_version"] == TOOL.split()[1] and run["end_time"],
                "incomplete run or unexpected outcomes version")
        outcomes = run["outcomes"]
        baseline = [row for row in outcomes if row["scenario"] == "Baseline"]
        require(len(baseline) == 1 and baseline[0]["summary"] == "Success"
                and phases(baseline[0]) == [("Build", "Success"), ("Test", "Success")],
                "missing or failed shard baseline")
        results = {}
        for row in outcomes:
            if row["scenario"] != "Baseline":
                name = row["scenario"]["Mutant"]["name"]
                require(name not in results, f"duplicate result: {name}")
                results[name] = verified_result(row, raw)
        listed = [m["name"] for m in read(raw / "mutants.json")]
        require(len(listed) == len(expected) and set(listed) == results.keys() == expected,
                "shard inventory or outcomes do not match partition")
        counts = Counter(results.values())
        expected_exit = 3 if counts["timeout"] else 2 if counts["missed"] else 0
        require(all(counts[k] == run[k] for k in CLASSIFY.values())
                and run["total_mutants"] == len(expected) and code == expected_exit,
                "shard counters or exit disagree with outcomes")
        report.update(status="complete", results=results)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        raise
    finally:
        write(path, report)


def combine(out, directory, paths):
    manifest, digest = identity(directory)
    remaining = {(row["config"], row["shard"]) for row in matrix(manifest)}
    results = {}
    for path in paths:
        report = read(path)
        key = (report["config"], report["shard"])
        require(report["inventory"] == digest and key in remaining, f"wrong or duplicate shard: {path}")
        require(report["status"] == "complete" and report["pristine"] == "passed",
                f"incomplete shard: {path}")
        remaining.remove(key)
        config, part = key
        index, count = map(int, part.split("/"))
        expected = set(manifest["candidates"][config][index::count])
        require(report["results"].keys() == expected, f"incomplete partition: {path}")
        for name, result in report["results"].items():
            require(result in CLASSIFY.values(), f"unknown result: {result}")
            results.setdefault(name, {})[config] = result
    require(not remaining, f"missing {len(remaining)} shard(s)")
    # Each source change counts once. Preserve all feature observations, and
    # call it unviable only if it failed to compile in every applicable build.
    counts = dict.fromkeys(CLASSIFY.values(), 0)
    product_counts = counts.copy()
    package_counts = {}
    all_observations = Counter()
    for name, observations in results.items():
        all_observations.update(observations.values())
        classification = next(k for k in CLASSIFY.values() if k in observations.values())
        counts[classification] += 1
        package = manifest["packages"][name]
        package_counts.setdefault(package, dict.fromkeys(CLASSIFY.values(), 0))[classification] += 1
        if package in PRODUCT:
            product_counts[classification] += 1
    summary = {k: manifest[k] for k in ("schema", "tool", "cargo", "rustc", "head")}
    observation_counts = {"timeout": all_observations["timeout"], "total": all_observations.total()}
    write(out / "mutations.json", {**summary, "counts": counts, "product_counts": product_counts,
                                   "package_counts": package_counts, "results": results,
                                   "observations": observation_counts})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    discover = commands.add_parser("inventory")
    discover.add_argument("out", type=Path)
    discover.add_argument("--per-shard", type=int, default=120)
    run = commands.add_parser("shard")
    gather = commands.add_parser("combine")
    for cmd in (run, gather):
        cmd.add_argument("out", type=Path)
        cmd.add_argument("inventory", type=Path)
    run.add_argument("config", choices=CONFIGS)
    run.add_argument("part", metavar="I/N")
    gather.add_argument("reports", type=Path, nargs="+", metavar="SHARD_JSON")
    args = parser.parse_args()
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.action == "inventory":
        inventory(args.out, args.per_shard)
    elif args.action == "shard":
        shard(args.out, args.inventory, args.config, args.part)
    else:
        combine(args.out, args.inventory, args.reports)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        sys.exit(f"Mutation baseline failed: {exc}")
