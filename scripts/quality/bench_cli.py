#!/usr/bin/env python3

import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import platform
import random
import statistics
import subprocess
import sys
import tempfile
import threading
import time


EXPECTED_GREP = "keep.txt:2:needle benchmark\n"
FINAL_TEXT = "Benchmark fixture completed."
TASK = "Search keep.txt for needle and report the matching line."


def sse(events, stop):
    events += [
        {"type": "message_delta", "delta": {"stop_reason": stop}},
        {"type": "message_stop"},
    ]
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()


def grep_response():
    return sse([
        {"type": "message_start", "message": {"usage": {}}},
        {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "bench-grep", "name": "grep", "input": {}}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": json.dumps({"pattern": "needle", "path": "keep.txt"})}},
        {"type": "content_block_stop", "index": 0},
    ], "tool_use")


def text_response():
    return sse([
        {"type": "message_start", "message": {"usage": {}}},
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": FINAL_TEXT}},
        {"type": "content_block_stop", "index": 0},
    ], "end_turn")


GREP_RESPONSE = grep_response()
TEXT_RESPONSE = text_response()


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        self.server.request_count += 1
        content = request["messages"][-1]["content"]
        results = [block for block in content if isinstance(block, dict) and block.get("type") == "tool_result"]
        if results:
            self.server.tool_results.extend(results)
            response = TEXT_RESPONSE
        else:
            response = GREP_RESPONSE
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(response)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(response)

    def log_message(self, *_):
        pass


def environment(base_url):
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("NOA", "ANTHROPIC", "OPENAI"))
        and key.upper() not in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY")
    }
    env.update({
        "ANTHROPIC_API_KEY": "synthetic-loopback-benchmark",
        "ANTHROPIC_BASE_URL": base_url,
        "NO_COLOR": "1",
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "NO_PROXY": "127.0.0.1,localhost",
    })
    return env


def quantile(values, probability):
    values = sorted(values)
    position = (len(values) - 1) * probability
    lower = int(position)
    upper = min(lower + 1, len(values) - 1)
    return values[lower] + (values[upper] - values[lower]) * (position - lower)


def describe(values):
    q25, q75 = quantile(values, 0.25), quantile(values, 0.75)
    return {
        "n": len(values),
        "min_ms": min(values),
        "p05_ms": quantile(values, 0.05),
        "q25_ms": q25,
        "median_ms": statistics.median(values),
        "q75_ms": q75,
        "iqr_ms": q75 - q25,
        "p95_ms": quantile(values, 0.95),
        "max_ms": max(values),
    }


def paired_summary(samples):
    before = [pair["before_ms"] for pair in samples]
    after = [pair["after_ms"] for pair in samples]
    delta = [pair["after_ms"] - pair["before_ms"] for pair in samples]
    generator = random.Random(20261201)
    medians = [statistics.median(generator.choices(delta, k=len(delta))) for _ in range(5000)]
    return {
        "before": describe(before),
        "after": describe(after),
        "paired_delta_after_minus_before": describe(delta),
        "median_difference_ms": statistics.median(after) - statistics.median(before),
        "median_change_percent": (statistics.median(after) / statistics.median(before) - 1) * 100,
        "after_slower_pairs": sum(value > 0 for value in delta),
        "after_faster_pairs": sum(value < 0 for value in delta),
        "equal_pairs": sum(value == 0 for value in delta),
        "paired_median_delta_bootstrap_95ci_ms": [quantile(medians, 0.025), quantile(medians, 0.975)],
    }


def measure(binary, scenario, fixture, env, server):
    requests_before = server.request_count
    results_before = len(server.tool_results)
    arguments = ["noa-code", "--help"] if scenario == "help" else [
        "noa-code", "exec", "--cwd", str(fixture), "--permissions", "read-only",
        "--provider", "anthropic", "--model", "sqi-fixture-model", "--max-turns", "2",
        "--no-compaction", TASK,
    ]
    started = time.perf_counter_ns()
    result = subprocess.run(arguments, executable=str(binary), cwd=fixture, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15, check=False)
    elapsed_ms = (time.perf_counter_ns() - started) / 1_000_000
    if result.returncode:
        raise RuntimeError(f"{scenario} returned {result.returncode}: {result.stderr.decode(errors='replace')}")
    request_count = server.request_count - requests_before
    tool_results = server.tool_results[results_before:]
    if scenario == "help":
        if b"Usage: noa-code" not in result.stdout or request_count != 0:
            raise RuntimeError("Unexpected --help contract")
    else:
        if request_count != 2 or len(tool_results) != 1:
            raise RuntimeError(f"Expected two model requests and one grep result, got {request_count} and {len(tool_results)}")
        output = tool_results[0]
        if output.get("is_error") is not False or output.get("content") != EXPECTED_GREP:
            raise RuntimeError(f"Unexpected grep contract: {output!r}")
        if result.stdout.decode() != FINAL_TEXT + "\n":
            raise RuntimeError(f"Unexpected final text: {result.stdout!r}")
    return {
        "elapsed_ms": elapsed_ms,
        "stdout_sha256": hashlib.sha256(result.stdout).hexdigest(),
        "stderr_sha256": hashlib.sha256(result.stderr).hexdigest(),
        "mock_requests": request_count,
    }


