import argparse
from contextlib import chdir, contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess
from tempfile import TemporaryDirectory
import threading
from unittest.mock import patch

from pty_ui_audit import Model, Server, Terminal, answer, fixture_setup, latest_task


@contextmanager
def workspace():
    with TemporaryDirectory() as directory:
        home = Path(directory).resolve()
        root = home / "project"
        root.mkdir()
        env = {
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "XDG_STATE_HOME": str(home / ".local/state"),
            "CLAUDE_CONFIG_DIR": str(home / ".claude"),
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "CLAUDE_CODE_DISABLE_TERMINAL_TITLE": "1",
            "PATH": os.environ["PATH"],
        }
        with patch.dict(os.environ, env, clear=True), chdir(root):
            yield root


def start_prompt(terminal, rich=True):
    if rich:
        terminal.wait("Trust this workspace")
        offset = terminal.send(b"\x1b[B\r", "trust the temporary project")
        terminal.wait("Enter send", offset)
    else:
        terminal.wait("Trust this workspace? [y/N] ")
        offset = terminal.send(b"y\n", "trust the temporary project")
        terminal.wait("noa-code> ", offset)


def run(binary, root, columns, rows):
    fixture_setup(root)
    subprocess.run(["git", "init", "-q", "-b", "status-preview"], cwd=root, check=True)
    with Server(("127.0.0.1", 0), Model) as server:
        server.requests = []

        def reply(number):
            if number == 1:
                return answer(number, usage={
                    "input_tokens": 30,
                    "cache_creation_input_tokens": 50,
                    "cache_read_input_tokens": 2400,
                    "output_tokens": 10,
                })
            return answer(number, "model_context_window_exceeded" if number == 2 else "end_turn")

        server.reply = reply
        terminal = Terminal(binary, root, columns, rows, True, f"http://127.0.0.1:{server.server_port}")
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        exited = False
        try:
            start_prompt(terminal)
            frame = terminal.snapshot("status ready")
            ready = frame["lines"]
            cursor_row = frame["cursor"]["row"]
            assert "Input" in ready[cursor_row - 1], ready
            assert ready[cursor_row + 1] == f"╰{'─' * (columns - 3)}╯", ready
            assert any("● Ready" in line and "read-only" in line and "sqi-fixture-model" in line for line in ready), ready
            assert any("In memory" in line for line in ready), ready
            if columns >= 60:
                assert any("In memory" in line and "status-preview" in line for line in ready), ready
            terminal.send(b"/sk", "type command prefix")
            terminal.wait("/skill-doctor")
            matches = terminal.snapshot("matches")["lines"]
            assert [line.lstrip("› ").split()[0] for line in matches if line.lstrip("› ").startswith("/skill")] == [
                "/skill", "/skills", "/skill-doctor"
            ], matches
            for expected in ("/skill", "/skills"):
                terminal.send(b"\t", "complete command")
                terminal.drain()
                frame = terminal.snapshot("completed command")
                assert frame["lines"][frame["cursor"]["row"]].endswith(expected), frame["lines"]
            assert not server.requests
            terminal.command("", "Check the fixed UI fixture")
            offset = len(terminal.output)
            terminal.command("Earlier task", "Fixture response 1.")
            terminal.wait("Enter send", terminal.output.index(b"Fixture response 1.", offset))
            finished = terminal.snapshot("first task complete")["lines"]
            assert any("● Complete" in line and "read-only" in line for line in finished), finished
            if columns >= 60:
                assert any("Last 2.5k in, 10 out" in line for line in finished), finished
                assert any("96% cache" in line for line in finished), finished
            else:
                assert any("↑2.5k ↓10" in line for line in finished), finished
            draft = "日本語 0123456789 " * 65 + "end"
            terminal.send(b"\x1b[200~" + draft.encode() + b"\x1b[201~", "paste long draft")
            terminal.drain()
            framed = terminal.snapshot("wrapped input area")["lines"]
            top = next(index for index, line in enumerate(framed) if line.startswith("╭── Input "))
            bottom = framed.index(f"╰{'─' * (columns - 3)}╯", top + 1)
            assert any("日本語" in line for line in framed[top + 1:bottom]), framed
            assert any(line.startswith("Rows ") for line in framed[bottom + 1:]), framed
            terminal.send(b"\x1b[A!", "edit the previous screen row")
            terminal.command("", "Context full · /compact · /handoff")
            assert any("Context full · /compact · /handoff" in row for row in terminal.frames[-1]["lines"])
            edited = latest_task(server.requests[1])
            assert edited.count("!") == 1 and edited.replace("!", "") == draft
            assert not edited.endswith("!")

            terminal.command("/skill check", "Skill for the next prompt")
            skill = "Skill check" if columns >= 60 else "Skill …"
            assert any(skill in row for row in terminal.frames[-1]["lines"]), terminal.frames[-1]["lines"]
            held = "続きを確認\nKeep the draft."
            terminal.send(b"\x1b[200~" + held.encode() + b"\x1b[201~", "paste follow-up")
            terminal.command("", "Draft held in memory")
            terminal.command("/handoff a.jsonl", "Cannot create session")
            terminal.command("/status", "Held for /handoff")
            assert len(server.requests) == 2
            terminal.command("/handoff next.jsonl", "starts a fresh context")
            screen = "\n".join(terminal.frames[-1]["lines"])
            assert all(line in screen for line in held.splitlines()), screen
            assert any("Saved" in row and "Skill check" in row for row in terminal.frames[-1]["lines"]), screen
            assert len(server.requests) == 2
            offset = len(terminal.output)
            terminal.command("", "Fixture response 3.")
            terminal.wait("Enter send", terminal.output.index(b"Fixture response 3.", offset))
            task = latest_task(server.requests[2])
            assert held in task and '<selected_skill name="check">' in task
            assert (root / "next.jsonl").is_file()
            code = terminal.finish()
            exited = True
            assert code == 0
        finally:
            if not exited:
                try:
                    os.kill(terminal.pid, signal.SIGKILL)
                    os.waitpid(terminal.pid, 0)
                    os.close(terminal.master)
                except ProcessLookupError:
                    pass
            server.shutdown()
            thread.join()


