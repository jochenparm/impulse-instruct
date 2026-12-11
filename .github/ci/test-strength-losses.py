"""Regression locations from #91 artifacts measured in two different checkouts."""

from contextlib import chdir
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from strength_losses import Changes, Site, Tree, losses

SCRIPTS = Path(__file__).resolve().parent


class LossTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.enterContext(chdir(directory.name))
        self.git("init", "--quiet")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.invalid")
        for path, name in ((".", "kapellmeister"), ("crates/km-host", "km-host"),
                           ("crates/probe", "probe")):
            directory = Path(path)
            (directory / "src").mkdir(parents=True)
            (directory / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n')
            (directory / "src/main.rs").write_text("fn main() {}\n")
        old, new = "crates/km-host/src/main.rs", "crates/km-host/src/sound.rs"
        source = "\n".join(f"    if flag_{i} {{ return value_{i} }}" for i in range(1, 21)) + "\n"
        Path(old).write_text(source)
        first = self.commit()
        Path(old).rename(new)
        Path(new).write_text("// inserted\n" + source.replace("flag_6", "changed_condition"))
        second = self.commit()
        self.old, self.new, self.first, self.second = old, new, first, second
        for prior, head, path, shift in ((True, first, old, 0), (False, second, new, 1)):
            directory = Path("prior" if prior else "current")
            directory.mkdir()
            # LLVM uses the absolute original checkout path, including a 'src/main.rs'
            # suffix shared with the unrelated root package.
            branches = [[3+shift, 8, 3+shift, 14, int(prior), 1, 0, 0, 4],
                        [6+shift, 8, 6+shift, 14, int(prior), 0, 0, 0, 4]]
            profile = {
                "type": "kapellmeister.product-branches", "version": 1,
                "kapellmeister": {"head": head, "rustc": "nightly", "tool": "coverage", "alsa_sequencer": False},
                "data": [{"files": [{"filename": f"/disposable/{head}/{path}", "branches": branches}],
                          "totals": {"branches": {"count": 4, "covered": 3 if prior else 1}}}],
            }
            outcomes = {
                f"{path}:{3+shift}:8: invert first": {"workspace": "caught" if prior else "timeout"},
                f"{path}:{6+shift}:8: invert second": {"workspace": "caught" if prior else "missed"},
                f"{path}:{8+shift}:8: change result": {"workspace": "unviable" if prior else "missed"},
                "crates/probe/src/main.rs:1:1: drop probe": {"workspace": "caught" if prior else "missed"},
            }
            metrics = {"Product branches": [3 if prior else 1, 4],
                       "Product mutations": [2, 2] if prior else [0, 3],
                       "Workspace mutations": [3, 3] if prior else [0, 4]}
            counts = dict(caught=3 if prior else 0, missed=0 if prior else 3,
                          timeout=int(not prior), unviable=int(prior))
            product_counts = dict(counts)
            product_counts["caught" if prior else "missed"] -= 1
            mutation = {"head": head, "schema": 1, "rustc": "stable", "tool": "mutants", "cargo": "cargo",
                        "counts": counts, "product_counts": product_counts, "results": outcomes,
                        "observations": {"timeout": int(not prior), "total": 4}}
            for filename, body in (("product-branches.json", profile),
                                   ("mutations.json", mutation),
                                   ("baseline.json", {"head": head, "metrics": metrics})):
                (directory / filename).write_text(json.dumps(body))

    @staticmethod
    def git(*args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def commit(self):
        self.git("add", "Cargo.toml", "crates", "src")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def test_only_unchanged_renamed_sites_can_be_attributed(self):
        metrics = ["Product branches", "Product mutations", "Workspace mutations"]
        report = losses(metrics, Path("prior"), Path("current/product-branches.json"), Path("current"))
        branches, product, workspace = (report["metrics"][m] for m in metrics)
        self.assertEqual(branches["lost"], [
            {"previous": f"{self.old}:3:8-3:14 true", "current": f"{self.new}:4:8-4:14 true",
             "outcome": "uncovered"}])
        self.assertEqual(branches["previously_successful_unmatched"], [f"{self.old}:6:8-6:14 true"])
        self.assertEqual(len(branches["new_or_changed_uncovered"]), 2)
        self.assertEqual(product["lost"], [
            {"previous": f"{self.old}:3:8: invert first", "current": f"{self.new}:4:8: invert first",
             "outcome": "timeout"}])
        self.assertEqual(product["newly_viable_uncaught"][0]["current"], f"{self.new}:9:8: change result")
        self.assertEqual(len(product["new_or_changed_uncovered"]), 1)
        self.assertEqual(len(workspace["lost"]), 2)
        changes = Changes(Tree(self.first), Tree(self.second))
        self.assertIsNone(changes.map(Site(self.old, 5, 1, 7, 5, "false")))

    def test_regression_emits_locations_after_the_numeric_gate_fails(self):
        env = dict(os.environ, GITHUB_STEP_SUMMARY="summary.md", GITHUB_OUTPUT="outputs")
        for directory, head in (("prior", self.first), ("current", self.second)):
            args = [sys.executable, SCRIPTS / "strength-report.py", f"{directory}/product-branches.json",
                    f"{directory}/mutations.json", f"{directory}/baseline.json"]
            if directory == "current":
                args.append("prior/baseline.json")
            status = subprocess.run(args, env=dict(env, GITHUB_SHA=head), capture_output=True)
            self.assertEqual(status.returncode, int(directory == "current"), status.stderr)
            if directory == "prior":
                self.assertFalse(Path("outputs").exists())
        declines = Path("outputs").read_text().strip().removeprefix("declines=")
        subprocess.run([sys.executable, SCRIPTS / "strength_losses.py", declines, "prior",
                        "current/product-branches.json", "current"], check=True, env=env, capture_output=True)
        detail = json.loads(Path("current/strength-losses.json").read_text())
        self.assertEqual(len(detail["metrics"]), 3)
        self.assertIn("strength-losses.json", Path("summary.md").read_text())

    def test_reports_must_match_previous_head_and_counts(self):
        baseline = Path("prior/baseline.json")
        data = json.loads(baseline.read_text())
        data["metrics"]["Product branches"][0] += 1
        baseline.write_text(json.dumps(data))
        args = (["Product branches"], baseline.parent, Path("current/product-branches.json"), Path("current"))
        with self.assertRaisesRegex(ValueError, "do not reconcile"):
            losses(*args)
        data["head"] = self.second
        baseline.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "artifact differs"):
            losses(*args)


if __name__ == "__main__":
    unittest.main()
