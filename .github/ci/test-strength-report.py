"""Exercise the exact-ratio gate with artificial measurements."""

import copy
import runpy
import unittest
from pathlib import Path

report = runpy.run_path(str(Path(__file__).with_name("strength-report.py")))


class StrengthTest(unittest.TestCase):
    def setUp(self):
        head = "a" * 40
        profile = dict(
            head=head, rustc="nightly", tool="coverage", alsa_sequencer=False
        )
        data = dict(
            files=[{"filename": "src/main.rs"}],
            totals={"branches": {"covered": 2, "count": 3}},
        )
        self.coverage = dict(
            type="kapellmeister.product-branches",
            version=1,
            kapellmeister=profile,
            data=[data],
        )
        counts = dict(caught=3, missed=1, timeout=1, unviable=1)
        self.mutations = dict(
            head=head,
            schema=1,
            counts=counts,
            product_counts=counts,
            observations={"timeout": 1, "total": 6},
            rustc="stable",
            tool="mutants",
            cargo="cargo",
        )
        self.baseline = report["measure"](self.coverage, self.mutations, head)

    def test_initial_and_equal_baselines_pass(self):
        self.assertEqual(self.baseline["metrics"]["Product mutations"], [3, 5])
        for previous in (None, self.baseline):
            self.assertFalse(report["compare"](self.baseline, previous)[1])

    def test_each_regression_is_detected_before_rounding(self):
        for name in self.baseline["metrics"]:
            with self.subTest(name=name):
                current, previous = (copy.deepcopy(self.baseline) for _ in range(2))
                current["metrics"][name] = [499999, 1000000]
                previous["metrics"][name] = [1, 2]
                self.assertEqual(report["compare"](current, previous)[1], [name])

    def test_increasing_timeout_rate_is_visible(self):
        previous = copy.deepcopy(self.baseline)
        previous["timeouts"] = [0, 6]
        message, regression = report["compare"](self.baseline, previous)
        self.assertIn("Increased", message)
        self.assertFalse(regression)

    def test_invalid_or_incomparable_measurements_fail(self):
        for pair in ([False, 1], [0, 0], [2, 1], [-1, 1]):
            current = copy.deepcopy(self.baseline)
            current["metrics"]["Product branches"] = pair
            with self.assertRaises(ValueError):
                report["compare"](current, self.baseline)
        previous = copy.deepcopy(self.baseline)
        previous["profile"]["alsa_sequencer"] = True
        with self.assertRaises(ValueError):
            report["compare"](self.baseline, previous)
        self.assertIn("settings changed", report["compare"](previous, self.baseline)[0])
        with self.assertRaises(ValueError):
            report["measure"](self.coverage, self.mutations, "b" * 40)


if __name__ == "__main__":
    unittest.main()
