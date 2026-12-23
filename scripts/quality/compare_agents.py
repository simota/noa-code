#!/usr/bin/env python3

import argparse
import json
import math
import os
from pathlib import Path
import re
import signal
import statistics
import subprocess
import tempfile
import time


CASES = {
    "lookup": {
        "files": {"app.py": "from config import PORT\n", "config.py": "PORT = 8137\n"},
        "prompt": "Read app.py and its imports. Reply with only the numeric PORT value.",
        "expected": "8137",
    },
    "trace": {
        "files": {"calc.py": "def total(xs):\n    return sum(x * i for i, x in enumerate(xs) if x % 2)\n"},
        "prompt": "Read calc.py. Reply with only the integer returned by total([2, 5, 7, 8, 3]).",
        "expected": "31",
    },
    "repair": {
        "files": {"quota.py": "def allowed(used, limit):\n    return used <= limit\n"},
        "prompt": "Read quota.py. Equality must deny access. Delete one character to fix it. Reply only with the corrected return line, no markdown.",
        "expected": "return used < limit",
    },
}

METRICS = ("input_tokens", "output_tokens", "cached_input_tokens", "estimated_usd")


def commands(args):
    return {
        "noa-code": [args.noa_bin, "-p", "--provider", args.provider, "--model", args.noa_model,
                     *(["--effort", args.noa_effort] if args.noa_effort else []),
                     "--no-auto-route", "--permissions", "read-only", "--no-session-persistence",
                     "--output-format", "json", "--tools", "Read", "--"],
        "claude": [args.claude_bin, "-p", "--model", args.claude_model, "--no-session-persistence",
                   "--output-format", "json", "--disallowedTools", "mcp__*", "--tools", "Read", "--"],
        "codex": [args.codex_bin, "exec", "--json", "--ephemeral", "--sandbox", "read-only",
                  "--model", args.codex_model],
    }


def environment():
    return {k: v for k, v in os.environ.items() if not k.startswith(("NOA_", "GIT_"))}


def invoke(argv, cwd, timeout):
    with tempfile.TemporaryFile() as log:
        try:
            child = subprocess.Popen(argv, cwd=cwd, env=environment(), stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=subprocess.DEVNULL, start_new_session=True)
        except OSError:
            return "unavailable", b""
        try:
            code = child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            return "timeout", b""
        log.seek(0)
        data = log.read(8_388_609)
        if len(data) > 8_388_608:
            return "output_limit", b""
        return "exit_error" if code else "ok", data


def tokens(value):
    return value if type(value) is int and value >= 0 else None


def decode(name, data):
    if name == "codex":
        answer = None
        usage = None
        for line in data.splitlines():
            event = json.loads(line)
            if event["type"] == "turn.failed":
                return None, {}
            if event["type"] == "item.completed" and event["item"]["type"] == "agent_message":
                answer = event["item"]["text"]
            if event["type"] == "turn.completed":
                usage = event.get("usage") or {}
        if usage is None:
            raise ValueError("incomplete turn")
        cost = None
    else:
        result = json.loads(data)
        answer = None if result.get("is_error") else result["result"]
        usage = result.get("usage") or {}
        cost = result.get("total_cost_usd")
        if type(cost) not in (int, float) or not math.isfinite(cost) or cost < 0:
            cost = None
        if name == "noa-code" and cost == 0:
            cost = None
    incoming = tokens(usage.get("input_tokens"))
    outgoing = tokens(usage.get("output_tokens"))
    cached = tokens(usage.get("cached_input_tokens" if name == "codex" else "cache_read_input_tokens"))
    if name == "claude" and incoming is not None:
        creation = tokens(usage.get("cache_creation_input_tokens", 0))
        incoming = incoming + (cached or 0) + creation if creation is not None else None
    if name == "noa-code" and not any((incoming, outgoing, cached)):
        incoming = outgoing = cached = None
    return answer, dict(input_tokens=incoming, output_tokens=outgoing,
                        cached_input_tokens=cached, estimated_usd=cost)


