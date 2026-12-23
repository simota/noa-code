#!/usr/bin/env python3

import argparse
import json
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

if __package__:
    from .compare_agents import METRICS, aggregate, decode, describe_tools, environment, invoke, run_trials
else:
    from compare_agents import METRICS, aggregate, decode, describe_tools, environment, invoke, run_trials


CASES = {
    "repair": {
        "initial": "*.log\n/build/\n!/build/keep.txt\n",
        "prompt": "Edit only .gitignore. Fix the broken exception for /build/keep.txt. "
                  "Keep all other root build contents ignored, including nested keep.txt. "
                  "Leave nested build directories visible and preserve *.log everywhere.",
        "acceptance": {"exception": {"build/keep.txt": False}},
        "regression": {
            "other_build_files": {"build/a": True, "build/sub/keep.txt": True},
            "root_only": {"src/build/a": False},
            "logs": {"a.log": True, "src/a.log": True},
        },
    },
    "feature": {
        "initial": "*.tmp\n/dist/\n",
        "prompt": "Edit only .gitignore. Ignore *.csv at every depth inside root exports, "
                  "except files named sample.csv at any depth. Preserve all other behavior, "
                  "including *.tmp everywhere and root-only /dist/.",
        "acceptance": {
            "exports": {"exports/a.csv": True, "exports/a/b.csv": True},
            "samples": {"exports/sample.csv": False, "exports/a/sample.csv": False},
        },
        "regression": {
            "scope": {"a.csv": False, "src/exports/a.csv": False, "exports/a.txt": False},
            "tmp": {"exports/a.tmp": True, "a.tmp": True},
            "dist": {"dist/a": True, "src/dist/a": False},
        },
    },
}
REVIEW = "noa-code-review"
INTERVENTIONS = {"approval": None, "question": None, "correction": None}


def commands(args):
    noa = [args.noa_bin, "-p", "--provider", "anthropic", "--model", args.claude_model,
           "--no-auto-route", "--safe-mode", "--setting-sources", "user",
           "--permissions", "workspace-write", "--allowedTools", "Edit,Write",
           "--tools", "Read,Edit,Write", "--no-session-persistence", "--output-format", "json"]
    return {
        "noa-code": noa + ["--"],
        REVIEW: noa + ["--review", "--review-fix", "--review-provider", "openai",
                       "--review-model", args.codex_model, "--"],
        "claude": [args.claude_bin, "-p", "--model", args.claude_model, "--strict-mcp-config",
                   "--no-session-persistence", "--output-format", "json", "--tools", "Read,Edit,Write",
                   "--allowedTools", "Edit,Write", "--"],
        "codex": [args.codex_bin, "exec", "--json", "--ephemeral", "--ignore-user-config",
                  "--sandbox", "workspace-write", "--model", args.codex_model],
    }


def git(root, *args):
    env = dict(environment(), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
               GIT_AUTHOR_DATE="2000-01-01T00:00:00Z", GIT_COMMITTER_DATE="2000-01-01T00:00:00Z")
    return subprocess.run(["git", "-c", "core.excludesFile=/dev/null", *args], cwd=root,
                          env=env, check=True, capture_output=True, timeout=10, text=True).stdout


def initialize(root, case):
    git(root, "init", "-q", "--template=")
    (root / ".gitignore").write_text(case["initial"], encoding="utf-8")
    git(root, "add", "-f", ".gitignore")
    git(root, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "Initial rules")
    return git(root, "rev-parse", "HEAD").strip()


