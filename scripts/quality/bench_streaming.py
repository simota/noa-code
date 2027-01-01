#!/usr/bin/env python3

import argparse
import fcntl
import hashlib
import http.server
import json
import os
from pathlib import Path
import platform
import pty
import re
import select
import signal
import statistics
import struct
import subprocess
import tempfile
import termios
import threading
import time

TASK = "Describe the release in detail."
DONE = "Streaming benchmark completed."
MARKERS = "αβγδεζηθικλμ"


def reply_text(lines, linked):
    section = [
        "## Section {n}",
        "",
        "Paragraph {n} explains **one change** in `module_{n}` and why the earlier behaviour was not enough for it.",
        "- item {n} keeps the order of events and mentions `value_{n}` so that wrapping has to style several spans",
        "- item {n} is the second entry of this list, with enough words to need more than one row in a terminal",
        "",
        "| name | meaning |",
        "|---|---|",
        "| `row_{n}` | the first value of the table, which wraps inside its own column on narrow terminals |",
        "| `other_{n}` | the second value of the table |",
        "",
        "```rust",
        "fn section_{n}(input: &str) -> usize {{ input.len() + {n} }}",
        "```",
        "",
    ]
    body = ["This continues team/app#42." if linked else "This continues the earlier work."]
    while len(body) < lines - 1:
        body.append(section[(len(body) - 1) % len(section)].format(n=len(body) // len(section)))
    return "\n".join([*body, DONE])


def event(data):
    return f"event: {data['type']}\ndata: {json.dumps(data)}\n\n".encode()


def text_events(pieces):
    yield event({"type": "message_start", "message": {"usage": {"input_tokens": 1000, "output_tokens": 0}}})
    yield event({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})
    for piece in pieces:
        yield event({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": piece}})
    yield event({"type": "content_block_stop", "index": 0})
    yield event({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 50}})
    yield event({"type": "message_stop"})


class Model(http.server.BaseHTTPRequestHandler):
    disable_nagle_algorithm = True

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        state = self.server.state
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        request = json.loads(body)
        if "tools" not in request or not request["tools"]:
            self.wfile.write(b"".join(text_events(["Benchmark"])))
            return
        text = state["text"]
        pieces = [text[start:start + state["delta"]] for start in range(0, len(text), state["delta"])]
        state["started"].set()
        due = time.perf_counter()
        for index, chunk in enumerate(text_events(pieces)):
            self.wfile.write(chunk)
            state["sent"] = index / len(pieces)
            due += state["interval"]
            time.sleep(max(0, due - time.perf_counter()))
        state["finished_at"] = time.perf_counter()

    def log_message(self, *_):
        pass


def cpu_ms(pid):
    total = 0
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            total += int((task / "schedstat").read_text().split()[0])
        except FileNotFoundError:
            pass
    return total / 1e6


class Terminal:
    def __init__(self, binary, root, env, columns, rows):
        self.pid, self.master = pty.fork()
        if self.pid == 0:
            time.sleep(0.1)
            os.chdir(root)
            os.execve(binary, ["noa-code", "repl", "--permissions", "read-only", "--model", "bench-fixture-model", "--no-compaction"], env)
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        self.output = bytearray()

    def read(self, timeout):
        if select.select([self.master], [], [], timeout)[0]:
            self.output += os.read(self.master, 1 << 20)

    def wait(self, expected, offset=0, timeout=300):
        end = time.perf_counter() + timeout
        expected = expected.encode()
        while expected not in self.output[offset:]:
            self.read(0.05)
            if time.perf_counter() > end:
                raise RuntimeError(f"no {expected!r}; tail={bytes(self.output[-800:])!r}")

    def send(self, data):
        offset = len(self.output)
        os.write(self.master, data)
        return offset

    def close(self):
        try:
            os.kill(self.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.waitpid(self.pid, 0)
        os.close(self.master)


def committed_text(output):
    text = re.sub(rb"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", b"", output)
    return re.sub(rb"\x1b(\[[0-9;?]*[ -/]*[@-~]|[78DM=>])", b"", text)


def run_once(binary, args, state, base_url):
    with tempfile.TemporaryDirectory(prefix="noa-code-streaming-") as temporary:
        home = Path(temporary)
        root = home / "project"
        root.mkdir()
        subprocess.run(["git", "init", "-q", str(root)], check=True)
        subprocess.run(["git", "-C", str(root), "remote", "add", "origin", "https://github.com/team/app.git"], check=True)
        env = {
            "HOME": str(home),
            "PATH": os.environ["PATH"],
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "FORCE_HYPERLINK": "1",
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_STATE_HOME": str(home / ".local/state"),
            "CLAUDE_CONFIG_DIR": str(home / ".claude"),
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "CLAUDE_CODE_DISABLE_TERMINAL_TITLE": "1",
            "ANTHROPIC_API_KEY": "synthetic-loopback-benchmark",
            "ANTHROPIC_BASE_URL": base_url,
            "NO_PROXY": "127.0.0.1,localhost",
        }
        state.update({"started": threading.Event(), "sent": 0.0, "finished_at": None})
        terminal = Terminal(str(binary), root, env, args.columns, args.rows)
        try:
            terminal.wait("Trust this workspace", timeout=20)
            offset = terminal.send(b"\x1b[B\r")
            terminal.wait("Enter send", offset, timeout=20)
            offset = terminal.send(TASK.encode() + b"\r")
            while not state["started"].is_set():
                terminal.read(0.01)
            before = cpu_ms(terminal.pid)
            started = time.perf_counter()
            echoes = []
            marks = iter(MARKERS)
            threshold = 0.8
            while state["finished_at"] is None:
                terminal.read(0.01)
                if state["sent"] >= threshold and threshold < 0.99:
                    threshold += 0.02
                    mark = next(marks)
                    typed = time.perf_counter()
                    at = terminal.send(mark.encode())
                    terminal.wait(mark, at)
                    echoes.append((time.perf_counter() - typed) * 1000)
            terminal.wait("Complete", offset)
            settled = time.perf_counter()
            used = cpu_ms(terminal.pid) - before
            output = bytes(terminal.output[offset:])
            links = output.count(b"https://github.com/team/app/issues/42")
            if DONE.encode() not in committed_text(output):
                raise RuntimeError("the reply was not shown")
            return {
                "cpu_ms": round(used, 2),
                "stream_ms": round((state["finished_at"] - started) * 1000, 1),
                "lag_after_last_byte_ms": round((settled - state["finished_at"]) * 1000, 1),
                "echo_median_ms": round(statistics.median(echoes), 2),
                "echo_max_ms": round(max(echoes), 2),
                "echoes": len(echoes),
                "issue_links": links,
                "output_bytes": len(output),
            }
        finally:
            terminal.close()


def main():
    parser = argparse.ArgumentParser(description="Stream one reply into the inline REPL from a loopback model and measure the CPU time and key echo while it is on screen.")
    parser.add_argument("--binary", type=Path, action="append", required=True)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--lines", type=int, default=990)
    parser.add_argument("--delta", type=int, default=20)
    parser.add_argument("--interval-ms", type=float, default=5)
    parser.add_argument("--columns", type=int, default=100)
    parser.add_argument("--rows", type=int, default=40)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--unlinked", action="store_true")
    args = parser.parse_args()
    binaries = [path.resolve(strict=True) for path in args.binary]
    text = reply_text(args.lines, not args.unlinked)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.state = {"text": text, "delta": args.delta, "interval": args.interval_ms / 1000}
    threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True).start()
    report = {
        "parameters": {key: value for key, value in vars(args).items() if key not in ("binary", "output")},
        "reply": {"characters": len(text), "lines": text.count("\n") + 1, "sha256": hashlib.sha256(text.encode()).hexdigest()},
        "environment": {"platform": platform.platform(), "python": platform.python_version(), "logical_cpus": os.cpu_count(), "load_average_before": os.getloadavg()},
        "binaries": [{"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()} for path in binaries],
        "runs": [],
    }
    for run in range(args.runs):
        for binary in binaries if run % 2 == 0 else list(reversed(binaries)):
            result = {"run": run, "binary": str(binary), **run_once(binary, args, server.state, f"http://127.0.0.1:{server.server_address[1]}")}
            report["runs"].append(result)
            print(json.dumps(result), flush=True)
    server.shutdown()
    for binary in binaries:
        rows = [row for row in report["runs"] if row["binary"] == str(binary)]
        report.setdefault("summary", []).append({
            "binary": str(binary),
            **{key: {"median": statistics.median(values), "min": min(values), "max": max(values)}
               for key in ("cpu_ms", "lag_after_last_byte_ms", "echo_median_ms", "echo_max_ms")
               for values in [[row[key] for row in rows]]},
        })
    print(json.dumps(report["summary"], indent=2))
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
