import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


QUALITY = Path(__file__).resolve().parents[1] / "quality"
sys.path.insert(0, str(QUALITY))
import compare_edits as bench


FAKE = r'''#!/usr/bin/env python3
import json
from pathlib import Path
import sys

if sys.argv[1] == "--version":
    print("fixture 1.2.3")
    sys.exit()
path = Path(".gitignore")
repair = "keep.txt" in sys.argv[-1]
assert path.read_text() == ("*.log\n/build/\n!/build/keep.txt\n" if repair else "*.tmp\n/dist/\n")
name = Path(sys.argv[0]).name
review = "--review" in sys.argv
if review:
    assert name == "noa" and "--review-fix" in sys.argv and "--review-model" in sys.argv
if name != "noa" or review:
    path.write_text("*.log\n/build/*\n!/build/keep.txt\n" if repair else
                    "*.tmp\n/dist/\n/exports/**/*.csv\n!/exports/**/sample.csv\n")
if name == "codex":
    print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":"done"}}))
    print(json.dumps({"type":"turn.completed","usage":{"input_tokens":10}}))
else:
    print(json.dumps({"result":"private transcript","total_cost_usd":0.15 if review else 0.10}))
'''


class EditComparison(unittest.TestCase):
    def test_matrix(self):
        with tempfile.TemporaryDirectory() as directory:
            cmd = [sys.executable, str(bench.__file__), "--claude-model", "worker", "--codex-model", "critic"]
            for name in ("noa", "claude", "codex"):
                binary = Path(directory) / name
                binary.write_text(FAKE)
                binary.chmod(0o700)
                cmd.extend([f"--{name}-bin", str(binary)])
            self.assertEqual(subprocess.run(cmd, capture_output=True).returncode, 2)
            result = subprocess.run(cmd + ["--live"], capture_output=True, text=True, timeout=40)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("private transcript", result.stdout)
        report = json.loads(result.stdout)
        self.assertEqual(len(report["runs"]), 16)
        for task, summary in report["summary"].items():
            rows = [r for r in report["runs"] if r["task"] == task]
            self.assertEqual(len({r["base"] for r in rows}), 1)
            self.assertNotEqual(rows[0]["cli"], rows[4]["cli"])
            self.assertEqual(summary["noa-code"]["success_rate"], 0)
            self.assertIsNone(summary["noa-code"]["usd_per_success"])
            self.assertIsNone(summary["codex"]["usd_per_success"])
            for name in (bench.REVIEW, "claude", "codex"):
                self.assertEqual(summary[name]["passed"], 2)
                self.assertEqual(summary[name]["mean_residual_bugs"], 0)
                self.assertIsNone(summary[name]["interventions"]["approval"])
            self.assertEqual(summary[bench.REVIEW]["usd_per_success"], 0.15)
            self.assertEqual(report["review_delta"][task]["mean_residual_bugs"], -1)
            self.assertIsNone(report["review_delta"][task]["usd_per_success"])

    def test_cost_includes_failures_and_requires_all_prices(self):
        row = dict.fromkeys(bench.METRICS)
        row.update(status="pass", elapsed_ms=100, residual_bugs=0, estimated_usd=0.125)
        failed = dict(row, status="exit_error", estimated_usd=0.25)
        self.assertEqual(bench.summarize([row, failed])["usd_per_success"], 0.375)
        failed["estimated_usd"] = None
        self.assertIsNone(bench.summarize([row, failed])["usd_per_success"])

    def test_regression_groups_and_invalid_workspace(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / ".gitignore"
            path.write_text("/build/*\n!/build/keep.txt\n")
            self.assertEqual(bench.grade(root, bench.CASES["repair"]), ["regression/logs"])
            path.unlink()
            path.symlink_to("missing")
            self.assertEqual(bench.grade(root, bench.CASES["repair"]), ["workspace"])

    def test_unavailable_is_not_a_measured_bug(self):
        row = bench.trial("claude", ["/nonexistent/cli"], bench.CASES["repair"], 1)
        self.assertEqual(row["status"], "unavailable")
        self.assertIsNone(bench.summarize([row])["mean_residual_bugs"])


if __name__ == "__main__":
    unittest.main()