def run_interrupt(binary, root, jev=False, rich=False):
    arrived = threading.Event()
    release = threading.Event()

    def reply(number):
        if number == 1:
            arrived.set()
            release.wait(8)
        if jev and number <= 2:
            return json.dumps({"answers": {"task_difficulty": {"type": "choice", "choice": "standard"}}}).encode()
        return answer(number)

    with Server(("127.0.0.1", 0), Model) as server:
        server.requests = []
        server.reply = reply
        terminal = Terminal(
            binary, root, 60, 16, True, f"http://127.0.0.1:{server.server_port}", () if rich else ("--plain",), jev=jev
        )
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        exited = False
        try:
            prompt = "Enter send" if rich else "noa-code> "
            start_prompt(terminal, rich)
            terminal.send(b"First task\r", "start the stalled request")
            if rich:
                terminal.wait("Working ·")
            assert arrived.wait(5), "the first request did not reach the server"
            if rich:
                terminal.send(b"Second task", "start a follow-up while waiting")
                terminal.wait("› Second task")
            offset = terminal.send(b"\x03", "interrupt the turn")
            terminal.wait("Task classification interrupted." if jev else "Turn interrupted.", offset)
            terminal.wait(prompt, offset)
            offset = terminal.send(b"\r" if rich else b"Second task\r", "continue after interrupting")
            request_count = 3 if jev else 2
            terminal.wait(f"Fixture response {request_count}.", offset)
            terminal.wait(prompt, offset)
            assert len(server.requests) == request_count
            if jev:
                assert [request["state"] for request in server.requests[:2]] == ["First task", "Second task"]
            assert "Second task" in latest_task(server.requests[-1])
            code = terminal.finish()
            exited = True
            assert code == 0
        finally:
            release.set()
            if not exited:
                try:
                    os.kill(terminal.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.close(terminal.master)
                os.waitpid(terminal.pid, 0)
            server.shutdown()
            thread.join()


def run_split_view(binary, root, approval, reply):
    resume = threading.Event()
    finish = threading.Event()
    columns, rows = 60, 16
    if approval:
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)
        (root / "crates/noa-vt").mkdir(parents=True)
        (root / "scripts").mkdir()
        verify = root / "scripts/verify.sh"
        verify.write_text("#!/bin/sh\nexit 0\n")
        verify.chmod(0o755)
        (root / "Cargo.lock").write_text("fixture")
        name, args = "write", {"path": "Cargo.lock", "content": "replace fixture"}
    else:
        name, args = "ask_user", {"question": "Which color?"}

    def stream():
        start, events = answer(1).split(b"event: content_block_delta", 1)
        _, tail = events.split(b"event: content_block_stop", 1)

        def delta(text):
            data = {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}
            return f"event: content_block_delta\ndata: {json.dumps(data)}\n\n".encode()

        yield start + delta("".join(f"Log {n:02}\n" for n in range(36)) + "X" * columns)
        if resume.wait(8):
            yield delta("next line\n")
        if finish.wait(8):
            block_end, message_end = tail.split(b"event: message_delta", 1)
            tool = [
                {"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "q", "name": name, "input": {}}},
                {"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": json.dumps(args)}},
                {"type": "content_block_stop", "index": 1},
            ]
            yield b"event: content_block_stop" + block_end
            yield "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in tool).encode()
            yield b"event: message_delta" + message_end.replace(b"end_turn", b"tool_use")

    with Server(("127.0.0.1", 0), Model) as server:
        server.requests = []
        server.reply = lambda n: stream() if n == 1 else answer(n)
        terminal = Terminal(binary, root, columns, rows, True, f"http://127.0.0.1:{server.server_port}",
                            permissions="workspace-write" if approval else "read-only")
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            start_prompt(terminal)
            terminal.send(b"Stream a log\r", "start streaming")
            terminal.wait("X" * columns)
            draft = "次の依頼"
            terminal.send(draft.encode(), "edit while working")
            terminal.wait(draft)
            frame = terminal.snapshot("streaming")
            lines = frame["lines"]
            top = next(i for i, line in enumerate(lines) if line.startswith("╭── Input"))
            assert "Log 35" in lines[:top] and "X" * columns in lines[:top], lines
            assert frame["cursor"]["row"] == top + 1 and lines[top + 1] == "› " + draft, frame
            assert lines[-1].startswith("Working") and len(server.requests) == 1, lines
            offset = len(terminal.output)
            resume.set()
            terminal.wait("next line")
            update = terminal.output[offset:]
            assert b"\x1b[<1u" not in update and b"\x1b[>5u" not in update, update
            lines = terminal.snapshot("second chunk")["lines"]
            assert lines[lines.index("next line") - 1] == "X" * columns, lines
            terminal.resize(46, 20)
            terminal.drain(0.2)
            frame = terminal.snapshot("resized")
            assert frame["lines"][-1].startswith("Working"), frame
            assert frame["lines"][frame["cursor"]["row"]] == "› " + draft, frame
            assert sum(line.startswith("╭── Input") for line in frame["lines"]) == 1, frame
            finish.set()
            terminal.wait("── Reply")
            frame = terminal.snapshot("tool question")
            assert frame["lines"][frame["cursor"]["row"]] == "›", frame
            offset = terminal.send(reply.encode() + b"\r", "reply to tool")
            if approval:
                terminal.wait("Declined", offset)
                assert (root / "Cargo.lock").read_text() == "fixture"
            if reply == "no":
                terminal.wait("Turn interrupted.", offset)
                next_task_index = 1
            else:
                terminal.wait("Turn completed", offset)
                next_task_index = 3 if approval else 2
                tool_result = server.requests[1]["messages"][-1]["content"][0]
                assert tool_result["tool_use_id"] == "q", tool_result
                if approval:
                    assert tool_result["is_error"], tool_result
                    assert "Required project verification" in latest_task(server.requests[2])
                else:
                    assert tool_result["content"] == "blue", tool_result
            terminal.wait("Enter send", offset)
            assert len(server.requests) == next_task_index
            frame = terminal.snapshot("draft ready")
            assert frame["lines"][frame["cursor"]["row"]] == "› " + draft, frame
            terminal.command("", "Turn completed")
            expected = draft
            if reply == "no":
                expected = (
                    "The user cancelled the previous turn. Do not continue its work or retry its tool calls "
                    "without an explicit request in the new prompt.\n\n" + draft
                )
                assert "Required project verification" in latest_task(server.requests[2])
            assert latest_task(server.requests[next_task_index]) == expected
            assert terminal.finish() == 0
        finally:
            resume.set()
            finish.set()
            if not terminal.closed:
                try:
                    os.kill(terminal.pid, signal.SIGKILL)
                    os.waitpid(terminal.pid, 0)
                except ProcessLookupError:
                    pass
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True, type=Path)
    binary = parser.parse_args().binary.resolve()
    for approval, reply in ((False, "blue"), (True, "decline"), (True, "no")):
        with workspace() as root:
            run_split_view(binary, root, approval, reply)
            print(f"streaming logs, pinned draft, resize, reply {reply!r} and explicit follow-up passed")
    for columns, rows in [(40, 12), (60, 16), (80, 24)]:
        with workspace() as root:
            run(binary, root, columns, rows)
            print(f"{columns}x{rows}: status line, wrapped edit, failed handoff and recovered draft passed")
    for rich in [False, True]:
        for jev in [False, True]:
            with workspace() as root:
                run_interrupt(binary, root, rich=rich, jev=jev)
                print(f"{'TUI' if rich else 'plain'}: Ctrl+C interrupted {'classification' if jev else 'the turn'}, then a second task completed")
