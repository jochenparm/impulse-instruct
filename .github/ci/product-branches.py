"""Count true and false outcomes at source decisions present in production."""

import json
import sys
from pathlib import Path


def source_site(filename, row):
    # Rust's branch map names an ordinary source range with no macro expansion.
    # New LLVM region layouts need explicit handling before comparing a baseline.
    if len(row) != 9 or row[6:] != [0, 0, 4]:
        raise ValueError(f"unsupported LLVM branch row in {filename}: {row}")
    return tuple(row[:4])


def summary(count, covered):
    return {
        "count": count,
        "covered": covered,
        "notcovered": count - covered,
        "percent": 100 * covered / count if count else 0,
    }


def product_branches(production, observed):
    files = []
    count = covered = 0
    by_name = {f["filename"]: f for f in observed["data"][0]["files"]}
    for product in production["data"][0]["files"]:
        filename = product["filename"]
        allowed = {source_site(filename, row) for row in product["branches"]}
        hits = {}
        for row in by_name[filename]["branches"]:
            site = source_site(filename, row)
            if site in allowed:
                # The same expression can appear in both host feature builds
                # and in separate libtest instantiations with different symbols.
                hit = hits.setdefault(site, [0, 0])
                hit[0] |= int(row[4] > 0)
                hit[1] |= int(row[5] > 0)
        if missing := allowed - hits.keys():
            raise ValueError(f"combined map lacks production sites in {filename}: {sorted(missing)}")
        branches = [[*site, *hits[site], 0, 0, 4] for site in sorted(hits)]
        file_count = 2 * len(branches)
        reached = sum(sum(outcomes) for outcomes in hits.values())
        count += file_count
        covered += reached
        files.append({
            "filename": filename,
            "branches": branches,
            "summary": {"branches": summary(file_count, reached)},
        })
    if not count:
        raise ValueError("the production coverage map has no branches")
    return {"files": files, "totals": {"branches": summary(count, covered)}}


if __name__ == "__main__":
    product, observed, head, rustc, tool, alsa = sys.argv[1:]
    result = product_branches(
        json.loads(Path(product).read_bytes()), json.loads(Path(observed).read_bytes())
    )
    report = {
        "type": "kapellmeister.product-branches",
        "version": 1,
        "data": [result],
        "kapellmeister": {
            "head": head, "rustc": rustc, "tool": tool, "alsa_sequencer": json.loads(alsa)
        },
    }
    json.dump(report, sys.stdout, separators=(",", ":"), allow_nan=False)
    print()