def benchmark(before, after, fixture, env, server, warmups, pairs):
    report = {}
    for scenario in ["help", "grep_roundtrip"]:
        warmup_samples = []
        for index in range(warmups):
            for name, binary in [("before", before), ("after", after)]:
                warmup_samples.append({"iteration": index, "binary": name, **measure(binary, scenario, fixture, env, server)})
        samples = []
        contracts = {"before": set(), "after": set()}
        stderr_contracts = {"before": set(), "after": set()}
        for index in range(pairs):
            order = ["before", "after"] if index % 2 == 0 else ["after", "before"]
            row = {"pair": index, "order": order}
            for name in order:
                observation = measure(before if name == "before" else after, scenario, fixture, env, server)
                row[f"{name}_ms"] = observation["elapsed_ms"]
                contracts[name].add(observation["stdout_sha256"])
                stderr_contracts[name].add(observation["stderr_sha256"])
            samples.append(row)
        if contracts["before"] != contracts["after"] or stderr_contracts["before"] != stderr_contracts["after"]:
            raise RuntimeError(f"{scenario} output differs between binaries")
        report[scenario] = {
            "warmup_observations_excluded": warmup_samples,
            "samples": samples,
            "statistics": paired_summary(samples),
            "stdout_hashes_equal": True,
            "stderr_hashes_equal": True,
            "stdout_sha256": sorted(contracts["before"]),
            "stderr_sha256": sorted(stderr_contracts["before"]),
        }
        print(json.dumps({"scenario": scenario, **report[scenario]["statistics"]}), flush=True)
    return report


def binary_metadata(path):
    return {"path": str(path), "bytes": path.stat().st_size, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--warmups", type=int, default=5)
    parser.add_argument("--pairs", type=int, default=60)
    args = parser.parse_args()
    if args.warmups < 1 or args.pairs < 2:
        parser.error("warmups must be positive and pairs must be at least two")
    before, after = args.before.resolve(strict=True), args.after.resolve(strict=True)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = {
        "method": {
            "timer": "time.perf_counter_ns; subprocess launch through exit and capture; milliseconds",
            "warmups_per_binary_per_scenario": args.warmups,
            "measured_pairs_per_scenario": args.pairs,
            "order": "Paired alternating AB/BA; all warmups excluded; no samples discarded",
            "percentile_method": "Linear interpolation at (n-1)*p",
            "bootstrap": "Paired median difference, 5000 resamples, seed 20261201; descriptive approximate 95% interval, not a production guarantee",
            "scope": "Warm local release CLI startup and synthetic loopback grep roundtrip; no live API, real users, P99, CPU or memory measurements",
        },
        "environment": {"python": sys.version, "platform": platform.platform(), "logical_cpus": os.cpu_count(), "clock_resolution_seconds": time.get_clock_info("perf_counter").resolution, "load_average_before": os.getloadavg()},
        "binaries": {"before": binary_metadata(before), "after": binary_metadata(after)},
    }
    server = http.server.HTTPServer(("127.0.0.1", 0), Model)
    server.request_count = 0
    server.tool_results = []
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()
    env = environment(f"http://127.0.0.1:{server.server_address[1]}")
    try:
        with tempfile.TemporaryDirectory(prefix="noa-code-bench-", dir=args.output.parent) as temporary:
            fixture = Path(temporary).resolve()
            (fixture / "keep.txt").write_text("header\nneedle benchmark\n日本語\ntrailer\n")
            report["scenarios"] = benchmark(before, after, fixture, env, server, args.warmups, args.pairs)
        report["mock_requests"] = server.request_count
        report["environment"]["load_average_after"] = os.getloadavg()
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=1)
    args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
