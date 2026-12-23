import tempfile
import unittest
from pathlib import Path

import weight_budget


class WeightBudgetTests(unittest.TestCase):
    def test_committed_budget_passes_observed_values_and_catches_50_mib_regression(self):
        budget = weight_budget.load_budget()
        normal = {
            "native_new_tab_mib": 12.6,
            "native_new_tab_processes": 1,
            "one_local_page_mib": 75.8,
            "two_pages_mib": 87.9,
            "three_pages_mib": 81.6,
            "three_pages_processes": 6,
            "cold_start_ms": 620,
        }
        lines, failures = weight_budget.evaluate(normal, budget)
        self.assertEqual(failures, [])
        joined = "\n".join(lines)
        self.assertIn("12.5 MiB -> 12.6 MiB", joined)
        self.assertIn("78.0 MiB -> 81.6 MiB", joined)
        self.assertIn("report-only", joined)
        self.assertIn("620 ms", joined)

        regressed = {**normal, "three_pages_mib": 128.0, "native_new_tab_processes": 2}
        lines, failures = weight_budget.evaluate(regressed, budget)
        self.assertEqual(len(failures), 2)
        self.assertIn("Native new tab processes", failures[0])
        self.assertIn("Three pages (two-view limit) RAM", failures[1])
        self.assertIn("[FAIL]", "\n".join(lines))

    def test_high_variance_metrics_report_without_failing(self):
        budget = weight_budget.load_budget()
        noisy = {
            "native_new_tab_mib": 12.5,
            "native_new_tab_processes": 1,
            "one_local_page_mib": 99.0,
            "two_pages_mib": 120.0,
            "three_pages_mib": 79.0,
            "three_pages_processes": 6,
            "cold_start_ms": 9500,
        }
        _, failures = weight_budget.evaluate(noisy, budget)
        self.assertEqual(failures, [])

    def test_check_writes_step_summary_and_honors_bypass(self):
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary.md"
            regressed = {"native_new_tab_mib": 65.0, "native_new_tab_processes": 1,
                         "three_pages_mib": 78.0, "three_pages_processes": 6}
            with self.assertRaises(AssertionError) as ctx:
                weight_budget.check(regressed, enforce=True, summary_path=summary)
            self.assertIn("65.0 MiB", str(ctx.exception))
            self.assertIn("TACHYON_NO_WEIGHT_GATE=1", str(ctx.exception))
            self.assertIn("12.5 MiB -> 65.0 MiB", summary.read_text(encoding="utf-8"))
            # Bypass reports the failure without aborting.
            held = weight_budget.check(regressed, enforce=False, summary_path=summary)
            self.assertEqual(len(held), 1)
            self.assertIn("gate disabled", summary.read_text(encoding="utf-8"))

    def test_missing_enforced_metric_is_not_a_pass(self):
        lines, failures = weight_budget.evaluate({})
        self.assertEqual(len(failures), 4)
        self.assertIn("Native new tab RAM was not measured", failures)
        self.assertIn("Cold start to MCP ready: no measurement", "\n".join(lines))


if __name__ == "__main__":
    unittest.main()
