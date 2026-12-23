import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "quality" / "compare_agents.py"
spec = importlib.util.spec_from_file_location("compare_agents", SCRIPT)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)
FAKE = r'''#!/usr/bin/env python3
import json
from pathlib import Path
import sys
if sys.argv[1] == "--version":
    print("fixture 1.2.3")
    sys.exit()
assert Path(".git").is_dir()
prompt = sys.argv[-1]
if "app.py" in prompt:
    assert "8137" in Path("config.py").read_text()
    answer = "8137"
elif "calc.py" in prompt:
    answer = "31"
else:
    answer = "return used < limit"
name = Path(sys.argv[0]).name
if name == "codex":
    print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":answer}}))
    print(json.dumps({"type":"turn.completed","usage":{"input_tokens":12,"output_tokens":5}}))
elif name == "claude":
    print(json.dumps({"result":answer, "usage":{"input_tokens":10,"cache_read_input_tokens":2}, "total_cost_usd":0.05}))
else:
    if "calc.py" in prompt:
        Path("changed").touch()
    if "quota.py" in prompt:
        print("malformed private output")
        sys.exit()
    print(json.dumps({"result":answer,"usage":{"input_tokens":12},"total_cost_usd":0}))
'''


class CompareAgents(unittest.TestCase):
    def test_timeout_and_unavailable_are_counted_without_inventing_costs(self):
        case = bench.CASES["lookup"]
        slow = bench.trial("fixture", [sys.executable, "-c", "import time; time.sleep(5)"], case, 0.1)
        missing = bench.trial("claude", ["/nonexistent/cli"], case, 1)
        self.assertEqual((slow["status"], missing["status"]), ("timeout", "unavailable"))
        summary = bench.aggregate([slow, missing])
        self.assertEqual(summary["success_rate"], 0)
        self.assertEqual(summary["estimated_usd"], {"observed_sum": None, "available": 0})

    def test_partial_turn_is_not_success_and_zero_cost_is_distinct_from_missing(self):
        with self.assertRaises(ValueError):
            bench.decode("codex", b'{"type":"thread.started"}')
        _, metrics = bench.decode("claude", b'{"result":"ok","total_cost_usd":0}')
        self.assertEqual(metrics["estimated_usd"], 0)
        self.assertIsNone(metrics["output_tokens"])

    def test_paired_trials_and_missing_metrics(self):
        with tempfile.TemporaryDirectory() as directory:
            cmd = [sys.executable, str(SCRIPT), "--live", "--trials", "2", "--noa-effort", "medium"]
            for name in ("noa", "claude", "codex"):
                binary = Path(directory) / name
                binary.write_text(FAKE)
                binary.chmod(0o700)
                cmd.extend([f"--{name}-bin", str(binary), f"--{name}-model", "fixture"])
            result = subprocess.run(cmd, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("private output", result.stdout)
        report = json.loads(result.stdout)
        self.assertEqual(len(report["runs"]), 18)
        self.assertEqual([row["cli"] for row in report["runs"][:9]],
                         ["noa-code", "claude", "codex", "claude", "codex", "noa-code",
                          "claude", "codex", "noa-code"])
        self.assertEqual([row["attempt"] for row in report["runs"][:9]],
                         [1, 1, 1, 2, 2, 2, 1, 1, 1])
        argv = report["tools"]["noa-code"]["argv"]
        self.assertEqual(argv[argv.index("--effort") + 1], "medium")
        self.assertEqual(report["tools"]["claude"]["version"], "1.2.3")
        summary = report["summary"]["lookup"]
        for metrics in summary.values():
            self.assertEqual(metrics["success_rate"], 1)
            self.assertEqual(metrics["input_tokens"]["observed_sum"], 24)
        self.assertEqual(summary["claude"]["estimated_usd"]["observed_sum"], 0.1)
        self.assertIsNone(summary["codex"]["estimated_usd"]["observed_sum"])
        self.assertEqual(summary["noa-code"]["estimated_usd"]["available"], 0)
        self.assertEqual(report["summary"]["trace"]["noa-code"]["passed"], 0)
        statuses = {row["status"] for row in report["runs"]}
        self.assertEqual(statuses, {"pass", "workspace_changed", "invalid_output"})


if __name__ == "__main__":
    unittest.main()
