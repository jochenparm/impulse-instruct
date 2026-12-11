"""Compare complete main measurements using exact ratios before rounding for display."""

import argparse
import json
import os
from pathlib import Path
import re

METRICS = ("Product branches", "Product mutations", "Workspace mutations")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def natural(number):
    return type(number) is int and number >= 0


def mutation_score(counts):
    caught, missed, timeout, unviable = (
        counts[k] for k in ("caught", "missed", "timeout", "unviable")
    )
    require(
        all(map(natural, (caught, missed, timeout, unviable))),
        "invalid mutation counts",
    )
    return [caught, caught + missed + timeout]


def measure(coverage, mutations, expected_head):
    profile = coverage["kapellmeister"]
    head = mutations["head"]
    require(
        head == profile["head"] and re.fullmatch("[0-9a-f]{40}", head),
        "measurement heads differ or are invalid",
    )
    require(
        not expected_head or expected_head == head,
        "measurement differs from the checked-out workflow head",
    )
    require(
        coverage["type"] == "kapellmeister.product-branches"
        and coverage["version"] == 1
        and len(coverage["data"]) == 1,
        "expected one complete product branch report",
    )
    data = coverage["data"][0]
    require(
        data["files"] and mutations["schema"] == 1,
        "missing coverage files or unknown mutation schema",
    )
    branches = data["totals"]["branches"]
    return {
        "schema": 1,
        "head": head,
        "profile": {
            "coverage_rustc": profile["rustc"],
            "coverage_tool": profile["tool"],
            "alsa_sequencer": profile["alsa_sequencer"],
            "mutation_tool": mutations["tool"],
            "mutation_rustc": mutations["rustc"],
            "mutation_cargo": mutations["cargo"],
        },
        "timeouts": [
            mutations["observations"]["timeout"],
            mutations["observations"]["total"],
        ],
        "metrics": {
            "Product branches": [branches["covered"], branches["count"]],
            "Product mutations": mutation_score(mutations["product_counts"]),
            "Workspace mutations": mutation_score(mutations["counts"]),
        },
    }


def validate(baseline):
    require(
        baseline["schema"] == 1 and re.fullmatch("[0-9a-f]{40}", baseline["head"]),
        "invalid baseline identity",
    )
    profile = baseline["profile"]
    require(type(profile["alsa_sequencer"]) is bool, "invalid ALSA status")
    for key in (
        "coverage_rustc",
        "coverage_tool",
        "mutation_tool",
        "mutation_rustc",
        "mutation_cargo",
    ):
        require(
            isinstance(profile[key], str) and profile[key].strip(),
            f"missing tool identity: {key}",
        )
    require(set(baseline["metrics"]) == set(METRICS), "incomplete baseline metrics")
    for name, pair in [
        *baseline["metrics"].items(),
        ("Mutation test timeouts", baseline["timeouts"]),
    ]:
        covered, total = pair
        require(
            natural(covered) and natural(total) and 0 <= covered <= total and total > 0,
            f"invalid counts for {name}",
        )


def score(pair):
    return f"{pair[0]}/{pair[1]} ({100 * pair[0] / pair[1]:.3f}%)"


def compare(current, previous):
    validate(current)
    if previous is not None:
        validate(previous)
        require(
            not previous["profile"]["alsa_sequencer"]
            or current["profile"]["alsa_sequencer"],
            "previous measurement included the ALSA sequencer scenarios",
        )
    lines = [
        f"## Test strength for `{current['head']}`",
        "",
        "| Measure | Current | Previous | Result |",
        "| --- | ---: | ---: | --- |",
    ]
    regressions = []
    for name in METRICS:
        now = current["metrics"][name]
        old = previous["metrics"][name] if previous is not None else None
        lower = old is not None and now[0] * old[1] < old[0] * now[1]
        if lower:
            regressions.append(name)
        result = (
            "Regression"
            if lower
            else ("Pass" if old is not None else "Initial baseline")
        )
        lines.append(
            f"| {name} | {score(now)} | {score(old) if old else '—'} | {result} |"
        )
    now = current["timeouts"]
    old = previous["timeouts"] if previous is not None else None
    increased = old is not None and now[0] * old[1] > old[0] * now[1]
    lines.append(
        f"| Timed-out mutation observations | {score(now)} | {score(old) if old else '—'} | {'Increased' if increased else 'Reported'} |"
    )
    if previous is not None:
        changed = [
            key
            for key, value in current["profile"].items()
            if previous["profile"][key] != value
        ]
        if changed:
            lines.extend(
                [
                    "",
                    "Measurement settings changed: "
                    + ", ".join(changed)
                    + ". See the artifact for versions.",
                ]
            )
    return "\n".join(lines) + "\n", regressions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("coverage", "mutations", "out"):
        parser.add_argument(name, type=Path)
    parser.add_argument("previous", nargs="?", type=Path)
    args = parser.parse_args()
    current = measure(
        json.loads(args.coverage.read_text()),
        json.loads(args.mutations.read_text()),
        os.getenv("GITHUB_SHA"),
    )
    validate(current)
    args.out.write_text(json.dumps(current, indent=2) + "\n")
    previous = json.loads(args.previous.read_text()) if args.previous else None
    if args.previous and previous is None:
        raise ValueError("previous baseline is empty")
    summary, regressions = compare(current, previous)
    print(summary, end="")
    if path := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as stream:
            stream.write(summary)
    if regressions and (path := os.getenv("GITHUB_OUTPUT")):
        with open(path, "a") as stream:
            print("declines=" + json.dumps(regressions), file=stream)
    return int(bool(regressions))


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, KeyError, TypeError, ValueError) as error:
        raise SystemExit(f"Strength measurement failed: {error}")
