"""Locate losses behind a strength regression using the two measured Git trees."""

from dataclasses import dataclass, replace
from functools import cache
from html import escape
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tomllib


PRODUCT_PACKAGES = {"kapellmeister", "km-host", "km-ipc"}
MUTANT_OUTCOMES = ("caught", "timeout", "missed", "unviable")
MATCHING = (
    "Git-detected file renames and unchanged lines are mapped across the measured commits. "
    "Branch outcomes match on the entire mapped span, columns and true/false arm. "
    "Mutants match on the mapped start line, column and exact cargo-mutants description. "
    "Behavior around a matched location can change. Edits and moves "
    "without a matching location are listed separately."
)


def git(*args):
    return subprocess.check_output(["git", *args])


class Tree:
    def __init__(self, head):
        if not re.fullmatch(r"[a-f0-9]{40}", head):
            raise ValueError("invalid measured commit")
        self.head = head
        self.blobs = {}
        for record in git("ls-tree", "-r", "-z", head).split(b"\0"):
            if record:
                info, path = record.split(b"\t", 1)
                self.blobs[os.fsdecode(path)] = info.split()[2].decode()

    @cache
    def relative(self, name):
        path = PurePosixPath(name)
        if path.is_absolute():
            # #91 saved absolute LLVM filenames. Match the longest tracked suffix,
            # e.g. crates/km-host/src/main.rs before the root binary's src/main.rs.
            for i in range(1, len(path.parts)):
                suffix = "/".join(path.parts[i:])
                if suffix in self.blobs:
                    return suffix
        elif str(path) in self.blobs:
            return str(path)
        raise ValueError(f"{name} has no tracked source in {self.head}")

    @cache
    def product_file(self, name):
        for parent in PurePosixPath(name).parents:
            blob = self.blobs.get(str(parent / "Cargo.toml"))
            if blob and (package := package_name(blob)):
                return package in PRODUCT_PACKAGES
        raise ValueError(f"{name} has no Cargo package in {self.head}")


@cache
def package_name(blob):
    return tomllib.loads(git("cat-file", "blob", blob).decode()).get("package", {}).get("name")


@dataclass(frozen=True, order=True)
class Site:
    file: str
    line: int
    column: int
    end_line: int
    end_column: int
    name: str

    def label(self):
        if self.name in ("true", "false"):
            return f"{self.file}:{self.line}:{self.column}-{self.end_line}:{self.end_column} {self.name}"
        return f"{self.file}:{self.line}:{self.column}: {self.name}"


class Changes:
    def __init__(self, before, after):
        self.before, self.after = before, after
        self.renames = {}
        records = iter(git("diff", "--diff-filter=R", "--find-renames", "--name-status", "-z",
                           before.head, after.head).split(b"\0"))
        for status in records:
            if status:
                old, new = os.fsdecode(next(records)), os.fsdecode(next(records))
                self.renames[old] = new

    @cache
    def hunks(self, old, new):
        if old == new:
            return []
        diff = git("diff", "--no-ext-diff", "--no-textconv", "--no-color", "-U0", old, new)
        return [(int(start), int(removed or b"1"), int(added or b"1"))
                for start, removed, added in re.findall(
                    rb"^@@ -(\d+)(?:,(\d+))? \+\d+(?:,(\d+))? @@", diff, re.M)]

    def map(self, site):
        target = self.renames.get(site.file, site.file)
        if target not in self.after.blobs:
            return None
        offset = 0
        for line, removed, added in self.hunks(self.before.blobs[site.file], self.after.blobs[target]):
            # A zero-length hunk inserts *after* line, including line zero.
            first = line if removed else line + 1
            if site.end_line < first:
                break
            if site.line >= first + removed:
                offset += added - removed
            else:
                return None
        return replace(site, file=target, line=site.line + offset, end_line=site.end_line + offset)


def branches(tree, coverage):
    result = {}
    for file in coverage["data"][0]["files"]:
        path = tree.relative(file["filename"])
        for sl, sc, el, ec, yes, no, *_ in file["branches"]:
            for arm, hits in (("true", yes), ("false", no)):
                key = Site(path, sl, sc, el, ec, arm)
                if key in result:
                    raise ValueError(f"duplicate branch {key.label()}")
                result[key] = "covered" if hits else "uncovered"
    return result


