#!/usr/bin/env python3

import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile


def environment():
    return {key: value for key, value in os.environ.items()
            if not key.startswith(("GIT_", "NOA_"))}


def git(root, *args, data=None):
    try:
        return subprocess.run(["git", *args], cwd=root, env=environment(), input=data,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              check=True, timeout=120).stdout
    except subprocess.CalledProcessError as error:
        raise ValueError(f"git {args[0]} failed: {error.stderr.decode(errors='replace').strip()}") from error


def clone(source, base, folder):
    root = folder / "repo"
    git(folder, "clone", "--quiet", "--no-local", "--no-checkout", "--", str(source), str(root))
    git(root, "checkout", "--quiet", "--detach", base)
    return root


def snapshot(root, base):
    git(root, "add", "--intent-to-add", "--", ".")
    return git(root, "diff", "--binary", "--full-index", "--no-ext-diff", "--no-textconv",
               "--no-renames", base, "--")


def execute(command, root, log, timeout):
    env = environment()
    if log.name == "check.log":
        env = {key: env[key] for key in ("PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "USER")
               if key in env}
    with log.open("xb") as output:
        child = subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                 stdout=output, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            return "timeout"
    return "ok" if not code else f"exit {code}"


def verify(args, root, base, patch):
    result = execute(args.check, root, root.parent / "check.log", args.timeout)
    if result == "ok" and snapshot(root, base) != patch:
        return "check changed the diff"
    return result


def worker(args, source, base, item):
    number, task = item
    folder = args.directory / str(number)
    result = dict(worker=number, implementation="not run", check="not run", ready=False)
    try:
        folder.mkdir()
        root = clone(source, base, folder)
        command = [args.noa_bin, "-p", "--safe-mode", "--setting-sources", "user",
                   "--disable-slash-commands", "--no-auto-route", "--no-session-persistence",
                   "--permissions", "workspace-write", "--allowedTools", "Edit,Write",
                   "--tools", "Read,Glob,Grep,Edit,Write", "--", task]
        result["implementation"] = execute(command, root, folder / "worker.log", args.timeout)
        patch = snapshot(root, base)
        (folder / "change.patch").write_bytes(patch)
        result["sha256"] = sha256(patch).hexdigest()
        if result["implementation"] == "ok":
            result["check"] = verify(args, root, base, patch) if patch else "empty diff"
            result["ready"] = result["check"] == "ok"
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        result["error"] = str(error)
    return result


def run(args, source, base):
    args.directory.mkdir(mode=0o700)
    if "/" in args.noa_bin:
        args.noa_bin = str(Path(args.noa_bin).resolve())
    with ThreadPoolExecutor(max_workers=len(args.task)) as pool:
        results = list(pool.map(lambda item: worker(args, source, base, item), enumerate(args.task, 1)))
    report = dict(base=base, workers=results)
    (args.directory / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    for result in results:
        print(json.dumps(result))
    return int(not all(result["ready"] for result in results))


def integrate(args, source, base):
    report = json.loads((args.directory / "report.json").read_text())
    if report["base"] != base:
        raise ValueError("HEAD changed since the workers started")
    patches = {}
    for number in args.worker:
        if not 1 <= number <= len(report["workers"]) or number in patches:
            raise ValueError(f"invalid or duplicate worker {number}")
        result = report["workers"][number - 1]
        if result["worker"] != number or result["ready"] is not True:
            raise ValueError(f"worker {number} is not ready")
        patch = (args.directory / str(number) / "change.patch").read_bytes()
        if sha256(patch).hexdigest() != result["sha256"]:
            raise ValueError(f"worker {number} patch changed")
        patches[number] = patch
    folder = args.directory / ("integration-" + "-".join(map(str, patches)))
    try:
        folder.mkdir(mode=0o700)
    except FileExistsError:
        folder = Path(tempfile.mkdtemp(prefix=folder.name + "-", dir=args.directory))
    root = clone(source, base, folder)
    for number, patch in patches.items():
        try:
            git(root, "apply", "--index", "-", data=patch)
        except ValueError as error:
            raise ValueError(f"worker {number} conflicts in {folder}: {error}") from error
    combined = snapshot(root, base)
    if not combined:
        raise ValueError("empty integration")
    result = verify(args, root, base, combined)
    if result != "ok":
        raise ValueError(f"integration check: {result}, see {folder / 'check.log'}")
    output = folder / "combined.patch"
    output.write_bytes(combined)
    print(f"verified workers {list(patches)}: {output}")
    return 0


def main():
    parser = argparse.ArgumentParser(description="Review parallel noa-code edits before combining them.")
    commands = parser.add_subparsers(dest="action", required=True)
    start = commands.add_parser("run")
    start.add_argument("--task", action="append", required=True)
    start.add_argument("--noa-bin", default="noa-code")
    merge = commands.add_parser("integrate")
    merge.add_argument("--worker", action="append", type=int, required=True)
    for command in (start, merge):
        command.add_argument("directory", type=Path)
        command.add_argument("--check", required=True)
        command.add_argument("--timeout", type=int, default=900)
    args = parser.parse_args()
    try:
        args.check = shlex.split(args.check)
        if not args.check or args.timeout < 1:
            parser.error("provide a check command and a positive timeout")
        if args.action == "run" and (not 2 <= len(args.task) <= 4 or any(not t.strip() for t in args.task)):
            parser.error("provide two to four nonempty tasks")
        args.directory = args.directory.resolve()
        source = Path(os.fsdecode(git(".", "rev-parse", "--show-toplevel").rstrip(b"\n"))).resolve()
        if args.directory.is_relative_to(source):
            parser.error("choose an output directory outside the repository")
        base = git(source, "rev-parse", "--verify", "HEAD").decode().strip()
        if args.action == "run":
            return run(args, source, base)
        return integrate(args, source, base)
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as error:
        print(error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
