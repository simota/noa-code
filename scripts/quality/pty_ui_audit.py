#!/usr/bin/env python3

import argparse
import codecs
import errno
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import socketserver
import struct
import termios
import threading
import time
import unicodedata


SKILL_BODY = "---\nname: check\ndescription: Check the fixed UI fixture\n---\nUse the synthetic fixture only.\n"
SKILL_TASK = "日本語のスキル回復確認"
EDIT_TASK = "日本語\nsecond!"
HISTORY_TASK = "未送信の下書き"


def answer(number, stop="end_turn", usage=None):
    events = [
        {"type": "message_start", "message": {"usage": usage or {}}},
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": f"Fixture response {number}."}},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": stop}},
        {"type": "message_stop"},
    ]
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()


class Model(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        payload = json.loads(self.rfile.read(length))
        self.server.requests.append(payload)
        body = self.server.reply(len(self.server.requests))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        if isinstance(body, bytes):
            self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            if isinstance(body, bytes):
                self.wfile.write(body)
            else:
                for chunk in body:
                    self.wfile.write(chunk)
                    self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def log_message(self, *_):
        pass


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    reply = staticmethod(answer)


class Screen:

    def __init__(self, columns, rows):
        self.columns = columns
        self.rows = rows
        self.cells = [[" "] * columns for _ in range(rows)]
        self.x = self.y = 0
        self.saved_cursor = (0, 0)
        self.pending = ""
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")

    def newline(self):
        self.y += 1
        if self.y >= self.rows:
            self.cells.pop(0)
            self.cells.append([" "] * self.columns)
            self.y = self.rows - 1

    def resize(self, columns, rows):
        self.cells = [(row + [" "] * columns)[:columns] for row in self.cells[:rows]]
        self.cells.extend([[" "] * columns for _ in range(rows - len(self.cells))])
        self.columns, self.rows = columns, rows
        self.x, self.y = min(self.x, columns - 1), min(self.y, rows - 1)

    def feed(self, data):
        text = self.pending + self.decoder.decode(data)
        self.pending = ""
        index = 0
        while index < len(text):
            char = text[index]
            if char == "\x1b":
                if index + 1 >= len(text):
                    self.pending = text[index:]
                    break
                if text[index + 1] == "[":
                    match = re.match(r"\x1b\[([0-?]*)([ -/]*)([@-~])", text[index:])
                    if not match:
                        self.pending = text[index:]
                        break
                    params = match[1]
                    command = match[3]
                    value = int(params or "1") if params.isdigit() or not params else 1
                    if command == "A":
                        self.y = max(0, self.y - value)
                    elif command == "B":
                        self.y = min(self.rows - 1, self.y + value)
                    elif command == "C":
                        self.x = min(self.columns - 1, self.x + value)
                    elif command == "D":
                        self.x = max(0, self.x - value)
                    elif command == "G":
                        self.x = max(0, min(self.columns - 1, value - 1))
                    elif command in ("H", "f"):
                        coordinates = [int(v or "1") for v in params.split(";")]
                        self.y = min(self.rows - 1, max(0, coordinates[0] - 1))
                        self.x = min(self.columns - 1, max(0, (coordinates[1] if len(coordinates) > 1 else 1) - 1))
                    elif command == "J":
                        if params in ("", "0"):
                            for col in range(min(self.x, self.columns), self.columns):
                                self.cells[self.y][col] = " "
                            for row in range(self.y + 1, self.rows):
                                self.cells[row] = [" "] * self.columns
                        elif params in ("2", "3"):
                            self.cells = [[" "] * self.columns for _ in range(self.rows)]
                    elif command == "K":
                        start = 0 if params in ("1", "2") else min(self.x, self.columns)
                        end = min(self.x + 1, self.columns) if params == "1" else self.columns
                        for col in range(start, end):
                            self.cells[self.y][col] = " "
                    index += len(match[0])
                    continue
                if text[index + 1] == "]":
                    end = text.find("\x07", index)
                    if end < 0:
                        self.pending = text[index:]
                        break
                    index = end + 1
                    continue
                if text[index + 1] == "D":
                    self.newline()
                elif text[index + 1] == "7":
                    self.saved_cursor = (self.x, self.y)
                elif text[index + 1] == "8":
                    self.x, self.y = self.saved_cursor
                    self.x = min(self.x, self.columns - 1)
                    self.y = min(self.y, self.rows - 1)
                index += 2
                continue
            if char == "\r":
                self.x = 0
            elif char == "\n":
                self.newline()
            elif char == "\b":
                self.x = max(0, self.x - 1)
            elif char == "\t":
                self.x = min(self.columns, (self.x // 8 + 1) * 8)
            elif not unicodedata.category(char).startswith("C"):
                width = 0 if unicodedata.combining(char) else (2 if unicodedata.east_asian_width(char) in ("W", "F") else 1)
                if width == 0:
                    if self.x:
                        self.cells[self.y][min(self.x - 1, self.columns - 1)] += char
                else:
                    if self.x + width > self.columns:
                        self.x = 0
                        self.newline()
                    self.cells[self.y][self.x] = char
                    if width == 2 and self.x + 1 < self.columns:
                        self.cells[self.y][self.x + 1] = ""
                    self.x += width
            index += 1

    def snapshot(self):
        return {"lines": ["".join(row).rstrip() for row in self.cells], "cursor": {"row": self.y, "column": self.x}}


class Terminal:
    def __init__(self, binary, fixture, columns, rows, no_color, base_url, repl_args=(), jev=False, permissions="read-only"):
        env = {key: value for key, value in os.environ.items() if not key.startswith(("NOA", "ANTHROPIC", "OPENAI", "TYPESAFE")) and key != "NO_COLOR" and key.upper() not in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY")}
        env.update({"TERM": "xterm-256color", "LANG": "C.UTF-8", "ANTHROPIC_API_KEY": "synthetic-local-fixture", "ANTHROPIC_BASE_URL": base_url, "NO_PROXY": "127.0.0.1,localhost"})
        if jev:
            env.update({"TYPESAFE_API_KEY": "synthetic-jev-fixture", "TYPESAFE_BASE_URL": base_url})
        model_args = ["--auto-route"] if jev else ["--model", "sqi-fixture-model"]
        if no_color:
            env["NO_COLOR"] = "1"
        ready_read, ready_write = os.pipe()
        self.pid, self.master = pty.fork()
        if self.pid == 0:
            os.close(ready_write)
            os.read(ready_read, 1)
            os.close(ready_read)
            os.execve(str(binary), [str(binary), "repl", "--cwd", str(fixture), "--permissions", permissions, *model_args, "--no-compaction", "--max-turns", "2", *repl_args], env)
        os.close(ready_read)
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        os.write(ready_write, b"1")
        os.close(ready_write)
        self.output = bytearray()
        self.screen = Screen(columns, rows)
        self.frames = []
        self.actions = []
        self.started = time.monotonic()
        self.closed = False

    def drain(self, timeout=0.08):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            readable, _, _ = select.select([self.master], [], [], max(0, end - time.monotonic()))
            if not readable:
                break
            try:
                data = os.read(self.master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    self.closed = True
                    break
                raise
            if not data:
                self.closed = True
                break
            self.output.extend(data)
            self.screen.feed(data)

    def wait(self, expected, offset=0, timeout=5):
        expected = expected.encode() if isinstance(expected, str) else expected
        end = time.monotonic() + timeout
        while expected not in self.output[offset:]:
            self.drain(0.05)
            if self.closed or time.monotonic() > end:
                raise RuntimeError(f"Timed out waiting for {expected!r}; tail={bytes(self.output[-500:])!r}")
        self.drain(0.03)

    def send(self, data, name):
        offset = len(self.output)
        os.write(self.master, data)
        self.actions.append({"name": name, "time_seconds": round(time.monotonic() - self.started, 6), "bytes_hex": data.hex(), "output_offset": offset})
        return offset

    def resize(self, columns, rows):
        self.drain()
        self.screen.resize(columns, rows)
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

    def command(self, text, expected):
        offset = self.send(text.encode() + b"\r", text)
        self.wait(expected, offset)
        self.wait(b"\x1b[?2004h", offset)
        self.snapshot(text)

    def snapshot(self, name):
        frame = {"name": name, "time_seconds": round(time.monotonic() - self.started, 6), "output_offset": len(self.output), **self.screen.snapshot()}
        self.frames.append(frame)
        return frame

    def finish(self):
        self.send(b"/exit\r", "/exit")
        end = time.monotonic() + 5
        while time.monotonic() < end:
            self.drain(0.05)
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                os.close(self.master)
                return os.waitstatus_to_exitcode(status)
        os.kill(self.pid, signal.SIGKILL)
        _, status = os.waitpid(self.pid, 0)
        os.close(self.master)
        raise RuntimeError(f"Child did not exit: {status}")


def fixture_setup(root):
    root.mkdir(parents=True, exist_ok=True)
    skill = root / "skills" / "check" / "SKILL.md"
    skill.parent.mkdir(parents=True, exist_ok=True)
    skill.write_text(SKILL_BODY)
    config = {"version": 1, "cwd": str(root), "provider": "anthropic", "model": "sqi-fixture-model", "effort": "high", "permissions": "read-only", "compaction": False, "system": "Synthetic UI fixture."}
    for name in ["a.jsonl", "b.jsonl", "insecure.jsonl"]:
        path = root / name
        path.write_text(json.dumps(config) + "\n")
        path.chmod(0o644 if name.startswith("insecure") else 0o600)
    invalid = root / "invalid.jsonl"
    invalid.write_text("invalid\n")
    invalid.chmod(0o600)
    return skill


def latest_task(request):
    messages = request["messages"]
    blocks = messages[-1]["content"]
    if isinstance(blocks, str):
        return blocks
    return "\n".join(block["text"] for block in blocks if block.get("type") == "text")


def run_case(binary, fixture, output, columns, rows, no_color):
    name = f"{columns}x{rows}-{'no-color' if no_color else 'color'}"
    destination = output / name
    destination.mkdir(parents=True, exist_ok=True)
    skill = fixture_setup(fixture)
    server = Server(("127.0.0.1", 0), Model)
    server.requests = []
    base_url = f"http://127.0.0.1:{server.server_address[1]}"
    terminal = Terminal(binary, fixture, columns, rows, no_color, base_url)
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()
    checks = {}
    try:
        terminal.wait(b"\x1b[?2004h")
        initial = terminal.snapshot("startup")
        startup = "\n".join(initial["lines"])
        checks["startup_banner_visible"] = "noa-code" in startup
        checks["help_hint_visible"] = "/help" in startup
        terminal.command("/help", "/help  Show shortcuts")
        checks["help_command"] = True
        terminal.command("/status", "read-only")
        checks["status_command"] = True
        terminal.command("/skills", "Check the fixed UI fixture")
        checks["skills_command"] = True
        offset = len(terminal.output)
        terminal.command("/sessions", "a.jsonl")
        listed = bytes(terminal.output[offset:]).decode(errors="replace")
        checks["private_valid_sessions_only"] = "a.jsonl" in listed and "b.jsonl" in listed and "insecure.jsonl" not in listed and "invalid.jsonl" not in listed
        terminal.command("/resume 0", "Choose a session number")
        checks["invalid_session_number_recovers"] = True
        terminal.command("/resume missing.jsonl", "Cannot open session")
        checks["missing_session_recovers"] = True
        terminal.command("/sessions missing-directory", "Cannot list sessions")
        checks["missing_session_directory_recovers"] = True
        terminal.command("/skill check", "Skill for the next prompt")
        skill.unlink()
        offset = terminal.send(SKILL_TASK.encode() + b"\r", "skill-load-failure")
        terminal.wait("Cannot load skill", offset)
        terminal.wait(b"\x1b[?2004h", offset)
        failed = terminal.snapshot("skill-load-failure")
        checks["skill_failure_keeps_draft"] = SKILL_TASK in "\n".join(failed["lines"])
        checks["skill_failure_does_not_call_model"] = len(server.requests) == 0
        skill.write_text(SKILL_BODY)
        offset = terminal.send(b"\r", "retry-restored-skill")
        terminal.wait("Fixture response 1.", offset)
        terminal.wait(b"\x1b[?2004h", offset)
        terminal.snapshot("skill-retry-result")
        first = latest_task(server.requests[0])
        checks["skill_recovery_keeps_selection"] = '<selected_skill name="check">' in first and "Use the synthetic fixture only." in first
        checks["skill_recovery_keeps_task"] = SKILL_TASK in first
        terminal.command("/skill check", "Skill for the next prompt")
        offset = terminal.send("通常スキル送信".encode() + b"\r", "normal-skill-task")
        terminal.wait("Fixture response 2.", offset)
        terminal.wait(b"\x1b[?2004h", offset)
        checks["normal_skill_is_attached"] = '<selected_skill name="check">' in latest_task(server.requests[1])
        terminal.send(b"\x1b[200~" + "日本語\r\nsecondX".encode() + b"\x1b[201~", "multiline-paste")
        terminal.drain()
        terminal.send(b"\x7f!", "edit-last-character")
        terminal.drain()
        terminal.snapshot("multiline-draft")
        offset = terminal.send(b"\r", "submit-multiline")
        terminal.wait("Fixture response 3.", offset)
        terminal.wait(b"\x1b[?2004h", offset)
        third = latest_task(server.requests[2])
        checks["multiline_unicode_edit"] = third == EDIT_TASK
        checks["skill_is_consumed_after_success"] = "<selected_skill" not in third
        terminal.send(HISTORY_TASK.encode(), "unsent-draft")
        terminal.drain()
        terminal.send(b"\x1b[A", "previous-history")
        terminal.drain()
        terminal.snapshot("recalled-history")
        terminal.send(b"\x1b[B", "restore-unsent-draft")
        terminal.drain()
        terminal.snapshot("restored-draft")
        offset = terminal.send(b"\r", "submit-restored-draft")
        terminal.wait("Fixture response 4.", offset)
        terminal.wait(b"\x1b[?2004h", offset)
        checks["history_restores_unsent_draft"] = latest_task(server.requests[3]) == HISTORY_TASK
        terminal.snapshot("final-ready")
        checks["exit_success"] = terminal.finish() == 0
        sgr = re.findall(rb"\x1b\[([0-9;]*)m", terminal.output)
        color_sgr = [value for value in sgr if value not in (b"", b"0", b"39", b"49")]
        checks["no_color_respected"] = not color_sgr if no_color else bool(color_sgr)
        result = {"case": name, "columns": columns, "rows": rows, "no_color": no_color, "checks": checks, "check_count": len(checks), "passed": sum(checks.values()), "failed": [key for key, value in checks.items() if not value], "mock_requests": len(server.requests), "ansi_bytes": len(terminal.output), "color_sequences": len(color_sgr), "runtime_seconds": round(time.monotonic() - terminal.started, 6)}
    except Exception as error:
        result = {"case": name, "checks": checks, "error": str(error), "mock_requests": len(server.requests)}
        try:
            os.kill(terminal.pid, signal.SIGKILL)
            os.waitpid(terminal.pid, 0)
            os.close(terminal.master)
        except OSError:
            pass
    finally:
        skill.write_text(SKILL_BODY)
        server.shutdown()
        server.server_close()
        thread.join(timeout=1)
    (destination / "terminal.ansi").write_bytes(terminal.output)
    (destination / "frames.json").write_text(json.dumps(terminal.frames, ensure_ascii=False, indent=2) + "\n")
    (destination / "actions.json").write_text(json.dumps(terminal.actions, ensure_ascii=False, indent=2) + "\n")
    (destination / "model-requests.json").write_text(json.dumps(server.requests, ensure_ascii=False, indent=2) + "\n")
    (destination / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    for index, frame in enumerate(terminal.frames):
        (destination / f"frame-{index:02}.txt").write_text(f"{frame['name']} — limited VT reconstruction, not a screenshot\n" + "\n".join(frame["lines"]) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, default=Path(__file__).resolve().parent / "pty-fixture")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    results = []
    for columns, rows in [(80, 24), (60, 16), (44, 12), (40, 12)]:
        for no_color in [False, True]:
            result = run_case(args.binary.resolve(), args.fixture.resolve(), args.output.resolve(), columns, rows, no_color)
            results.append(result)
            print(json.dumps(result, ensure_ascii=False), flush=True)
    host = os.uname()
    report = {"binary": str(args.binary.resolve()), "fixture": str(args.fixture.resolve()), "environment": f"{host.sysname} {host.machine} PTY; TERM=xterm-256color; LANG=C.UTF-8; isolated synthetic loopback Anthropic mock", "evidence": "Automated PTY functional observations; no real users, no live API, no native Noa terminal, no native screenshots; frames are limited VT reconstructions", "cases": results}
    (args.output / "summary.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    raise SystemExit(1 if any("error" in item for item in results) else 0)


if __name__ == "__main__":
    main()
