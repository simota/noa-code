# Reproducing the SQI and regression verification

## Scope and prerequisites

These steps reproduce the assessment of 2026-12-01. The baseline commit is `e384b16feab924bd323ef22c92aaac56f94e9d5b`, and the comparison and measurement scripts are in the published commit `7a02778baf8ca73ad3eed0b96bc242e0c3974d73`. See the [fixed protocol](sqi-protocol.md) for the scored items and terminal conditions, and the [report](sqi-report.md) for the results. The steps for verifying the current working tree are in the [README](../../README.md#quality-assessment).

Use Rust/Cargo 1.92.0, Git, Bash and Python 3.11 or newer. The Python measurement, scoring and gate/PTY harnesses run on the standard library alone. The PTY operations use a Unix PTY and a loopback bind. Only re-rendering the saved images needs the optional Node.js, `@xterm/headless@5.5.0`, Pillow, fontconfig and the specified fonts; these are not added to the product's dependencies.

Full verification needs `/tmp` and the sandbox features of the target OS. In the managed environment used here, two existing tests failed because `/tmp` was absent and Landlock returned ENOSYS. The commands below are therefore not guaranteed to always exit with 0. Do not delete or ignore tests, or disable lints, to make the results match.

Use a **dedicated empty directory** for every operation fixture. `pty_ui_audit.py` rewrites the skills, sessions and synthetic files inside the fixture, so do not pass it a real project or a directory with existing data. No real API key is needed: provider/Noa environment variables and proxies are removed from the child process, and synthetic test values and loopback URLs are set. ANSI recordings contain terminal control characters, so do not `cat` an unreviewed recording straight to a terminal.

## 1. Recalculate the scores

Run this in a worktree of the published commit. The next section describes how to create the worktree.

```sh
python3 scripts/quality/sqi.py
```

This aggregates the fixed `sqi-scores.json` after checking the weight totals, that E0 items are unscored, and that coverage is identical before and after. The output matches [sqi-calculation.json](evidence/sqi-calculation.json). It is not a program that reads the code and generates expert ratings automatically. The dependency summary likewise covers only the normal workspace dependencies in the 7 manifests.

## 2. Prepare before and after in separate worktrees and targets

The following example uses working directory names that are not yet in use. If they already exist, choose different names.

```sh
git worktree add --detach ../noa-code-sqi-before e384b16feab924bd323ef22c92aaac56f94e9d5b
git worktree add --detach ../noa-code-sqi-after 7a02778baf8ca73ad3eed0b96bc242e0c3974d73
mkdir -p ../sqi-rerun/before-tmp ../sqi-rerun/after-tmp
```

Use the dependencies in the existing `Cargo.lock`. The first time, complete `cargo fetch --locked` in an environment with network access, then run the verification with `CARGO_NET_OFFLINE=true`. Sharing one `CARGO_TARGET_DIR` between different worktrees risks picking up the wrong binary/test, so keep them separate as shown below.

Before the change:

```sh
cd ../noa-code-sqi-before
export CARGO_NET_OFFLINE=true
export TMPDIR="$(cd ../sqi-rerun/before-tmp && pwd)"
export CARGO_TARGET_DIR="$PWD/target"
scripts/verify.sh --full
cargo check --workspace --all-targets --locked
cargo build --locked -p noa-code
cargo build --release --locked -p noa-code
```

After the change (run in the worktree of the published commit):

```sh
cd ../noa-code-sqi-after
export CARGO_NET_OFFLINE=true
export TMPDIR="$(cd ../sqi-rerun/after-tmp && pwd)"
export CARGO_TARGET_DIR="$PWD/target"
scripts/verify.sh --full
cargo check --workspace --all-targets --locked
cargo build --locked -p noa-code
cargo build --release --locked -p noa-code
```

Check the exit status of each command individually. Do not let the exit status of a final successful command hide an earlier failure. The actual results remain in `.verify/<check>.log`. With the results recorded here, which include 2 environment-dependent failures, full verify exits with 1.

## 3. Contract tests for the verification script

Use the harness from after the change to test both the before and after versions of `verify.sh`.

```sh
python3 scripts/tests/verify_gate_regressions.py --source ../noa-code-sqi-before/scripts/verify.sh --output-dir ../sqi-rerun/gates-before
python3 scripts/tests/verify_gate_regressions.py --source scripts/verify.sh --output-dir ../sqi-rerun/gates-after
```

These are **contract tests of the verifier itself**, using a temporary Git fixture and mock Cargo. They are separate from the Rust/business logic tests. The original 18 cases are kept, and the failure to execute the forbidden-pattern search, found in the final review, was added as 1 supplementary case.

The 18 conditions fixed in advance go from **10/18→18/18**, and the 1 supplementary condition from **0/1→1/1**. For the 19 conditions at assessment time, the expected values are **10/19** before the change and **19/19** after it. The run against the version before the change exits non-zero because it successfully reproduces the existing defects. The failure reasons and cargo invocations are also saved to the output directory. For the commands that test the current verifier, see the [feature map](../feature-map.md).

## 4. Terminal operations under identical conditions

```sh
python3 scripts/quality/pty_ui_audit.py --binary ../noa-code-sqi-before/target/debug/noa-code --fixture ../sqi-rerun/ui-fixture --output ../sqi-rerun/ui-before
python3 scripts/quality/pty_ui_audit.py --binary target/debug/noa-code --fixture ../sqi-rerun/ui-fixture --output ../sqi-rerun/ui-after
```

Use the same fixture path for both runs, one after the other. The setup of each run resets the synthetic data to the same conditions. The runs use ANSI/NO_COLOR at each of 80×24, 60×16, 44×12 and 40×12, with the same Japanese/ASCII text, the same permissions and the same mock. Each run has 8 conditions with 19 observations each, and 32 requests.

This script is an observer, and exits non-zero when it cannot run. **An exit status of 0 alone does not mean that every observation held.** Read each `checks`, `passed` and `failed` in `summary.json`. The expected values here are 138/152 before and 150/152 after. The three primary widths go from 104/114→114/114. The 2 initial-guidance observations at 40 columns do not hold either before or after.

`terminal.ansi` is the output of the real binary, `actions.json` the operations, `model-requests.json` what was sent to the synthetic model, and `frames.json` the output offsets and a limited VT reconstruction. The simplified Unicode width calculation for frames does not reproduce every terminal. Use the model requests to check the contract for the submitted strings.

ANSI recordings are treated as binary in Git too, as raw byte sequences that include CR and terminal control; newlines are not converted and trailing whitespace is not fixed. Content identity is checked by hash and by re-rendering.

A supplementary check of the complete shortcuts in `/help` is kept in `help-check.json`. It examines, at 44/60 columns with and without color, whether the ANSI range from the first `/help` operation to the next operation, excluding startup output, contains the TUI's complete HELP string. These 4 conditions are not added to the denominator of the 152 fixed observations.

Before the final evidence was saved, the measurement environment was made explicit so that proxy variables are also removed from the PTY child process, as in the benchmark, and both the original binary and the changed binary were rerun with the same harness. The scoring conditions, inputs and observation items were not changed.

## 5. Performance comparison

```sh
python3 scripts/quality/bench_cli.py --before ../noa-code-sqi-before/target/release/noa-code --after target/release/noa-code --output ../sqi-rerun/performance.json --warmups 5 --pairs 60
```

Stop other heavy work before measuring, and prepare both binaries with the same host/toolchain/profile/lock. The output JSON contains the samples, the AB/BA order, the median/P95/IQR, a bootstrap of the paired differences, output hashes, binary hashes/sizes and the environment.

Only `--help` and a small grep loopback round trip are measured. Apart from excluding 5 warm-up runs, no samples are selected. The CLI's `argv[0]` is set to `noa-code` for both. Do not treat a change in the usage text caused by a different basename as a performance or contract difference. Do not require another host to match the times recorded here; compare before, after and the variation within one host.

## 6. Images and evidence

The saved images follow the [rendering conditions and re-rendering method](screenshots/README.md). They replay the startup frame of the recorded ANSI with a fixed palette, and prove nothing about real Noa themes, real fonts or screen reader conformance.

[changes.json](changes.json) gives the reason for each change and its verification status by path. [evidence/manifest.json](evidence/manifest.json) covers the contents of the published commit. Check its hashes against the Git blobs of that commit. Absolute paths that remain in the logs record where they were run; you do not need to provide the same paths in another environment.
