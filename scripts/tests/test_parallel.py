import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "parallel.py"
FAKE = r'''#!/usr/bin/env python3
from pathlib import Path
import sys
import time

task = sys.argv[-1]
assert "--safe-mode" in sys.argv and "workspace-write" in sys.argv
assert Path("shared").read_text() == "base" and not Path("private").exists()
if task.startswith("sync"):
    barrier = Path.cwd().parents[1]
    (barrier / task).touch()
    for _ in range(100):
        if len(list(barrier.glob("sync*"))) == 2:
            break
        time.sleep(.03)
    else:
        sys.exit(4)
if task == "slow":
    time.sleep(10)
Path("shared" if task.startswith("edit") else task).write_text(task)
if task == "fail":
    sys.exit(7)
'''


class Parallel(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.source = root / "source"
        self.source.mkdir()
        self.out = root / "results"
        self.binary = root / "fake"
        self.binary.write_text(FAKE)
        self.binary.chmod(0o700)
        self.git("init", "-q")
        (self.source / "shared").write_text("base")
        self.git("add", "shared")
        self.git("-c", "user.name=Fixture", "-c", "user.email=test@example.org", "commit", "-qm", "base")
        (self.source / "shared").write_text("staged")
        self.git("add", "shared")
        (self.source / "shared").write_text("local")
        (self.source / "private").write_text("local")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.source)

    def invoke(self, action, *args, code=0, check="true"):
        cmd = [sys.executable, str(SCRIPT), action, str(self.out), "--check", check, *args]
        result = subprocess.run(cmd, cwd=self.source, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertEqual(self.git("show", ":shared"), b"staged")
        self.assertEqual((self.source / "shared").read_text(), "local")
        self.assertEqual((self.source / "private").read_text(), "local")
        return result.stderr

    def start(self, *tasks, **kwargs):
        self.invoke("run", "--noa-bin", str(self.binary),
                    *(arg for task in tasks for arg in ["--task", task]), **kwargs)
        return json.loads((self.out / "report.json").read_text())["workers"]

    def test_concurrent_workers_and_verified_combination(self):
        workers = self.start("sync1", "sync2")
        self.assertTrue(all(w["ready"] for w in workers))
        self.assertFalse((self.out / "1/repo/sync2").exists())
        self.invoke("integrate", "--worker", "1", "--worker", "2",
                    check="sh -c 'test -f sync1 && test -f sync2'")
        patch = self.out / "integration-1-2/combined.patch"
        self.git("apply", "--check", str(patch))
        self.assertFalse((self.source / "sync1").exists())

    def test_conflict_identifies_worker_and_file(self):
        self.start("edit1", "edit2")
        error = self.invoke("integrate", "--worker", "1", "--worker", "2", code=1)
        self.assertIn("worker 2", error)
        self.assertIn("shared", error)
        self.assertFalse((self.out / "integration-1-2/combined.patch").exists())

    def test_partial_failure_leaves_successes_selectable(self):
        workers = self.start("ok", "fail", "bad", code=1, check="test ! -e bad")
        self.assertEqual(workers[1]["implementation"], "exit 7")
        self.assertEqual(workers[2]["check"], "exit 1")
        self.assertTrue((self.out / "2/change.patch").read_bytes())
        self.invoke("integrate", "--worker", "2", code=1)
        self.invoke("integrate", "--worker", "1", check="test -e ok")

    def test_changed_base_blocks_integration(self):
        self.start("a", "b")
        self.git("-c", "user.name=Fixture", "-c", "user.email=test@example.org", "commit", "-qm", "new")
        self.assertIn("HEAD changed", self.invoke("integrate", "--worker", "1", code=1))

    def test_timeout_and_changed_patch(self):
        self.invoke("run", "--noa-bin", str(self.binary), "--task", "ok", "--task", "slow",
                    "--timeout", "1", code=1)
        self.assertIn("timeout", (self.out / "report.json").read_text())
        (self.out / "1/change.patch").write_text("edited")
        self.assertIn("patch changed", self.invoke("integrate", "--worker", "1", code=1))

    def test_check_failure_or_edits_do_not_publish_a_patch(self):
        self.start("a", "b")
        for i, check in enumerate(["false", "touch surprise"], 1):
            self.invoke("integrate", "--worker", str(i), check=check, code=1)
            self.assertFalse((self.out / f"integration-{i}/combined.patch").exists())
        self.invoke("integrate", "--worker", "1")
        self.assertEqual(len(list(self.out.glob("integration-1-*/combined.patch"))), 1)


if __name__ == "__main__":
    unittest.main()
