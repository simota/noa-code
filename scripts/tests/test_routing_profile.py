import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "quality"))
from routing_profile import profile


def report(model):
    tool = dict(version="1.0", requested_model=model,
                argv=["noa-code", "--provider", "anthropic", "--model", model, "--effort", "medium"])
    return dict(schema_version=1, mode="live", tools={"noa-code": tool}, grade="exact",
                trials=3, timeout_s=120, cases={"repair": {"expected": "ok"}},
                runs=[dict(cli="noa-code", task="repair", attempt=i, elapsed_ms=i * 10,
                           status="pass" if i < 3 else "wrong_answer", estimated_usd=0.02)
                      for i in range(1, 4)])


class ProfileTests(unittest.TestCase):
    def test_matching_missing_conditions_are_not_evidence_of_a_match(self):
        for field, invalid in (("version", None), ("version", ""), ("timeout_s", 0),
                               ("timeout_s", True), ("grade", None)):
            with self.subTest(field=field, invalid=invalid):
                reports = [report("base"), report("candidate")]
                for item in reports:
                    target = item["tools"]["noa-code"] if field == "version" else item
                    target[field] = invalid
                with self.assertRaises(ValueError):
                    profile(reports, ["repair"], "standard")

    def test_optional_speed_premium(self):
        args = ([report("base"), report("candidate")], ["repair"], "standard")
        self.assertNotIn("speed_premium_pct", profile(*args))
        self.assertEqual(profile(*args, 25)["speed_premium_pct"], 25)
        for invalid in (-1, 101, 1.5, True):
            with self.assertRaises(ValueError):
                profile(*args, invalid)

    def test_includes_failed_attempt_cost_and_excludes_other_tools(self):
        base = report("base")
        base["runs"].append({"cli": "other"})
        result = profile([base, report("candidate")], ["repair"], "standard")
        self.assertEqual(result["models"]["base"], dict(passed=2, success_rate=2/3,
                                                        mean_ms=20, usd_per_success=0.03))

    def test_no_success_has_no_unit_price(self):
        candidate = report("candidate")
        for row in candidate["runs"]:
            row["status"] = "wrong_answer"
        result = profile([report("base"), candidate], ["repair"], "standard")
        self.assertIsNone(result["models"]["candidate"]["usd_per_success"])

    def test_requires_matched_complete_trials(self):
        for change in (lambda r: r.update(timeout_s=10),
                       lambda r: r["cases"].update(repair={}),
                       lambda r: r["runs"].pop(),
                       lambda r: r["runs"][1].update(attempt=1),
                       lambda r: r["runs"][1].update(estimated_usd=None),
                       lambda r: r["tools"]["noa-code"]["argv"].append("--bare"),
                       lambda r: r["tools"]["noa-code"]["argv"].pop()):
            candidate = report("candidate")
            change(candidate)
            with self.assertRaises((ValueError, IndexError)):
                profile([report("base"), candidate], ["repair"], "standard")


if __name__ == "__main__":
    unittest.main()