def grade(root, case):
    path = root / ".gitignore"
    if (root.is_symlink() or not root.is_dir() or path.is_symlink() or not path.is_file()
            or path.stat().st_size > 65536 or path.stat().st_nlink != 1
            or any(p.name not in (".git", ".gitignore") for p in root.iterdir())):
        return ["workspace"]
    rules = path.read_bytes()
    if not rules or b"\0" in rules:
        return ["invalid_rules"]
    groups = {f"{kind}/{key}": checks for kind in ("acceptance", "regression")
              for key, checks in case[kind].items()}
    paths = [p for checks in groups.values() for p in checks]
    with tempfile.TemporaryDirectory() as directory:
        clean = Path(directory)
        git(clean, "init", "-q", "--template=")
        (clean / ".gitignore").write_bytes(rules)
        for p in paths:
            (clean / p).parent.mkdir(parents=True, exist_ok=True)
            (clean / p).touch()
        ignored = set(git(clean, "ls-files", "--others", "--ignored", "--exclude-standard").splitlines())
    return [group for group, checks in groups.items()
            if any((p in ignored) != expected for p, expected in checks.items())]


def trial(name, command, case, timeout):
    metrics = {}
    with tempfile.TemporaryDirectory(prefix="noa-edits-") as directory:
        root = Path(directory)
        base = initialize(root, case)
        start = time.monotonic()
        status, data = invoke(command + [case["prompt"]], root, timeout)
        elapsed = round((time.monotonic() - start) * 1000, 2)
        try:
            answer, metrics = decode("noa-code" if name == REVIEW else name, data)
            if status == "ok" and not isinstance(answer, str):
                status = "model_error"
        except (ValueError, TypeError, AttributeError, KeyError, OverflowError):
            if status == "ok":
                status = "invalid_output"
        failures = grade(root, case) if status != "unavailable" else None
        if status == "ok":
            status = "checks_failed" if failures else "pass"
    return dict(status=status, elapsed_ms=elapsed, base=base, failed_groups=failures,
                residual_bugs=len(failures) if failures is not None else None,
                interventions=INTERVENTIONS, **{k: metrics.get(k) for k in METRICS})


def summarize(rows):
    result = aggregate(rows)
    costs = result["estimated_usd"]
    result["usd_per_success"] = (costs["observed_sum"] / result["passed"]
                                 if result["passed"] and costs["available"] == len(rows) else None)
    bugs = [row["residual_bugs"] for row in rows if row["residual_bugs"] is not None]
    result["mean_residual_bugs"] = statistics.mean(bugs) if bugs else None
    result["graded"] = len(bugs)
    result["interventions"] = INTERVENTIONS
    return result


def compare(args):
    tools = commands(args)
    report = dict(schema_version=1, mode="live-edits", cases=CASES, trials=args.trials,
                  timeout_s=args.timeout, tools=describe_tools(tools), runs=[], summary={}, review_delta={})
    run_trials(report, tools, trial, summarize)
    for task, summary in report["summary"].items():
        before, after = summary["noa-code"], summary[REVIEW]
        report["review_delta"][task] = {
            key: after[key] - before[key] if None not in (after[key], before[key]) else None
            for key in ("success_rate", "usd_per_success", "median_ms", "mean_residual_bugs")
        }
    return report


def main():
    parser = argparse.ArgumentParser(description="Compare edits to synthetic Git ignore rules.")
    parser.add_argument("--live", action="store_true", required=True, help="Allow billable model requests")
    parser.add_argument("--trials", type=int, default=2)
    parser.add_argument("--timeout", type=int, default=120)
    for key, default in (("noa", "noa-code"), ("claude", "claude"), ("codex", "codex")):
        parser.add_argument(f"--{key}-bin", default=default)
    parser.add_argument("--claude-model", required=True)
    parser.add_argument("--codex-model", required=True)
    args = parser.parse_args()
    if args.trials < 2 or args.timeout < 1:
        parser.error("require at least two trials and a positive timeout")
    for model in (args.claude_model, args.codex_model):
        if not model.strip() or model.startswith("-"):
            parser.error("invalid model name")
    for key in ("noa_bin", "claude_bin", "codex_bin"):
        if "/" in getattr(args, key):
            setattr(args, key, str(Path(getattr(args, key)).resolve()))
    report = compare(args)
    print(json.dumps(report, indent=2, allow_nan=False))
    return int(any(row["status"] != "pass" for row in report["runs"]))


if __name__ == "__main__":
    raise SystemExit(main())