def mutants(tree, report):
    result = {}
    for name, observations in report["results"].items():
        match = re.fullmatch(r"(.+?):(\d+):(\d+): (.+)", name)
        if not match:
            raise ValueError(f"unknown cargo-mutants location: {name}")
        path, line, col, operation = match.groups()
        key = Site(tree.relative(path), int(line), int(col), int(line), int(col), operation)
        if key in result:
            raise ValueError(f"duplicate mutant {key.label()}")
        outcomes = set(observations.values())
        if not outcomes or outcomes.difference(MUTANT_OUTCOMES):
            raise ValueError(f"{name} has incomplete or unknown mutation outcomes")
        result[key] = next(k for k in MUTANT_OUTCOMES if k in outcomes)
    return result


def compare_sites(before, after, changes, success):
    lost, disappeared, new, newly_viable = [], [], [], []
    matched = set()
    for site, old in sorted(before.items()):
        target = changes.map(site)
        if target is None or target not in after:
            if old == success:
                disappeared.append(site.label())
            continue
        matched.add(target)
        current = after[target]
        if old == success and current != success:
            lost.append({"previous": site.label(), "current": target.label(), "outcome": current})
        elif old == "unviable" and current in ("missed", "timeout"):
            newly_viable.append({"current": target.label(), "outcome": current})
    for site in sorted(after.keys() - matched):
        if after[site] not in (success, "unviable"):
            new.append({"current": site.label(), "outcome": after[site]})
    section = {"lost": lost, "previously_successful_unmatched": disappeared,
               "new_or_changed_uncovered": new}
    if success == "caught":
        section["newly_viable_uncaught"] = newly_viable
    return section


def losses(metrics, previous_dir, coverage_path, current_dir):
    records = []
    for directory, coverage_file in ((previous_dir, previous_dir / "product-branches.json"),
                                     (current_dir, coverage_path)):
        baseline = json.loads((directory / "baseline.json").read_bytes())
        tree = Tree(baseline["head"])
        data = {}
        if "Product branches" in metrics:
            raw = json.loads(coverage_file.read_bytes())
            if raw["kapellmeister"]["head"] != tree.head:
                raise ValueError("branch artifact differs from its accepted measurement")
            data["Product branches"] = branches(tree, raw)
        if any(metric.endswith("mutations") for metric in metrics):
            raw = json.loads((directory / "mutations.json").read_bytes())
            if raw["head"] != tree.head:
                raise ValueError("mutation artifact differs from its accepted measurement")
            all_sites = mutants(tree, raw)
            if "Product mutations" in metrics:
                data["Product mutations"] = {k: v for k, v in all_sites.items() if tree.product_file(k.file)}
            if "Workspace mutations" in metrics:
                data["Workspace mutations"] = all_sites
        for metric, sites in data.items():
            success = "covered" if metric == "Product branches" else "caught"
            score = [sum(v == success for v in sites.values()), sum(v != "unviable" for v in sites.values())]
            if score != baseline["metrics"][metric]:
                raise ValueError(f"{metric} locations do not reconcile with {tree.head}")
        records.append((tree, data))
    (old, before), (new, after) = records
    changes = Changes(old, new)
    sections = {metric: compare_sites(before[metric], after[metric], changes,
                                      "covered" if metric == "Product branches" else "caught")
                for metric in metrics}
    return {"previous_head": old.head, "head": new.head, "matching": MATCHING, "metrics": sections}


def summary(report):
    lines = ["", "### Source changes behind the regression", "",
             "| Declining measure | Matched losses | Previously successful, now unmatched | New or changed, uncovered |",
             "| --- | ---: | ---: | ---: |"]
    examples = {}
    for metric, section in report["metrics"].items():
        lines.append(f"| {metric} | {len(section['lost'])} | "
                     f"{len(section['previously_successful_unmatched'])} | "
                     f"{len(section['new_or_changed_uncovered'])} |")
        for row in section["lost"]:
            examples[row["current"]] = row["outcome"]
    if examples:
        lines.append("")
        for site, outcome in list(examples.items())[:3]:
            lines.append(f"- <code>{escape(site)}</code> ({outcome})")
    lines.extend(["", "See `strength-losses.json` in the strength-baseline artifact for all locations "
                  "and the matching rules.", ""])
    return "\n".join(lines)


def main():
    metrics, previous, coverage, directory = sys.argv[1:]
    try:
        report = losses(json.loads(metrics), Path(previous), Path(coverage), Path(directory))
        message = summary(report)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        # Keep the numeric verdict visible even when the previous source or
        # measurement cannot be reconciled.
        report = {"error": str(error), "matching": MATCHING}
        message = "\nSource loss attribution is unavailable. " + escape(str(error)) + "\n"
    (Path(directory) / "strength-losses.json").write_text(json.dumps(report, indent=2) + "\n")
    print(message)
    if path := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as stream:
            stream.write(message)
    return int("error" in report)


if __name__ == "__main__":
    sys.exit(main())
