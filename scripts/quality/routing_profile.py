import argparse
import json
import math
from pathlib import Path
import re

if __package__:
    from .compare_agents import CASES
else:
    from compare_agents import CASES


def profile(reports, tasks, level, speed_premium_pct=0):
    if type(speed_premium_pct) is not int or not 0 <= speed_premium_pct <= 100:
        raise ValueError("speed premium must be an integer from 0 to 100")
    models = {}
    reference = None
    for report in reports:
        tool = report["tools"]["noa-code"]
        version = tool["version"]
        grade = report["grade"]
        timeout_s = report["timeout_s"]
        if (not isinstance(version, str) or not version.strip()
                or not isinstance(grade, str) or not grade.strip()
                or type(timeout_s) is not int or timeout_s < 1):
            raise ValueError("need a known noa-code version, grading rule and positive timeout in seconds")
        model = tool["requested_model"]
        argv = list(tool["argv"])
        if any(argv.count(flag) != 1 for flag in ("--model", "--effort", "--provider")):
            raise ValueError("use --noa-effort and supply one model and provider per report")
        provider = argv[argv.index("--provider") + 1]
        effort = argv[argv.index("--effort") + 1]
        trials = report["trials"]
        if (report["schema_version"] != 1 or report["mode"] != "live"
                or provider not in ("anthropic", "openai") or effort not in ("low", "medium", "high")
                or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,159}", model)
                or argv[argv.index("--model") + 1] != model or model in models
                or type(trials) is not int or trials < 3):
            raise ValueError("need distinct models and at least three trials per task")
        argv[argv.index("--model") + 1] = None
        conditions = (argv[1:], trials, timeout_s, grade, version,
                      {task: report["cases"][task] for task in tasks})
        if reference is not None and conditions != reference:
            raise ValueError("benchmark conditions differ")
        reference = conditions
        rows = [r for r in report["runs"] if r["cli"] == "noa-code" and r["task"] in tasks]
        if (len(rows) != trials * len(tasks)
                or len({(r["task"], r["attempt"]) for r in rows}) != len(rows)
                or any(type(r["attempt"]) is not int or not 1 <= r["attempt"] <= trials for r in rows)):
            raise ValueError("missing or duplicate trials")
        for row in rows:
            for field in ("estimated_usd", "elapsed_ms"):
                value = row[field]
                if type(value) not in (int, float) or not math.isfinite(value) or value <= 0:
                    raise ValueError("complete positive costs and timings required")
        passed = sum(r["status"] == "pass" for r in rows)
        models[model] = dict(passed=passed, success_rate=passed / len(rows),
                             mean_ms=math.fsum(r["elapsed_ms"] for r in rows) / len(rows),
                             usd_per_success=math.fsum(r["estimated_usd"] for r in rows) / passed if passed else None)
    if len(models) < 2:
        raise ValueError("supply one report per model, including the baseline")
    result = dict(schema_version=1, provider=provider, effort=effort, level=level,
                  tasks=tasks, trials=trials, models=models)
    if speed_premium_pct:
        result["speed_premium_pct"] = speed_premium_pct
    return result


def main():
    parser = argparse.ArgumentParser(description="Compare matched noa-code trials for Jev routing.")
    parser.add_argument("--level", choices=["light", "standard", "heavy"], required=True)
    parser.add_argument("--speed-premium-pct", type=int, default=0,
                        help="allow 0-100%% higher cost per success for speed at equal success rate")
    parser.add_argument("--task", action="append", required=True, choices=list(CASES))
    parser.add_argument("reports", nargs="+", type=Path)
    args = parser.parse_args()
    try:
        reports = [json.loads(path.read_text(encoding="utf-8")) for path in args.reports]
        result = profile(reports, sorted(set(args.task)), args.level, args.speed_premium_pct)
        print(json.dumps(result, indent=2, allow_nan=False))
    except (OSError, ValueError, TypeError, IndexError, KeyError, OverflowError) as error:
        parser.error(f"invalid comparison reports ({error})")


if __name__ == "__main__":
    main()
