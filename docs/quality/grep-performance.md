# Built-in grep performance on large repositories

Record of improvements made on 2026-12-16. The baseline commit is `517ea70`; it is compared with a release binary of the same commit plus the changes to `crates/noa-code-tools/src/search/`. Raw samples are in [evidence/grep-performance](evidence/grep-performance/).

## Performance barrier

`grep`, the exploration tool the model calls most often, uses the built-in search by default (`USE_BUILTIN_RIPGREP` unset). The built-in search walked the tree on 1 thread, read files one at a time, and called `Regex::is_match` **once for every line**. On the Linux kernel (97,292 files, 1.68 GB, 44.6 million lines), 1 search with few matches took 2.3–2.5 seconds, about 8 times as long as `rg` on the same machine. The time grows in proportion to the size of the repository, and beyond 20 seconds (60 seconds on WSL) the call fails with `grep timed out`.

Breakdown (same `ignore`/`regex` crates, warm page cache, 1 thread):

| Step | Time |
|---|---|
| Walk with sorting | 0.19 s |
| Reading all files | 0.40–0.56 s |
| Reading + per-line regex | 1.86–2.24 s |
| Reading + whole-text prefilter + per-line matching on candidate files only | 0.69–1.08 s |

As another candidate, the agent loop's overhead in long conversations was also measured (`scripts/quality/bench_session.py`, 200 tool round trips, 3.5 MB of history). Excluding time waiting for the model, the harness took 2.5–12 ms per round trip, 1.1 s in total, which is less than 1% of actual model response time (several seconds per round trip). Resuming a session took about 50 ms for 3.7 MB, and glob took 75–125 ms over all of Linux. For these reasons, grep was chosen.

## Target and metrics

- **Target scenario:** grep tool calls in large repositories (files_with_matches, content, count, and filtering by path and type).
- **Primary metric:** time until the tool result gets back to the model (from when the loopback model sends the tool_use until it receives the next request with the tool_result).
- **Target:** comparable to `rg` on the same machine under the same conditions (around 0.3 seconds over all of Linux).
- **Constraint metrics:** exact match of the output (including offset, head_limit, output limit, counts and order), CPU time of the whole process, peak RSS, and time on small repositories.
- **Qualities to preserve:** the meaning of per-line matching (`^`, `$`, `\A`, `\z`, `\b`, CRLF, a lone `\r`), exclusion of files that are not UTF-8 and files that contain NUL, .gitignore, read restrictions, and the timeout.

## Changes

`crates/noa-code-tools/src/search/grep.rs`

1. **Whole-text prefilter and jumping to candidate lines.** The same pattern is compiled separately with `multi_line`, `crlf` and `dot_matches_new_line`. A per-line match is also a match of the whole text at the same position. A file with no whole-text match can therefore be skipped. In a file that matches, `find_at` finds the next match position from the start of a line, and only the line containing that position is tested per line as before. Lines before the leftmost match position cannot match. This premise breaks down for `\A`, `\z`, patterns that turn off flags inline (such as `(?-m)`) and `multiline: true`, so those use the previous test of every line.
2. **Parallel search in 2 stages.** Stage 1 reads all files on as many threads as there are available CPUs (up to 16) and counts only the number of matches and displayed lines. It does not keep the text. Stage 2 assembles the results in path order on 1 thread. In content mode, only files that fall within the range of offset and head_limit are reread to build their lines. Paging is still counted by the existing `SearchPage`, unchanged.
3. **Parallel walk.** The parallel walker from `ignore` collects candidate files, which are sorted by a byte string with the separator replaced by `\0`. Names cannot contain NUL, so this order matches the component-by-component comparison of `Path::cmp` and is the same as the previous depth-first order of `sort_by_file_path`. Sorting 97,000 entries takes 119 ms with `Path::cmp` and 12 ms with byte strings.
4. The NUL check was moved after the prefilter. Files that do not affect the result are not scanned in full. Each thread reuses its read buffer.

## Measurement conditions

- Code: release binaries of the baseline `517ea70` (`bin/base`) and after the change (`bin/final`). Both use Rust 1.97.0.
- Environment: Linux 6.18 VM, Intel Xeon 2.30 GHz, 4 logical CPUs, 15 GB RAM.
- Data: a shallow clone of `torvalds/linux` (97,292 files, 1.68 GB), this repository (2,099 files), and a synthetic tree of 13 files.
- Method: `scripts/quality/bench_search.py`. A synthetic loopback model returns 1 grep tool_use to `noa-code exec --permissions read-only --no-compaction`. Each run starts a new process. After 1 warmup run, the before and after binaries were run alternately 10 times each (4 times for cold, dropping the page cache every time). No samples were excluded. CPU and peak RSS are the `wait4` values for the whole process.
- The measurement model writes the response header and body in 1 write and sets `TCP_NODELAY`. When the header and body were written separately, Nagle and delayed ACK caused a false wait of about 40 ms per round trip (described below).

## Before and after

