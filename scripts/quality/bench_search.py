#!/usr/bin/env python3

import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import tempfile
import threading
import time


FINAL_TEXT = "Search benchmark completed."


def sse(events, stop):
    events = [{"type": "message_start", "message": {"usage": {"input_tokens": 10, "output_tokens": 0}}}] + events + [
        {"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}},
        {"type": "message_stop"},
    ]
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()


def tool_response(name, arguments):
    return sse([
        {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_search_bench", "name": name, "input": {}}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": json.dumps(arguments)}},
        {"type": "content_block_stop", "index": 0},
    ], "tool_use")


TEXT_RESPONSE = sse([
    {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
    {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": FINAL_TEXT}},
    {"type": "content_block_stop", "index": 0},
], "end_turn")


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def do_POST(self):
        arrived = time.perf_counter_ns()
        request = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        state = self.server.state
        content = request["messages"][-1]["content"]
        results = [block for block in content if isinstance(block, dict) and block.get("type") == "tool_result"] if isinstance(content, list) else []
        if results:
            state["tool_ms"] = (arrived - state["sent"]) / 1e6
            state["result"] = results[0]
            response = TEXT_RESPONSE
        else:
            response = state["response"]
        head = f"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {len(response)}\r\n\r\n".encode()
        self.wfile.write(head + response)
        self.wfile.flush()
        state["sent"] = time.perf_counter_ns()

    def log_message(self, *_):
        pass


def environment(base_url, home, extra):
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("NOA", "ANTHROPIC", "OPENAI", "CLAUDE", "USE_BUILTIN"))
        and key.upper() not in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "TYPESAFE_API_KEY")
    }
    env.update({
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "ANTHROPIC_API_KEY": "synthetic-loopback-benchmark",
        "ANTHROPIC_BASE_URL": base_url,
        "NO_COLOR": "1",
        "TERM": "dumb",
        "LANG": "C.UTF-8",
        "NO_PROXY": "127.0.0.1,localhost",
        **extra,
    })
    return env


def result_text(result):
    content = result.get("content")
    if isinstance(content, list):
        return "".join(block.get("text", "") for block in content if isinstance(block, dict))
    return content or ""


def run_once(binary, cwd, server, env, timeout):
    state = server.state
    state.pop("tool_ms", None)
    state.pop("result", None)
    arguments = [
        "noa-code", "exec", "--cwd", str(cwd), "--permissions", "read-only",
        "--provider", "anthropic", "--model", "bench-fixture-model", "--max-turns", "3",
        "--no-compaction", "Search the repository.",
    ]
    started = time.perf_counter_ns()
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        process = subprocess.Popen(arguments, executable=str(binary), cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr)
        expired = threading.Event()

        def expire():
            expired.set()
            process.kill()

        timer = threading.Timer(timeout, expire)
        timer.start()
        try:
            _, status, usage = os.wait4(process.pid, 0)
        finally:
            timer.cancel()
            process.returncode = os.waitstatus_to_exitcode(status) if "status" in locals() else None
        if expired.is_set():
            raise RuntimeError(f"run exceeded {timeout}s and was killed")
        wall = (time.perf_counter_ns() - started) / 1e6
        stderr.seek(0)
        error = stderr.read()
    returncode = os.waitstatus_to_exitcode(status)
    if returncode or "result" not in state:
        raise RuntimeError(f"run failed rc={returncode} stderr={error.decode(errors='replace')[-2000:]}")
    text = result_text(state["result"])
    return {"tool_ms": state["tool_ms"], "wall_ms": wall, "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000, "max_rss_kib": usage.ru_maxrss, "is_error": bool(state["result"].get("is_error")), "sha256": hashlib.sha256(text.encode()).hexdigest(), "bytes": len(text), "preview": text[:200]}


def quantile(values, probability):
    values = sorted(values)
    position = (len(values) - 1) * probability
    lower = int(position)
    upper = min(lower + 1, len(values) - 1)
    return values[lower] + (values[upper] - values[lower]) * (position - lower)


def main():
    parser = argparse.ArgumentParser(description="Time one grep or glob tool call end to end through exec against a loopback model.")
    parser.add_argument("--binary", type=Path, action="append", required=True)
    parser.add_argument("--cwd", type=Path, required=True)
    parser.add_argument("--tool", choices=["grep", "glob"], required=True)
    parser.add_argument("--input", required=True, help="JSON tool input")
    parser.add_argument("--env", action="append", default=[], help="KEY=VALUE passed to the binary")
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--drop-caches", action="store_true", help="Drop the Linux page cache before every run (needs root)")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    binaries = [path.resolve(strict=True) for path in args.binary]
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.state = {"response": tool_response(args.tool, json.loads(args.input))}
    threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True).start()
    extra = dict(item.split("=", 1) for item in args.env)
    report = {"parameters": {"cwd": str(args.cwd), "tool": args.tool, "input": json.loads(args.input), "env": extra, "runs": args.runs, "warmups": args.warmups, "drop_caches": args.drop_caches},
              "environment": {"platform": platform.platform(), "logical_cpus": os.cpu_count(), "load_average_before": os.getloadavg()},
              "binaries": {}}
    with tempfile.TemporaryDirectory(prefix="noa-code-search-bench-") as home:
        env = environment(f"http://127.0.0.1:{server.server_address[1]}", Path(home), extra)
        samples = {str(binary): [] for binary in binaries}
        resources = {str(binary): [] for binary in binaries}
        outputs = {str(binary): set() for binary in binaries}
        for index in range(args.warmups + args.runs):
            order = binaries if index % 2 == 0 else list(reversed(binaries))
            for binary in order:
                if args.drop_caches:
                    os.sync()
                    Path("/proc/sys/vm/drop_caches").write_text("3\n")
                observation = run_once(binary, args.cwd.resolve(), server, env, args.timeout)
                outputs[str(binary)].add((observation["sha256"], observation["is_error"], observation["bytes"], observation["preview"]))
                if index >= args.warmups:
                    samples[str(binary)].append(observation["tool_ms"])
                    resources[str(binary)].append((observation["cpu_ms"], observation["max_rss_kib"]))
    server.shutdown()
    for binary in binaries:
        values = samples[str(binary)]
        summary = {"n": len(values), "median_ms": round(statistics.median(values), 1), "min_ms": round(min(values), 1), "max_ms": round(max(values), 1), "p90_ms": round(quantile(values, 0.9), 1), "samples_ms": [round(value, 1) for value in values], "process_cpu_median_ms": round(statistics.median(cpu for cpu, _ in resources[str(binary)]), 1), "max_rss_median_kib": statistics.median(rss for _, rss in resources[str(binary)]), "outputs": sorted(outputs[str(binary)])}
        report["binaries"][str(binary)] = summary
        print(json.dumps({"binary": str(binary), **{key: value for key, value in summary.items() if key != "samples_ms"}}), flush=True)
    if len(binaries) > 1:
        report["outputs_equal"] = len({frozenset(value) for value in outputs.values()}) == 1
        print(json.dumps({"outputs_equal": report["outputs_equal"]}))
    report["environment"]["load_average_after"] = os.getloadavg()
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
