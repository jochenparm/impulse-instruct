"""Pack Cargo's test executables for the other runners in this workflow."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile

ROOT = Path.cwd()
CI = Path("target/ci")
DEBUG = Path("target/debug")


def compile_tests(selection):
    # Cargo knows which binaries are libtests, including newly added targets.
    result = subprocess.run(
        [
            "cargo",
            "test",
            *selection,
            "--no-run",
            "--message-format=json-render-diagnostics",
        ],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    )
    tests = []
    for line in result.stdout.splitlines():
        item = json.loads(line)
        if (
            item["reason"] != "compiler-artifact"
            or not item["profile"]["test"]
            or not item["executable"]
        ):
            continue
        tests.append(
            {
                "name": item["target"]["name"],
                "binary": str(Path(item["executable"]).relative_to(ROOT)),
                "directory": str(Path(item["manifest_path"]).parent.relative_to(ROOT)),
            }
        )
    if not tests:
        raise RuntimeError(f"Cargo reported no tests for {selection}")
    return tests


def pack(name, files):
    # Artifact transport strips Unix modes. Tar also lets us ship the fixture
    # next to the test executable, where the helper tests and the window load it.
    with tarfile.open(CI / f"{name}.tar", "w") as archive:
        for path in sorted(set(map(Path, files))):
            archive.add(path, recursive=False)


def build():
    CI.mkdir(parents=True, exist_ok=True)
    workspace = CI / "workspace-path"
    # CARGO_BIN_EXE and CARGO_MANIFEST_DIR are absolute.
    workspace.write_text(str(ROOT) + "\n")
    host = DEBUG / "km-host"
    plugin = DEBUG / "deps/libkm_test_plugin.so"
    app = DEBUG / "kapellmeister"
    subprocess.run(["cargo", "build", "-p", "km-host"], check=True)
    for name, selection in [
        ("workspace", ["--workspace"]),
        ("lv2", ["-p", "km-host", "--features", "lv2"]),
    ]:
        tests = compile_tests(selection)
        manifest = CI / f"{name}.json"
        manifest.write_text(json.dumps(tests))
        files = [test["binary"] for test in tests]
        pack(name, [workspace, manifest, host, app, plugin, *files])
        if name == "workspace":
            [acceptance] = [
                test["binary"]
                for test in tests
                if test["name"] == "acceptance" and test["directory"] == "."
            ]
    # The acceptance suite uses the LV2-capable helper left by the second build.
    locator = CI / "acceptance-path"
    locator.write_text(acceptance + "\n")
    pack("acceptance", [workspace, locator, host, plugin, app, acceptance])


def run_units():
    if sys.argv[2] == "workspace" and (
        os.environ.get("KM_XVFB") != "1" or not os.environ.get("DISPLAY")
    ):
        raise RuntimeError("Run the workspace suite with scripts/with-xvfb.sh")
    if (CI / "workspace-path").read_text().strip() != str(ROOT):
        raise RuntimeError(
            "Run these executables at the same workspace path as the build"
        )
    (ROOT / "target/tmp").mkdir(exist_ok=True)
    os.environ["LD_LIBRARY_PATH"] = os.pathsep.join(
        filter(None, [str(ROOT / DEBUG / "deps"), os.environ.get("LD_LIBRARY_PATH")])
    )
    for test in json.loads((CI / f"{sys.argv[2]}.json").read_text()):
        subprocess.run(
            [ROOT / test["binary"]], cwd=ROOT / test["directory"], check=True
        )


if __name__ == "__main__":
    if sys.argv[1:] == ["build"]:
        build()
    elif sys.argv[1:] in (["run", "workspace"], ["run", "lv2"]):
        run_units()
    else:
        sys.exit("usage: test-bundles.py build | run {workspace,lv2}")