The primary metric is the median ([minimum, maximum]), n=10. The output hashes matched before and after under every condition.

| Repository | Search | Before | After | Ratio |
|---|---|---|---|---|
| Linux (warm) | `spin_lock_irqsave`, count | 2,372 ms [2,311, 2,561] | 314 ms [294, 354] | 7.6× |
| Linux (warm) | `static const struct file_operations \w+ = \{`, content | 2,486 ms [2,435, 2,664] | 327 ms [308, 346] | 7.6× |
| Linux (warm) | `EXPORT_SYMBOL_GPL\(kmalloc`, no matches | 2,287 ms [2,232, 2,310] | 283 ms [273, 319] | 8.1× |
| Linux (warm) | `^#include <linux/(slab\|kernel)\.h>$`, drivers, head_limit 20 | 1,281 ms [1,271, 1,399] | 227 ms [213, 242] | 5.7× |
| Linux (warm) | `e` (matches almost every file) | 851 ms [835, 1,018] | 332 ms [298, 363] | 2.6× |
| Linux (warm) | `todo`, -i, type rust | 243 ms [230, 253] | 77 ms [72, 86] | 3.2× |
| Linux (cold, n=4) | `spin_lock_irqsave`, count | 7,249 ms [6,629, 7,652] | 2,181 ms [2,007, 2,284] | 3.3× |
| Linux (cold, n=4) | file_operations, content | 7,491 ms [7,199, 7,826] | 2,185 ms [2,049, 2,276] | 3.4× |
| noa-code (warm) | `fn \w+_timeout`, content | 47.6 ms [44.1, 50.5] | 14.0 ms [12.9, 15.2] | 3.4× |
| noa-code (warm) | `ToolOutput::rejected` | 39.2 ms [37.0, 48.7] | 10.3 ms [9.7, 12.8] | 3.8× |
| 13 files (warm) | `foo`, count | 1.7 ms [1.6, 1.9] | 3.2 ms [3.0, 3.3] | 0.5× |

On the same machine, `rg -c spin_lock_irqsave` (all of Linux, warm) takes about 0.26–0.30 seconds (shell `time`, whole process).

Constraint metrics (whole process, median):

| Condition | CPU before → after | Peak RSS before → after |
|---|---|---|
| Linux, searches with few matches (4 searches) | 1.87–3.04 s → 1.41–1.67 s (−17 to −45%) | 68–71 MB → 125–149 MB |
| Linux, `e` | 1.41 s → 1.70 s (+21%) | 69 MB → 157 MB |
| Linux, type rust | 0.83 s → 0.84 s | 40 MB → 48 MB |
| Linux cold | 5.6–5.9 s → 4.0–4.1 s | 67–69 MB → 142–143 MB |
| noa-code | 0.14–0.15 s → 0.13–0.14 s | 39 MB → 41–42 MB |
| 13 files | 16 ms → 17 ms | 39 MB → 39 MB |

Measurement limitations: measured on only 1 machine with 4 CPUs. With n=10 (4 for cold), no P99 is given. The load average during measurement was 1.5–2.7. Machines with a different number of CPUs, network file systems, repositories larger than Linux, and macOS were not measured.

## Actual effect and costs

- On a repository the size of Linux, 1 grep goes from about 2.4 seconds to about 0.3 seconds. With a cold cache, about 7.3 seconds becomes about 2.2 seconds. In an exploration that calls grep dozens of times, the wait shrinks from minutes to somewhere over ten seconds.
- Warm-cache throughput rose from about 0.7 GB/s to about 5.4 GB/s. If this rate holds, the amount of data that reaches the 20-second timeout grows from about 13 GB to roughly 100 GB. This is an estimate; trees larger than Linux were not measured.
- On this repository, which is medium-sized, 1 call also goes from about 40 ms to about 12 ms.
- **Costs:** as many threads as there are CPUs run during a search. For searches with few matches, the CPU time of the whole process decreases. For searches that match almost every file, CPU time increases by 21% because of the 2 stages and parallelization. Peak RSS increases by about +80 MB when searching all of Linux. The cause is multiple threads reading adjacent 15–24 MB generated headers at the same time, so the upper bound is roughly the number of threads × the largest file size. On the 13-file tree, starting the parallel walker costs +1.5 ms. The code grew by about 300 lines.

## Verifying correctness and regressions