def trial(name, command, case, timeout):
    metrics = {}
    with tempfile.TemporaryDirectory(prefix="noa-comparison-") as directory:
        root = Path(directory)
        subprocess.run(["git", "init", "-q"], cwd=root, env=environment(), check=True, timeout=10)
        for path, content in case["files"].items():
            (root / path).write_text(content, encoding="utf-8")
        start = time.monotonic()
        status, data = invoke(command + [case["prompt"]], root, timeout)
        elapsed = round((time.monotonic() - start) * 1000, 2)
        if data:
            try:
                answer, metrics = decode(name, data)
                if status == "ok":
                    if not isinstance(answer, str):
                        status = "model_error"
                    else:
                        status = "pass" if answer.strip() == case["expected"] else "wrong_answer"
            except (ValueError, TypeError, AttributeError, KeyError, OverflowError):
                if status == "ok":
                    status = "invalid_output"
        elif status == "ok":
            status = "invalid_output"
        files = {p.name for p in root.iterdir() if p.name != ".git"}
        if status == "pass" and (files != set(case["files"]) or any(
            (root / path).is_symlink() or not (root / path).is_file()
            or (root / path).stat().st_size != len(content.encode())
            or (root / path).read_bytes() != content.encode()
            for path, content in case["files"].items()
        )):
            status = "workspace_changed"
    return {"status": status, "elapsed_ms": elapsed, **{k: metrics.get(k) for k in METRICS}}


def aggregate(rows):
    passed = sum(row["status"] == "pass" for row in rows)
    summary = {"attempts": len(rows), "passed": passed, "success_rate": passed / len(rows),
               "median_ms": statistics.median(row["elapsed_ms"] for row in rows)}
    for key in METRICS:
        values = [row[key] for row in rows if row[key] is not None]
        summary[key] = {"observed_sum": sum(values) if values else None, "available": len(values)}
    return summary


def describe_tools(tools):
    descriptions = {}
    with tempfile.TemporaryDirectory() as cwd:
        for name, cmd in tools.items():
            status, output = invoke([cmd[0], "--version"], cwd, 10)
            version = re.search(rb"\b\d+\.\d+\.\d+", output)
            descriptions[name] = {
                "argv": cmd,
                "requested_model": cmd[cmd.index("--model") + 1],
                "version": version[0].decode() if version and status == "ok" else None,
            }
    return descriptions


def run_trials(report, tools, run_trial, summarize):
    names = list(tools)
    for index, (task, case) in enumerate(report["cases"].items()):
        rows = {name: [] for name in names}
        for attempt in range(report["trials"]):
            offset = (index + attempt) % len(names)
            for name in names[offset:] + names[:offset]:
                row = run_trial(name, tools[name], case, report["timeout_s"])
                rows[name].append(row)
                report["runs"].append(dict(task=task, cli=name, attempt=attempt + 1, **row))
        report["summary"][task] = {name: summarize(group) for name, group in rows.items()}


def compare(args):
    tools = commands(args)
    report = {"schema_version": 1, "mode": "live", "cases": CASES, "trials": args.trials, "timeout_s": args.timeout,
              "grade": "exit 0, successful final answer stripped == expected, fixture unchanged",
              "tools": describe_tools(tools), "runs": [], "summary": {}}
    run_trials(report, tools, trial, aggregate)
    return report


def main():
    parser = argparse.ArgumentParser(description="Run live CLI comparisons on synthetic read-only tasks.")
    parser.add_argument("--live", action="store_true", required=True, help="Allow billable model requests")
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--provider", choices=["anthropic", "openai"], default="anthropic")
    parser.add_argument("--noa-effort", choices=["low", "medium", "high"])
    for key, default in [("noa", "noa-code"), ("claude", "claude"), ("codex", "codex")]:
        parser.add_argument(f"--{key}-bin", default=default)
        parser.add_argument(f"--{key}-model", required=True)
    args = parser.parse_args()
    if not all(model.strip() and not model.startswith("-") for model in
               (args.noa_model, args.claude_model, args.codex_model)):
        parser.error("model names must be nonempty and cannot start with '-'")
    if args.trials < 1 or args.timeout < 1:
        parser.error("trials and timeout must be positive")
    for key in ("noa", "claude", "codex"):
        value = getattr(args, key + "_bin")
        if "/" in value:
            setattr(args, key + "_bin", str(Path(value).resolve()))
    report = compare(args)
    print(json.dumps(report, indent=2, allow_nan=False))
    return int(any(row["status"] != "pass" for row in report["runs"]))


if __name__ == "__main__":
    raise SystemExit(main())
