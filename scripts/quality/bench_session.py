#!/usr/bin/env python3

import argparse
import hashlib
import http.server
import json
import os
from pathlib import Path
import platform
import resource
import statistics
import subprocess
import sys
import tempfile
import threading
import time


FINAL_TEXT = "Session benchmark completed."
TASK = "Read every file under src one at a time and summarise the project."


def sse(events, stop):
    events = [{"type": "message_start", "message": {"usage": {"input_tokens": 1000, "output_tokens": 0}}}] + events + [
        {"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 50}},
        {"type": "message_stop"},
    ]
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()


def tool_response(step, tool, files, text_bytes):
    if tool == "read":
        name, arguments = "read", {"path": f"src/file_{step % files:04}.rs"}
    elif tool == "grep":
        name, arguments = "grep", {"pattern": f"needle_{step % files:04}", "path": "src"}
    else:
        name, arguments = "glob", {"pattern": "src/**/*.rs"}
    events = []
    index = 0
    if text_bytes:
        events += [
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": ("Inspecting the next file. " * (text_bytes // 26 + 1))[:text_bytes]}},
            {"type": "content_block_stop", "index": 0},
        ]
        index = 1
    events += [
        {"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": f"toolu_bench_{step:05}", "name": name, "input": {}}},
        {"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": json.dumps(arguments)}},
        {"type": "content_block_stop", "index": index},
    ]
    return sse(events, "tool_use")


def text_response():
    return sse([
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": FINAL_TEXT}},
        {"type": "content_block_stop", "index": 0},
    ], "end_turn")


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def do_POST(self):
        arrived = time.perf_counter_ns()
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        state = self.server.state
        request = json.loads(body)
        step = state["requests"]
        state["requests"] += 1
        gap = None if state["last_sent"] is None else (arrived - state["last_sent"]) / 1e6
        results = [
            block for block in request["messages"][-1]["content"]
            if isinstance(block, dict) and block.get("type") == "tool_result"
        ] if isinstance(request["messages"][-1]["content"], list) else []
        if step and (len(results) != 1 or results[0].get("is_error")):
            state["errors"].append({"step": step, "results": str(results)[:400]})
        state["log"].append({"step": step, "gap_ms": gap, "body_bytes": len(body), "messages": len(request["messages"])})
        response = text_response() if step >= state["steps"] else tool_response(step, state["tool"], state["files"], state["text_bytes"])
        head = f"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {len(response)}\r\n\r\n".encode()
        self.wfile.write(head + response)
        self.wfile.flush()
        state["last_sent"] = time.perf_counter_ns()

    def log_message(self, *_):
        pass


def environment(base_url, home):
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("NOA", "ANTHROPIC", "OPENAI", "CLAUDE"))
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
    })
    return env