- Differential check: 52 patterns (CRLF, a lone `\r`, `\A`, `\z`, `(?-m)`, `(?s)`, `\s` spanning lines, files that are not UTF-8, NUL, empty files, offset and head_limit, context, `-o`, multiline, count, glob, type, specifying a single file, and the path order boundaries `a.txt`/`a-x.txt`/`a b/`/`a/b.txt`/`a/b/`). On a synthetic tree, the outputs of the baseline and changed binaries matched exactly. The 10 searches on real repositories above also matched.
- During development, this differential check found a defect in the 2-stage assembly, where line retrieval was shifted by the number of lines skipped by offset; it was fixed.
- Added tests (`crates/noa-code-tools/src/tests/search_tools.rs`): a test that compares a lone `\r` and turning off flags inline with per-line matching, and a test on 305 files that checks path order, offset and head_limit crossing files, count, and files containing NUL. The latter was confirmed to fail when the defect above, or sorting by unmodified byte strings, is introduced deliberately.
- `cargo test -p noa-code-tools`: all but 1 passed. The failing test, `zsh_commands_are_parsed_after_the_zshrc_snapshot_is_applied`, fails because this environment has no `/bin/zsh`, and it also fails on the baseline commit.
- `scripts/verify.sh`: format, suppressions, boundaries and lint passed. The `noa-code` tests in `related` fail because of variables in this managed environment such as `CLAUDE_CODE_*`, `ANTHROPIC_BASE_URL` and `GIT_CONFIG_*`. The baseline and the change were compared in the same environment by switching with `git stash`. The 44 failures in `--bin noa-code` are the same list, and both stopped at the same 2 launch tests. In `--test model_failures --test session_workflow`, `plugins::monitors::plugin_monitors_follow_the_interactive_session_and_skill_triggers` failed once, only after the change. This failure depends on process exit timing, and the test passes 5/5 times on its own.

## How to reproduce

```sh
cargo build --release -p noa-code
cp target/release/noa-code /tmp/after
git stash && cargo build --release -p noa-code && cp target/release/noa-code /tmp/before && git stash pop
git clone --depth 1 https://github.com/torvalds/linux.git /tmp/linux
python3 scripts/quality/bench_search.py --binary /tmp/before --binary /tmp/after \
  --cwd /tmp/linux --tool grep --runs 10 --warmups 1 \
  --input '{"pattern":"spin_lock_irqsave","output_mode":"count"}' --output /tmp/grep.json
```

For a cold cache, run as root with `--drop-caches --warmups 0`. When `outputs_equal` is `false`, the performance values must not be compared. Measure the harness overhead of long conversations with `python3 scripts/quality/bench_session.py --binary /tmp/after --output /tmp/session.json --steps 200`.

## Rejected and deferred hypotheses

- **A wait of about 40 ms per round trip (rejected):** in the first `bench_session.py`, 84% of the total time for 200 round trips looked like "waiting for the harness". The wait was 9.7 s even though CPU time was only 1.4 s. The measurement server wrote the header and body separately, so Nagle and delayed ACK combined; after that was fixed, a round trip took 2.5–12 ms.
- **Keeping read buffers increases RSS (rejected):** releasing the buffer every time still gave a peak RSS of 158 MB versus 147 MB, within the range of variation. The cause is reading huge files at the same time, so this mitigation was not adopted.
- **The +1.5 ms on small trees (deferred):** the size of a tree is not known until it is walked. Whether switching from a sequential to a parallel walk has an effect worth its complexity has not been measured.

## Working rules

| Observed problem | When it applies | What to do differently next time | How to check the effect | Status |
|---|---|---|---|---|
| Nagle on the measurement server produced a false bottleneck | When measuring wait time over loopback | Write the response in 1 write and set `TCP_NODELAY`. If wall-clock time greatly exceeds CPU time, suspect the measuring instrument first | Confirm that the wait per round trip goes from 46 ms to 2.5 ms before and after the fix | Adopted |
| A defect in the 2-stage design got past the existing unit tests | Optimizations that should not change the output | Right after implementing, compare the output of the old and new binaries on boundary conditions and real data before measuring performance. Turn any defect found into a test that fails when the defect is deliberately restored | Confirmed that the differential check detected the offset defect and that the added test fails with the deliberate defect | Adopted |
| After parallelization, the remaining sequential work (119 ms of sorting with `Path::cmp`) became dominant | After parallelizing | Break down the remaining sequential part with a small benchmark and check its share | Replacing the sort saved 30–50 ms | Adopted |
| The guess about the cause of the RSS was wrong | When mitigating a resource cost | Check the data behind the cause first (such as the distribution of file sizes). Revert mitigations that have no effect | RSS did not change before and after releasing buffers, and that change was reverted | Adopted |
| It took time to decide whether test failures came from variables in the managed environment | When running all tests in a managed environment | Read `docs/quality/reproduce.md` first, and compare the baseline and the change in the same environment with `git stash`. Do not share `CARGO_TARGET_DIR` between worktrees | Whether 1 comparison yields the difference between the failure lists next time | On trial |

## Remaining constraints and next candidates

- Environments other than the 1 machine with 4 CPUs (machines with many CPUs, macOS, network file systems) have not been measured.
- The +21% CPU for searches that match almost every file and the increase in peak RSS remain. For environments with tight memory limits, consider capping the amount read at the same time.
- glob (75–125 ms over all of Linux) was out of scope this time.
- When resuming this work, build the baseline and changed binaries with the steps in this document, and confirm `outputs_equal: true` and a median of around 0.3 seconds on 1 warm Linux search before continuing.
