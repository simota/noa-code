#!/usr/bin/env python3
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


MOCK_CARGO = r'''import json
import os
from pathlib import Path
import sys

args = sys.argv[1:]
scenario = json.loads(Path(os.environ["VERIFY_FIXTURE_SCENARIO"]).read_text())
with Path(os.environ["VERIFY_FIXTURE_CALLS"]).open("a") as stream:
    stream.write(json.dumps(args) + "\n")
if not args or args[0] != "tree":
    sys.exit(0)
direction = "reverse" if "-i" in args else "forward"
flag = "-i" if direction == "reverse" else "-p"
package = args[args.index(flag) + 1] if flag in args else "workspace"
failure = scenario.get("fail_tree", {})
if failure.get("direction") in [direction, "all"] and failure.get("package", "*") in [package, "*"]:
    print("fixture: cargo tree could not resolve " + package, file=sys.stderr)
    sys.exit(101)
root = Path.cwd()
if direction == "reverse":
    packages = scenario.get("reverse", {}).get(package, [package, "noa-code"])
else:
    packages = [package]
    if package != "noa-code-core":
        packages.append("noa-code-core")
    packages.extend(scenario.get("forbidden", {}).get(package, []))
for name in packages:
    folder = root / ("bin" if name == "noa-code" else "crates") / name
    print(f"{name} v0.1.0 ({folder})")
'''


MOCK_GIT = r'''import os
import sys

if sys.argv[1:2] == ["grep"]:
    print("fixture: git grep could not scan tracked files", file=sys.stderr)
    sys.exit(2)
git = os.environ["VERIFY_FIXTURE_REAL_GIT"]
os.execv(git, [git, *sys.argv[1:]])
'''


CASES = [
    {"name": "healthy_full", "mode": "full", "expected": "pass", "require_test": "workspace"},
    {"name": "healthy_related", "mode": "related", "expected": "pass", "require_test": "related"},
    {"name": "docs_only", "mode": "docs", "expected": "pass", "require_test": "none"},
    {"name": "all_forward_queries_fail", "mode": "full", "expected": "fail", "fail_tree": {"direction": "forward"}},
    {"name": "core_forward_query_fails", "mode": "full", "expected": "fail", "fail_tree": {"direction": "forward", "package": "noa-code-core"}},
    {"name": "core_depends_on_anthropic", "mode": "full", "expected": "fail", "forbidden": {"noa-code-core": ["noa-code-anthropic"]}},
    {"name": "core_depends_on_tools", "mode": "full", "expected": "fail", "forbidden": {"noa-code-core": ["noa-code-tools"]}},
    {"name": "tools_depends_on_openai", "mode": "full", "expected": "fail", "forbidden": {"noa-code-tools": ["noa-code-openai"]}},
    {"name": "agent_depends_on_anthropic", "mode": "full", "expected": "fail", "forbidden": {"noa-code-agent": ["noa-code-anthropic"]}},
    {"name": "noa_depends_on_openai", "mode": "full", "expected": "fail", "forbidden": {"noa-code-noa": ["noa-code-openai"]}},
    {"name": "anthropic_depends_on_agent", "mode": "full", "expected": "fail", "forbidden": {"noa-code-anthropic": ["noa-code-agent"]}},
    {"name": "anthropic_depends_on_openai", "mode": "full", "expected": "fail", "forbidden": {"noa-code-anthropic": ["noa-code-openai"]}},
    {"name": "openai_depends_on_tools", "mode": "full", "expected": "fail", "forbidden": {"noa-code-openai": ["noa-code-tools"]}},
    {"name": "openai_depends_on_anthropic", "mode": "full", "expected": "fail", "forbidden": {"noa-code-openai": ["noa-code-anthropic"]}},
    {"name": "noa_depends_on_terminal", "mode": "full", "expected": "fail", "forbidden": {"noa-code-noa": ["noa-terminal"]}},
    {"name": "related_query_fails", "mode": "related", "expected": "fail", "fail_tree": {"direction": "reverse"}},
    {"name": "first_related_query_fails", "mode": "multi_related", "expected": "fail", "fail_tree": {"direction": "reverse", "package": "noa-code-agent"}},
    {"name": "invalid_comparison_ref", "mode": "related", "expected": "fail", "base_ref": "does-not-exist-fixture-ref"},
    {"name": "suppression_scan_fails", "mode": "full", "expected": "fail", "fail_suppressions": True, "require_failed_check": "suppressions", "require_test": "workspace"},
    {"name": "tracked_suppression_fails", "mode": "full", "expected": "fail", "suppression_path": "crates/noa-code-core/src/lib.rs", "require_failed_check": "suppressions", "require_test": "workspace"},
    {"name": "untracked_suppression_fails", "mode": "related", "expected": "fail", "suppression_path": "crates/noa-code-core/src/new.rs", "require_failed_check": "suppressions", "require_test": "related"},
    {"name": "ignored_suppression_is_outside_the_check", "mode": "full", "expected": "pass", "suppression_path": ".verify/example.rs", "require_test": "workspace"},
]


def checked(args, cwd):
    return subprocess.run(args, cwd=cwd, check=True, text=True, capture_output=True)