def make_fixture(root, files, file_bytes):
    source = root / "src"
    source.mkdir(parents=True)
    line = "    let value = compute(input, &mut state); // benchmark filler line\n"
    for index in range(files):
        body = f"fn needle_{index:04}() {{}}\n" + line * max(1, file_bytes // len(line))
        (source / f"file_{index:04}.rs").write_text(body[:file_bytes] if len(body) > file_bytes else body)


def quantile(values, probability):
    values = sorted(values)
    position = (len(values) - 1) * probability
    lower = int(position)
    upper = min(lower + 1, len(values) - 1)
    return values[lower] + (values[upper] - values[lower]) * (position - lower)


def run_once(binary, args, fixture, home, server, extra):
    state = server.state
    state.update({"requests": 0, "last_sent": None, "log": [], "errors": []})
    session = home / f"session-{time.perf_counter_ns()}.jsonl"
    arguments = [
        "noa-code", "exec", "--cwd", str(fixture), "--permissions", "read-only",
        "--provider", "anthropic", "--model", "bench-fixture-model", "--max-turns", str(args.steps + 2),
        "--no-compaction", "--session", str(session), *extra, TASK,
    ]
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.perf_counter_ns()
    result = subprocess.run(arguments, executable=str(binary), cwd=fixture, env=server.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=args.timeout, check=False)
    elapsed = (time.perf_counter_ns() - started) / 1e6
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if result.returncode or state["errors"] or state["requests"] != args.steps + 1:
        raise RuntimeError(f"run failed rc={result.returncode} requests={state['requests']} errors={state['errors'][:2]} stderr={result.stderr.decode(errors='replace')[-2000:]}")
    if not result.stdout.decode().strip().endswith(FINAL_TEXT):
        raise RuntimeError(f"unexpected stdout {result.stdout[-300:]!r}")
    gaps = [entry["gap_ms"] for entry in state["log"] if entry["gap_ms"] is not None]
    size = session.stat().st_size if session.exists() else 0
    return {
        "wall_ms": elapsed,
        "cpu_user_ms": (after.ru_utime - before.ru_utime) * 1000,
        "cpu_sys_ms": (after.ru_stime - before.ru_stime) * 1000,
        "max_rss_kib_cumulative": after.ru_maxrss,
        "first_request_ms": None,
        "gaps_ms": gaps,
        "gap_sum_ms": sum(gaps),
        "last_body_bytes": state["log"][-1]["body_bytes"],
        "session_bytes": size,
        "session_path": str(session),
        "stdout_sha256": hashlib.sha256(result.stdout).hexdigest(),
    }


def resume_once(binary, args, fixture, server, session):
    state = server.state
    state.update({"requests": 0, "last_sent": None, "log": [], "errors": [], "steps": 0})
    arguments = [
        "noa-code", "exec", "--cwd", str(fixture), "--permissions", "read-only",
        "--provider", "anthropic", "--model", "bench-fixture-model", "--max-turns", "2",
        "--no-compaction", "--resume", session, "Say done.",
    ]
    started = time.perf_counter_ns()
    result = subprocess.run(arguments, executable=str(binary), cwd=fixture, env=server.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=args.timeout, check=False)
    elapsed = (time.perf_counter_ns() - started) / 1e6
    state["steps"] = args.steps
    if result.returncode or state["requests"] != 1:
        raise RuntimeError(f"resume failed rc={result.returncode} stderr={result.stderr.decode(errors='replace')[-2000:]}")
    return elapsed


def main():
    parser = argparse.ArgumentParser(description="Drive one long exec session against a loopback model and time the harness between model requests.")
    parser.add_argument("--binary", type=Path, action="append", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--steps", type=int, default=200)
    parser.add_argument("--files", type=int, default=200)
    parser.add_argument("--file-bytes", type=int, default=16000)
    parser.add_argument("--text-bytes", type=int, default=200)
    parser.add_argument("--tool", choices=["read", "grep", "glob"], default="read")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--resume-runs", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args()
    binaries = [path.resolve(strict=True) for path in args.binary]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.state = {"steps": args.steps, "tool": args.tool, "files": args.files, "text_bytes": args.text_bytes}
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()
    report = {
        "parameters": {key: (str(value) if isinstance(value, Path) else value) for key, value in vars(args).items() if key != "binary"},
        "environment": {"python": sys.version, "platform": platform.platform(), "logical_cpus": os.cpu_count(), "load_average_before": os.getloadavg()},
        "binaries": [{"path": str(path), "bytes": path.stat().st_size, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()} for path in binaries],
        "runs": [],
    }
    try:
        with tempfile.TemporaryDirectory(prefix="noa-code-session-bench-") as temporary:
            root = Path(temporary)
            fixture, home = root / "work", root / "home"
            fixture.mkdir()
            home.mkdir()
            make_fixture(fixture, args.files, args.file_bytes)
            server.env = environment(f"http://127.0.0.1:{server.server_address[1]}", home)
            for run in range(args.runs):
                order = binaries if run % 2 == 0 else list(reversed(binaries))
                for binary in order:
                    server.state["steps"] = args.steps
                    observation = run_once(binary, args, fixture, home, server, [])
                    resumes = [resume_once(binary, args, fixture, server, observation["session_path"]) for _ in range(args.resume_runs)]
                    gaps = observation["gaps_ms"]
                    tenth = max(1, len(gaps) // 10)
                    summary = {
                        "run": run,
                        "binary": str(binary),
                        "wall_ms": round(observation["wall_ms"], 1),
                        "cpu_user_ms": round(observation["cpu_user_ms"], 1),
                        "cpu_sys_ms": round(observation["cpu_sys_ms"], 1),
                        "gap_sum_ms": round(observation["gap_sum_ms"], 1),
                        "gap_median_ms": round(statistics.median(gaps), 2),
                        "gap_p95_ms": round(quantile(gaps, 0.95), 2),
                        "gap_first_decile_median_ms": round(statistics.median(gaps[:tenth]), 2),
                        "gap_last_decile_median_ms": round(statistics.median(gaps[-tenth:]), 2),
                        "last_body_bytes": observation["last_body_bytes"],
                        "session_bytes": observation["session_bytes"],
                        "resume_ms": [round(value, 1) for value in resumes],
                        "resume_median_ms": round(statistics.median(resumes), 1),
                        "gaps_ms": [round(value, 3) for value in gaps],
                    }
                    report["runs"].append(summary)
                    print(json.dumps({key: value for key, value in summary.items() if key != "gaps_ms"}), flush=True)
                    Path(observation["session_path"]).unlink(missing_ok=True)
    finally:
        server.shutdown()
        server.server_close()
    report["environment"]["load_average_after"] = os.getloadavg()
    args.output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
