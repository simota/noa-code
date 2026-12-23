# noa-code quality improvement report

Assessment date: 2026-12-01 (Japan time)

**Five improvements were implemented, and the SQI under the fixed rubric went from 67.8 → 74.8, an improvement of about 7.0 points.** We examined all 7 packages, the CLI/TUI, saving and resuming, providers, tools, Noa integration and the verification script, and limited the changes to defects that could be reproduced.

Rust tests went from **65 passed and 2 failed → 75 passed and 2 failed**. There are no new failures, but the 2 that depend on the OS environment, present before the changes, are not resolved. We therefore do not conclude that all verification passes, that nothing degrades in any environment, or that the work can be merged. These are changes for review, with full verification on the target OS and checks against real Noa and the real APIs still outstanding.

The SQI is our own rating scale, not a physical quantity or a measure of real users' satisfaction. Assessment coverage is a weighted average of **96.25%**. Load scaling in AQI and contrast in real themes in VQI are unverified, so the overall value is also treated as provisional.

## A. Summary of improvements

### Scope examined and existing structure

The baseline is [`e384b16feab924bd323ef22c92aaac56f94e9d5b`](https://github.com/simota/noa-code/commit/e384b16feab924bd323ef22c92aaac56f94e9d5b). The Git blobs of the 42 fetched files, the root tree and the original commit object were checked against each other. There was no existing checkout and no uncommitted change when work started. We worked on a separate branch and did not change generated files, external dependencies, Cargo.lock or the user's other work.

The technology is a Cargo workspace on Rust 2024 / Rust 1.92 or newer. The interactive screen is a terminal UI built on crossterm and is included in the scope of VQI and UXQI. Web and mobile screens, the DOM, and browser LCP/INP/CLS are out of scope.

| Module | Main responsibility | Boundaries and findings |
|---|---|---|
| `noa-code-core` | Types and contracts such as `Block`, `Message`, `ModelClient` and `Tool` | No normal dependency within the workspace. Handles provider-specific information as opaque blocks |
| `noa-code-agent` | Running models and tools, history, retries, saving and resuming, review/explore | Uses the contracts in core. Designed so that history is append-only and completed side effects are not run again |
| `noa-code-tools` | Search, reading, editing and commands; profiles and the sandbox | Responsible for file permissions and protected paths. Errors at the search starting point were not distinguished |
| `noa-code-anthropic` | Anthropic HTTP/SSE, thinking and cache, compaction | Depends only on core. Has HTTP mocks and tests of error cases |
| `noa-code-openai` | Responses API, reasoning replay, compaction | Depends only on core. The boundary check in the verification script was asymmetric |
| `noa-code-noa` | OSC 7501, `NOA_RESULT`, `+ctl`, workers | Integrates through public protocols without depending on Noa's internal crates. Not checked in a real pane |
| `bin/noa-code` | CLI arguments, runtime assembly, TUI, profiles, review, workers | Separates screen state from task execution. Defects in narrow-width guidance and in recovering the skill selection |

At run time the CLI assembles the provider, tools and observer, and the agent communicates and runs tools through the traits in core. The owners of history appends, JSONL saving and notifications can be traced, and the existing division was broadly sound. Normal workspace dependencies are **7 packages, 10 edges, 0 cycles and a maximum depth of 2**. There is no reason to rearrange this structure substantially, and no public interface or layer was added. [Dependency baseline](evidence/dependencies-before.json), [final calculation](evidence/sqi-calculation.json), [feature map](../feature-map.md)

Locality of change was also checked with the 4 scenarios fixed in advance. The main point of change is tools plus registration for a new tool, an adapter plus CLI assembly for a new provider, the TUI for display hints, and the extraction code inside agent for the final report. This assesses how far a change reaches in the code; it is not a measurement of future development effort.

### Improvements implemented

| Improvement | Problem and fix | Effect confirmed | Contracts preserved |
|---|---|---|---|
| Complete final reports | Extraction that returned only the last Text block now concatenates every Text in order. Shared by normal completion and resuming after a save | The 2 report paths for Text/Opaque/Text went from missing text to correct | Opaque blocks, the byte sequence of saved JSONL, the history prefix, single/empty responses, no model call for a completed session |
| Propagating quality-check failures | Failures of `cargo tree`, related-package selection and Git comparison are no longer treated as success. Checks the boundaries of core and both providers. The forbidden-text check also distinguishes an execution error from no match | Under the 18 fixed conditions, conforming cases 10→18 and false successes 8→0. Execution errors in the forbidden-text check confirmed by a supplementary regression | Normal full/related-package/docs-only behaviour, violation detection, logs and aggregated failures |
| Clearer search errors | An explicit grep root that does not exist changed from a successful "no matches" result to a tool error | The regression that reproduces a missing root passes | Normal single-file search, handling of invalid UTF-8, the limit of 500 results, output format |
| Finding help on narrow terminals | Uses a short hint at 44/60 columns showing send, newline and `/help`. `/help` itself lists every shortcut | Guidance across the 3 main widths × color on/off 2/6→6/6. The omitted Ctrl+J and history descriptions are also reachable | The existing 80-column hint, key bindings, commands, guidance in approval/question dialogs |
| Recovering from a skill load failure | The selection is no longer consumed before the skill is loaded; it is consumed only on success | Selected skill kept when resending after recovery 0/8→8/8 | On failure, the draft is kept and nothing is sent to the model; on success, the skill is attached only 1 time; normal sending afterwards |

The implementation is in [agent](../../crates/noa-code-agent/src/lib.rs), [tools](../../crates/noa-code-tools/src/lib.rs), the [TUI](../../bin/noa-code/src/tui.rs) and [verify](../../scripts/verify.sh). The reproduction before the changes is in the [contract test log](evidence/contracts-before.log); the results after them are in the [Rust log](evidence/rust-after.log), [terminal operations](evidence/ui-after.json) and [gate evidence](evidence/gates-after.json).

No new product dependency, public type, JSONL schema, CLI argument or provider API format was added or changed. The intended behaviour differences are the completed final report, the distinct error for a missing search root, failure when a check cannot run, and the UI guidance and selection retention. For the output contract of normal cases affected by the fixes, we state the extent confirmed by regression tests.

### Priorities and adoption decisions

The IPI was calculated in advance and saved in the [fixed protocol](sqi-protocol.md). The expected difference is a prediction of at most +1 rating point for each affected item, and the indices below are not measured effects either.

| Candidate | I/C/V/E/R | IPI | Decision |
|---|---|---:|---|
| Guidance at narrow widths | 3/3/5/1/1 | 45 | Adopted: it hinders finding operations and can be verified at fixed widths |
| False success in the verifier | 4/4/5/2/1 | 40 | Adopted as a priority: it undermines the very judgement of whether a change is safe |
| Lost skill selection | 3/4/5/2/1 | 30 | Adopted: the input-recovery defect can be reproduced and the state change is local |
| Multiple Text blocks missing from the report | 4/4/5/2/2 | 20 | Adopted: it affects the completeness of results |
| Nonexistent grep root | 3/3/5/2/2 | 11.25 | Adopted: boundary regressions and local performance of normal search could be compared |
| Possible abnormal provider index / secrets reflected in errors | 4/3/3/3/3 | 4 | Needs further verification with hostile fixtures, the specification and safety boundaries. Not added to the scope of these fixes |
| Changes to Unicode graphemes and whole-file reading | 3/3/2/4/4 | 1.125 | Deferred: not enough material to show no degradation across all editing boundaries, huge files and real load |

We did not redesign the whole TUI, add a design-token layer or new abstractions, split into microservices, or add dependencies. The current separation of responsibilities is broadly good, and we could not identify a concrete defect that further structural change would solve.

## B. Quality score comparison

The assessment items, weights, concrete conditions for 0–5, representative tasks, terminal conditions and adoption conditions were fixed before scoring. The SHA-256 of the [protocol](sqi-protocol.md) is `7c0d76be2bc88f9a7a4031c4760f54d0c9e126647b0f0d2b99c9803195b24674`; this is the hash of the Japanese original at commit `7a02778baf8ca73ad3eed0b96bc242e0c3974d73`. In the history too, the commits of the protocol and the [baseline](sqi-baseline.md) precede the product changes.

| Index | Before | After | Difference | Verdict | Assessment coverage | Evidence |
|---|---:|---:|---:|---|---:|---|
| DQI: design quality | 72.0 | 77.0 | +5.0 pt | Improved | 100% | E1/E2. Responsibilities and ease of future change are expert assessments |
| AQI: architecture quality | 68.4 | 77.9 | +9.5 pt | Improved, provisional | 95% | E1/E2/E3. Load scaling is E0 |
| VQI: visual design quality | 68.9 | 72.2 | +3.3 pt | Improved, provisional | 90% | E1/E2. Contrast in real themes is E0 |
| UXQI: UI/UX quality | 62.0 | 72.0 | +10.0 pt | Improved | 100% | E2. Assessment of the implementation and automated operation; no real-user testing |
| **SQI: overall quality** | **67.8** | **74.8** | **+7.0 pt** | **Improved, provisional** | **96.25%** | **4 areas at 25% each** |

Unverified items are not filled in with 0 points. Following the method set in advance, the weighted points of the scored items were normalized by the total weight of those items. For AQI the weighted points **65→74** are divided by 95%, and for VQI **62→65** by 90%. The unrounded overall values are **67.8274853801→74.7792397661, a difference of 6.9517543860**. Differences in the table were calculated from unrounded values and then rounded to 1 decimal place.

100% coverage in an area does not mean that every environment and every user was verified. It means that every defined item has evidence for its score; the unverified extent of each item remains separately. E1 is a provisional expert assessment, E2 a reproducible static, automated or systematic check, and E3 a measurement or multiple independent pieces of evidence. The independent review was also done by AI and is not real-user testing.

## C. Detailed score breakdown

"Weighted difference" in the tables below is **item weight × rating difference ÷ 5**. For AQI and VQI, the difference in the area value is further divided by 0.95 and 0.90 respectively. The problem, evidence, measured values, assessment method, verification status and uncertainty for all 29 items are recorded in [sqi-scores.json](sqi-scores.json). Ratings are integers, and totals are calculated without rounding.

### DQI: software design quality

| Item | Weight | Rating before | Rating after | Weighted difference | Evidence |
|---|---:|---:|---:|---:|---|
| Separation of responsibilities | 20 | 4 | 4 | 0 | E1: responsibilities owned by all 7 packages. No public type or new layer added |
| Cohesion | 15 | 4 | 4 | 0 | E1: purpose and public API match. No points for a higher number of divisions |
| Interface and contract clarity | 15 | 3 | 4 | +3 | E2: multiple Text blocks in agent; the 2 report paths, normal and JSONL resume, 0/2→2/2 |
| Ease of change and extension | 15 | 4 | 4 | 0 | E1: the fixed S1–S4 and these changes are localized along responsibilities |
| Readability and understandability | 10 | 4 | 4 | 0 | E2: fmt/clippy, feature map, and the name `response_text`, which fits its meaning |
| Testability | 15 | 3 | 3 | 0 | E2: mocks, FS and time can be substituted. The full suite still fails on the 2 tests with OS prerequisites |
| Invariants and error handling | 10 | 3 | 4 | +2 | E2: selection kept 0/8→8/8, search-start errors, opaque blocks/history/saved bytes preserved |
| **Total** | **100** | **72.0/100** | **77.0/100** | **+5.0** |  |

### AQI: architecture quality

| Item | Weight | Rating before | Rating after | Weighted difference | Evidence |
|---|---:|---:|---:|---:|---|
| Boundaries and dependency direction | 20 | 3 | 4 | +4 | E2→E3: cycles and current violations stay at 0. Constraints on both providers/core and analysis failures are detected and independently rechecked |
| Layering and data flow | 15 | 4 | 4 | 0 | E2: CLI→agent→trait→adapter and the order of history/notifications/side effects preserved |
| Locality of change | 15 | 4 | 4 | 0 | E1: the owning module is clear for the 4 scenarios and each fix |
| Cross-system contracts and consistency | 15 | 3 | 4 | +3 | E2: composite response→final report→resume after a save confirmed with the same fixture |
| Fault tolerance | 10 | 4 | 4 | 0 | E2: the 4 CLI integration tests for temporary/permanent failure, disconnection and resuming pass both before and after |
| Security boundaries | 10 | 3 | 3 | 0 | E2: private saving, protected paths and environment removal preserved. Constraints on the OS sandbox remain |
| Observability and operations | 10 | 3 | 4 | +2 | E2→E3: failures of required checks, failures selecting the related scope and execution errors in the forbidden-text search are reported as failures |
| Scalability | 5 | Unverified | Unverified | — | E0: CPU, memory and latency under representative load not measured |
| **Verified total** | **95** | **68.4/100** | **77.9/100** | **+9/0.95 = +9.47** | Provisional value |

### VQI: visual design quality

| Item | Weight | Rating before | Rating after | Weighted difference | Evidence |
|---|---:|---:|---:|---:|---|
| Visual hierarchy | 20 | 4 | 4 | 0 | E2: labels for the banner, request, response and state checked under fixed terminal conditions |
| Style consistency | 20 | 3 | 3 | 0 | E1: shared labels/notices used alongside direct output. No points for creating a new design system |
| Text and readability | 15 | 3 | 3 | 0 | E2: multi-line Japanese preserved under 8 conditions. Constraints on complex Unicode and terminal fonts remain |
| Layout | 15 | 3 | 4 | +3 | E2: guidance for send and `/help` at 80/60/44 columns × color on/off 2/6→6/6 |
| State visibility | 10 | 4 | 4 | 0 | E2: processing, retrying, empty, selected and error are distinguished by text |
| Color and contrast | 10 | Unverified | Unverified | — | E0: colors in real Noa/terminal themes not measured |
| Spacing and information density | 10 | 4 | 4 | 0 | E2: input of at most 6 lines is separated from scrollback; checked at fixed widths |
| **Verified total** | **90** | **68.9/100** | **72.2/100** | **+3/0.90 = +3.33** | Provisional value |

### UXQI: UI/UX quality

| Item | Weight | Rating before | Rating after | Weighted difference | Evidence |
|---|---:|---:|---:|---:|---|
| Task completion | 25 | 3 | 4 | +5 | E2: the contracts in scope for T1–T6, skill recovery and composite reports confirmed |
| Discoverability | 15 | 3 | 4 | +3 | E2: guidance at the main widths 6/6; supplementary check of all shortcuts in `/help` 4/4 |
| Predictability | 15 | 3 | 3 | 0 | E2: Enter/newline/history preserved. Constraints on Unicode display columns and graphemes remain |
| Feedback | 10 | 4 | 4 | 0 | E2: display of retry count/wait time, tool results, interruption and so on preserved |
| Error prevention and recovery | 10 | 3 | 4 | +2 | E2: draft and selection kept together. Nothing is sent on failure, and the skill is attached 1 time after recovery |
| Accessibility | 15 | 3 | 3 | 0 | E2: keyboard, NO_COLOR and plain paths. Assistive technology and full Unicode unverified |
| Perceived performance | 10 | 3 | 3 | 0 | E2: responds to the fixed operations. Startup/grep measured, but input rendering delay not measured |
| **Total** | **100** | **62.0/100** | **72.0/100** | **+10.0** | Not a real-user measurement |

No item is rated 5. We did not give full marks to items without support from the real APIs, a real Noa, real users, assistive technology or load conditions. No points were given for the amount of change or the number of tests added.

## D. Objective improvement measures

### Function, structure and terminal operation

| Area | Measure and scope | Before | After | Interpretation |
|---|---|---:|---:|---|
| Design/contracts | Multiple Text blocks on normal completion and on resuming after a save, 2 regression conditions | 0/2 | 2/2 | The missing final report text is fixed. Saved history is the same |
| Architecture | Cyclic dependencies in the normal workspace | 0 | 0 | Structure preserved. Not a guarantee for every target/feature |
| Architecture | Dependency edges/maximum depth in the normal workspace | 10 / 2 | 10 / 2 | Not changed for the sake of reducing the number |
| Operations | 18 verifier contract conditions fixed in advance | 10/18 | 18/18 | Tests of the verifier itself with a mock Cargo |
| Operations | False successes in the 15 negative cases above | 8/15 | 0/15 | Does not mean 8 independent incidents |
| UI | 8 fixed terminal conditions × 19 observations | 138/152 | 150/152 | Same denominator. 0 previously satisfied items got worse |
| UI | Observations at the main 80/60/44 columns × color on/off | 104/114 | 114/114 | 40 columns was treated separately from the start, as a supplementary condition |
| Design | Initial help guidance at the main widths | 2/6 | 6/6 | Keeps the way in at a readable position |
| UI/UX | Selection kept after recovering from a skill failure | 0/8 | 8/8 | The selection is no longer lost when resending |
| UI/UX | The other 17 observations × 8 conditions | 136/136 | 136/136 | Commands, session recovery, Japanese, history, exit, NO_COLOR and so on |
| Supplementary UI | The `/help` response at narrow widths lists every shortcut | 0/4 | 4/4 | Not mixed into the fixed 152 observations |
| QA | Rust tests passed/failed/ignored | 65/2/0 | 75/2/0 | 10 new passes, the same 2 environment-dependent failures |

Evidence: [contracts before the changes](evidence/contracts-before.log), gates [before](evidence/gates-before.json) and [after](evidence/gates-after.json), UI [before](evidence/ui-before.json) and [after](evidence/ui-after.json), [supplementary help check](evidence/help-check.json), [QA totals](evidence/validation.json). Execution errors in the forbidden-text check are kept as a supplementary case separate from the 18 fixed ones, [before the change](evidence/gates-suppression-before.json) and [after the change](evidence/gates-suppression-after.json).

The 2 observations still unsatisfied across all 8 conditions are the hidden initial hint at 40 columns × color on/off, the same as before the changes. We do not remove them and report success under every condition. Real users' completion rate, error rate, completion time and satisfaction were not measured.

### Screen comparison

The images below are **recorded PTY ANSI output redrawn with the same font and palette**. They are not screenshots of real Noa. They compare 44 columns × 12 lines right after startup, to check where the guidance is placed. Images with a fixed palette are not used as evidence of contrast in real themes. [Drawing conditions](screenshots/README.md)

| Before | After |
|---|---|
| ![44 columns, PTY redraw before the changes](screenshots/before-44x12-color.png) | ![44 columns, PTY redraw after the changes](screenshots/after-44x12-color.png) |
| ![NO_COLOR, PTY redraw before the changes](screenshots/before-44x12-no-color.png) | ![NO_COLOR, PTY redraw after the changes](screenshots/after-44x12-no-color.png) |

The 80-column images [before](screenshots/before-80x24-color.png) and [after](screenshots/after-80x24-color.png) are also saved. Checking the images is not treated as an automatic verdict of accessibility conformance.

### Performance comparison

Release binaries with the same Rust 1.92.0 / Cargo.lock / host were compared. In each scenario, each binary was warmed up 5 times and **60 pairs were measured, alternating AB/BA**. The measurement runs from process start to exit and output collection, and no sample other than the warm-ups was excluded. grep is a round trip with a fixed model on localhost, the same files and the same search results, and does not include the latency of a real API. [All samples and totals](evidence/performance.json)

| Measure | Before | After | Difference |
|---|---:|---:|---:|
| `--help` median | 2.435 ms | 2.278 ms | −0.157 ms |
| `--help` P95 | 5.132 ms | 5.282 ms | +0.151 ms |
| `--help` IQR | 0.629 ms | 0.662 ms | +0.033 ms |
| grep round trip, median | 4.381 ms | 4.145 ms | −0.236 ms |
| grep round trip, P95 | 7.297 ms | 6.705 ms | −0.592 ms |
| grep round trip, IQR | 0.541 ms | 0.751 ms | +0.210 ms |
| release binary | 12,721,296 bytes | 12,722,096 bytes | +800 bytes (+0.00629%) |

The stdout/stderr hashes and search results matched before and after. The descriptive 95% intervals from bootstrapping the median paired difference 5,000 times are **[−0.349, +0.010] ms** for help and **[−0.290, +0.078] ms** for grep. Both include 0, so we do not conclude that it became faster. Nor do we hide that the P95 of help rose by about 0.15 ms; it is shown alongside the spread of the samples.

This short local test detected no clear speed difference. It is neither a strict equivalence test of non-degradation nor a guarantee of production performance. The binary grew by 800 bytes. CPU, memory, I/O, P99, sustained load and input rendering delay in the real TUI were not measured. Cold-build and incremental-build times were taken under different conditions, so they are not used as before/after performance improvements.

## E. Changed files

Product behaviour changed in 3 Rust files and the verification script. The audit and reproduction material is not built into the product's execution path. The purpose, compatibility and verification status for every path are saved in the [ledger of changed files](changes.json).

| File | Content and purpose | Indices affected | Expected effect / verified effect | Compatibility and regressions |
|---|---|---|---|---|
| `crates/noa-code-agent/src/lib.rs` | Private extraction helper, 3 report regressions | DQI/AQI/UXQI | Prevent missing text in composite responses / complete reports on normal completion and resume, and history saving, confirmed | Public types, JSONL and opaque blocks preserved. 3 added tests pass |
| `crates/noa-code-tools/src/lib.rs` | Metadata check of the search starting root, 3 regressions | DQI/UXQI | Prevent a false "no matches" / a missing root is an error | Normal output, non-UTF-8 and the limit of 500 results preserved. 3 added tests pass |
| `bin/noa-code/src/tui.rs` | Hints by width, complete help, selection consumed only on success, 4 regressions | DQI/VQI/UXQI | Keep guidance and recovery state / guidance 6/6, selection kept 8/8 | Keys/commands/approval dialogs preserved. 4 added tests pass, PTY comparison |
| `scripts/verify.sh` | Symmetric boundaries; failures of analysis, comparison and the forbidden-text check propagate | AQI | Prevent false success / the 18 fixed conditions and the supplementary regression hold | Normal full/related/docs-only and detection of existing violations preserved |
| `scripts/tests/verify_gate_regressions.py` | Contract tests with a temporary Git repository and a mock Cargo | AQI | Reproduce the verifier's error cases / before and after compared under fixed conditions | Counted separately from the product's test results. Does not disable tests |
| `scripts/quality/sqi.py` | Weighted totals for the 29 items and the normal workspace graph | All areas | Reproduce the score calculation / JSON and reported values match | No product dependency. Run explicitly with Python 3.11 or newer |
| `scripts/quality/pty_ui_audit.py` | Observer with the same input, mock and terminal sizes | VQI/UXQI | Check operation states before and after / the same 152 observations reproduced | Uses a dedicated fixture only. Not real users or a real Noa |
| `scripts/quality/bench_cli.py` | Alternating measurement of 2 release binaries, output contract check | Non-degradation check | Separate run time from spread / raw samples, hashes and CIs saved | No real API. Existing binaries are specified explicitly |
| `scripts/quality/replay_terminal.cjs`, `render_terminal.py` | Visualises saved ANSI | VQI | View before and after under the same conditions / 6 images checked | Optional tool for drawing evidence. Adds no product Cargo dependency |
| `README.md`, `docs/feature-map.md` | Adds ways in to the assessment, reproduction and regressions | DQI/AQI | Maintainers can reach the evidence and reproduction steps | No change in runtime behaviour; link targets checked |
| Scores, reports, evidence and images in `docs/quality/` | Fixed conditions, before/after values, logs, remaining risks | All areas | Separate inference from verification / arithmetic and evidence independently reviewed | Generates no product code/lock. Every path is listed in the change ledger |

## F. Quality assurance results

| Verification | Before | After | What the verdict covers |
|---|---|---|---|
| `cargo fmt --all --check` | Pass | Pass | Formatting preserved |
| suppressions / boundaries | Pass | Pass | Forbidden text and normal dependencies in the real repo. Error cases are in separate mock tests |
| `cargo clippy --workspace --all-targets -- -D warnings` | Pass | Pass | No lint disabled |
| `cargo check --workspace --all-targets --locked` | Pass | Pass | Same toolchain and lock |
| debug / release build | Pass / pass | Pass / pass | Same toolchain, no product dependency added |
| Full Rust suite | 65 passed, 2 failed | 75 passed, 2 failed | 0 ignored, 10 added tests pass, 0 new failures |
| CLI model-failure integration | 4/4 passed | 4/4 passed | Included in the full Rust suite. Not counted twice |
| Anthropic HTTP integration | 3/3 passed | 3/3 passed | Included in the full Rust suite. Not the real API |
| End-to-end terminal operation | 138/152 satisfied | 150/152 satisfied | Real binary + PTY + fixed loopback mock |
| Accessibility | Limited check | Limited check | Keyboard, NO_COLOR, Japanese input, plain path. No guarantee of conformance |
| Performance | Comparison of 60 release pairs | Same conditions | No clear speed difference detected. Input delay, CPU, memory and so on unverified |
| Exit status of full verify | 1 | 1 | Keeps the 2 existing environment-dependent failures below |

The 10 added Rust regressions are 3 for reports, 3 for search and 4 for the TUI. For defects whose failure could be reproduced before the change, a red→green record is kept. We also confirmed that normal cases, empty responses, opaque blocks, save compatibility, limits, dialogs and help are preserved.

| Failing test | Observed cause | Treatment this time |
|---|---|---|
| `profile::tests::activates_only_for_noa_layout_and_reads_bundled_commands` | The managed sandbox has no `/tmp`, and creating the worker's fixed `/tmp/noa-code-*` fails with NotFound | Same failure as before the changes. We do not delete or skip the test or change the product's OS prerequisites |
| `tests::sandbox_modes_and_approved_retry` | The Landlock ABI query returns `-1 / errno 38 (ENOSYS)`. The command cannot start | Same failure as before the changes. We do not weaken the protection boundary to make it pass |

Temporary space for the compiler was provided by setting a writable `TMPDIR`, but that does not remove the fixed use of `/tmp` in the product or the Landlock syscall constraint. The basis for classifying the failures as environment-dependent is that the same tests fail before and after the changes, plus direct observation of the environment. This work has not proved that they pass on a supported OS. [Log before the changes](evidence/rust-before.log), [log after the changes](evidence/rust-after.log), [verification metadata](evidence/validation.json)

Cross-review found that the keys dropped from the first shortened hint were not described in `/help` either, so a complete list of operations was added. The final scoring review also reproduced a false success on execution errors in the forbidden-text check, which was fixed. We did not change the original scoring criteria to avoid these findings.

## G. Remaining risks and next checks

1. **The full suite needs to pass on the target OS.** Run `scripts/verify.sh --full` on Linux with `/tmp` and the required Landlock, and on a supported macOS. The present result does not mean the merge gate passed.
2. **The real APIs and Noa panes are unverified.** Acceptance checks are needed for real requests to both providers, replay of thinking/reasoning, and Noa's state, approvals, workers and `NOA_RESULT`. Do not conclude production compatibility from mock success.
3. **Accessibility limits remain.** Contrast in real themes, screen readers, magnification, resizing a real terminal, complex Unicode/ZWJ emoji and the display column when moving up and down need further checks. The initial hint remains hidden at 40 columns, as before.
4. **Not every grep error is solved.** Walker/read failures after traversal starts and TOCTOU after the metadata check are out of scope this time. Changing the existing behaviour of returning the readable part requires deciding the contract for partial results and errors first.
5. **Candidates for hardening against external input and secrets remain.** Allocation caused by an abnormal SSE index and secrets reflected in errors within HTTP 200 are candidates that need additional hostile fixtures and a check of the specification. There is no evidence that an actual leak or abuse occurred. Do not mix in unverified provider changes.
6. **Load and resource usage are unverified.** Measure CPU/memory/I/O for whole-file reads, long histories, concurrent workers and huge search targets. Do not score scalability from measurements of startup and a small grep fixture.
7. **The verifier covers normal dependencies and existing naming conventions.** Every feature/target combination, classification of new provider names and future package shapes need further verification. The current snapshot has no CI workflow, and the added Python regressions are run explicitly following the reproduction steps.
8. **E1 subjectivity and assessment by real users remain.** Separation of responsibilities, cohesion, locality of change and style consistency include documented expert judgement. First-time users' discovery time, long tasks, operating errors, satisfaction and productivity are to be measured in future user tests.

Fixes for the reproducible local defects are complete, and further changes need evidence from a real OS, Noa, the providers, assistive technology and load environments, so the work ends within this scope. The remaining unverified matters are not offset by the overall score; they are kept as conditions needed for the next adoption decision.

## Where to find the evidence and reproduction steps

- [Rubric of 29 items fixed in advance](sqi-protocol.md)
- [Baseline before the changes](sqi-baseline.md)
- [Assessment and uncertainty by item](sqi-scores.json)
- [Machine-calculated scores and dependency graph](evidence/sqi-calculation.json)
- [Verification results and unverified conditions](evidence/validation.json)
- [Performance comparison including raw samples](evidence/performance.json)
- [Reproduction steps](reproduce.md)
- [Ledger of all changed files](changes.json)