def run_case(source, case, output_dir):
    with tempfile.TemporaryDirectory(prefix="verify-gate-", dir=output_dir) as temporary:
        temporary = Path(temporary)
        root = temporary / "project"
        root.mkdir()
        (root / "scripts").mkdir()
        shutil.copy2(source, root / "scripts/verify.sh")
        (root / ".gitignore").write_text(".verify/\n", encoding="utf-8")
        (root / "README.md").write_text("Fixture documentation.\n", encoding="utf-8")
        for package in ["noa-code-core", "noa-code-tools", "noa-code-agent", "noa-code-noa", "noa-code-anthropic", "noa-code-openai"]:
            package_dir = root / "crates" / package / "src"
            package_dir.mkdir(parents=True)
            (package_dir / "lib.rs").write_text("pub fn fixture() {}\n", encoding="utf-8")
        checked(["git", "init", "-b", "main"], root)
        checked(["git", "add", "."], root)
        checked(["git", "-c", "user.name=Verification Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "test: initialize verification fixture"], root)
        mode = case["mode"]
        if mode in ["related", "multi_related"]:
            (root / "crates/noa-code-core/src/lib.rs").write_text("pub fn changed_fixture() {}\n", encoding="utf-8")
        if mode == "multi_related":
            (root / "crates/noa-code-agent/src/lib.rs").write_text("pub fn changed_fixture() {}\n", encoding="utf-8")
        if mode == "docs":
            (root / "README.md").write_text("Changed fixture documentation.\n", encoding="utf-8")
        if path := case.get("suppression_path"):
            fixture = root / path
            fixture.parent.mkdir(parents=True, exist_ok=True)
            fixture.write_text("#[allow(dead_code)]\nfn fixture() {}\n", encoding="utf-8")
        mock_bin = temporary / "mock-bin"
        mock_bin.mkdir()
        cargo = mock_bin / "cargo"
        cargo.write_text(f"#!{sys.executable}\n{MOCK_CARGO}", encoding="utf-8")
        cargo.chmod(0o755)
        scenario = temporary / "scenario.json"
        scenario.write_text(json.dumps(case), encoding="utf-8")
        calls = temporary / "cargo-calls.jsonl"
        env = os.environ.copy()
        env.update({"PATH": str(mock_bin) + os.pathsep + env.get("PATH", ""), "VERIFY_FIXTURE_SCENARIO": str(scenario), "VERIFY_FIXTURE_CALLS": str(calls), "CARGO_NET_OFFLINE": "true", "VERIFY_BUDGET": "120"})
        if case.get("fail_suppressions"):
            git = mock_bin / "git"
            git.write_text(f"#!{sys.executable}\n{MOCK_GIT}", encoding="utf-8")
            git.chmod(0o755)
            real_git = shutil.which("git")
            if real_git is None:
                raise RuntimeError("git is required for verification fixtures")
            env["VERIFY_FIXTURE_REAL_GIT"] = real_git
        env.pop("VERIFY_BASE", None)
        if "base_ref" in case:
            env["VERIFY_BASE"] = case["base_ref"]
        command = ["bash", "scripts/verify.sh"] + (["--full"] if mode == "full" else [])
        completed = subprocess.run(command, cwd=root, env=env, text=True, capture_output=True, timeout=30)
        cargo_calls = [json.loads(line) for line in calls.read_text().splitlines()] if calls.exists() else []
        tests = [args for args in cargo_calls if args and args[0] == "test"]
        log_dir = output_dir / case["name"]
        log_dir.mkdir(exist_ok=True)
        (log_dir / "stdout.log").write_text(completed.stdout, encoding="utf-8")
        (log_dir / "stderr.log").write_text(completed.stderr, encoding="utf-8")
        (log_dir / "cargo-calls.json").write_text(json.dumps(cargo_calls, indent=2) + "\n", encoding="utf-8")
        if (root / ".verify").exists():
            shutil.copytree(root / ".verify", log_dir / "verify-logs", dirs_exist_ok=True)
        result = {"name": case["name"], "expected": case["expected"], "exit_code": completed.returncode, "observed": "pass" if completed.returncode == 0 else "fail", "cargo_test_calls": tests, "log_dir": str(log_dir)}
        result["contract_met"] = result["expected"] == result["observed"]
        requirement = case.get("require_test")
        if requirement == "workspace":
            result["contract_met"] &= any("--workspace" in args for args in tests)
        elif requirement == "related":
            result["contract_met"] &= any("noa-code-core" in args and "noa-code" in args for args in tests)
        elif requirement == "none":
            result["contract_met"] &= not tests
        if check := case.get("require_failed_check"):
            result["contract_met"] &= f"verify: FAILED: {check}" in completed.stdout.splitlines()
        return result


def main():
    parser = argparse.ArgumentParser(description="Exercise the complete verification script in isolated Git/cargo fixtures.")
    parser.add_argument("--source", required=True, type=Path, help="Complete scripts/verify.sh under evaluation")
    parser.add_argument("--output-dir", required=True, type=Path)
    args = parser.parse_args()
    source = args.source.resolve()
    output_dir = args.output_dir.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    records = []

    class VerificationGateContract(unittest.TestCase):
        pass

    for case in CASES:
        def test(self, case=case):
            result = run_case(source, case, output_dir)
            records.append(result)
            self.assertTrue(result["contract_met"], json.dumps(result, ensure_ascii=False))
        setattr(VerificationGateContract, "test_" + case["name"], test)
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(VerificationGateContract)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    report = {
        "kind": "verification-script-mock-contract-tests",
        "is_rust_or_product_test_run": False,
        "source": str(source),
        "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
        "tests_run": result.testsRun,
        "passed": result.testsRun - len(result.failures) - len(result.errors),
        "failed": len(result.failures),
        "errors": len(result.errors),
        "cases": records,
    }
    (output_dir / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({key: value for key, value in report.items() if key != "cases"}, indent=2))
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
