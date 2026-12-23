# SQI baseline before the changes

Criteria: the [fixed protocol](sqi-protocol.md). Fixed before any product code change. Target commit `e384b16feab924bd323ef22c92aaac56f94e9d5b`, protocol SHA-256 `7c0d76be2bc88f9a7a4031c4760f54d0c9e126647b0f0d2b99c9803195b24674` (the hash of the Japanese original at commit `7a02778baf8ca73ad3eed0b96bc242e0c3974d73`).

## State before the changes

Before fetching, the work area had no existing checkout and no uncommitted change. All 42 files were fetched with the GitHub plugin, and every blob, the root tree and the signed commit object were checked against the original SHAs. A work branch separate from main is used. Cargo.lock, external dependencies and generated files are not changed.

Technology: Rust edition 2024, minimum Rust version 1.92, a Cargo workspace of 7 packages. The provider, agent and tools use the traits/enums in core, and the CLI does the assembly. Noa integration is through OSC 7501, NOA_RESULT and +ctl. The interactive UI is a scrollback-style TUI built on crossterm and unicode-width. There are no web or mobile screens.

The normal workspace dependencies across all 7 manifests have 10 edges, 0 cycles, a longest path of 2 edges and 0 current violations of the declared boundaries. No generated code or external library is subject to change. The snapshot has no CI workflow.

## Existing verification results

Official Rust 1.92.0 was installed on the same host, and only the dependencies in the existing Cargo.lock were fetched; offline from then on. `cargo fmt --all --check`, clippy `-D warnings`, the existing boundary check, the check that forbids suppressions and `cargo build --locked -p noa-code` pass. Type checking includes clippy's compilation of the whole workspace/all-targets.

The existing Rust tests give **65 passed, 2 failed, 0 ignored, 67 in total**. They include 4 CLI integration tests and 3 Anthropic HTTP tests. The failures come with the environment constraints below and exist before any product change.

| Failing test | Observation | Constraint |
|---|---|---|
| `profile::tests::activates_only_for_noa_layout_and_reads_bundled_commands` | NotFound when WorkerFiles creates `/tmp/noa-code-*` | The execution sandbox has no `/tmp`. Setting TMPDIR does not affect the hard-coded /tmp |
| `tests::sandbox_modes_and_approved_retry` | The command cannot start with workspace-write | The Landlock ABI query returns -1/errno38 ENOSYS. The sandbox backend cannot be verified on a real system |

The first compilation also recorded a failure to create temporary files because /tmp was absent. Setting TMPDIR to the work area resolved compilation. The 2 tests above are not deleted or skipped, and the exit status of full verify is recorded as 1. OS protection is not weakened to make the tests pass.

## Independent quality-gate tests

Contract tests under 18 conditions, with the verification script copied unchanged into a temporary Git fixture and only Cargo explicitly mocked: **10 conforming, 8 nonconforming, 0 execution errors**. These are not real Rust tests.

The 8 conditions with a false success: all forward queries fail, the core query fails, core→tools, OpenAI→tools, OpenAI→Anthropic, the reverse-dependency query fails, another package succeeds after the reverse-dependency query for an earlier package fails, and an invalid VERIFY_BASE. Of the 18 conditions, 3 are normal cases and 15 are negative cases. False successes are 8/15 of the negative cases. Several conditions measure the same kind of gap in the checks, so these are not 8 independent product incidents.

## UI observations through a PTY

8 conditions, 4 fixed sizes × color on/off, with 19 observations each. In total **138/152 satisfied, 14 not satisfied**.

- After a skill fails to load, restoring the file and resending does not attach the selected skill: 0/8 succeed. The draft itself is kept 8/8, and nothing is sent to the model on failure, also 8/8.
- Initial `/help` hint: 2/2 at 80 columns, 0/6 at 60/44/40 columns. Limited to the main widths 80/60/44, it is 2/6.
- The other 17 observations are satisfied 136/136: commands, session list/error recovery, a normal skill, multi-line Japanese, history recall, exit, NO_COLOR.
- 32 requests to the fixed mock on localhost. 0 requests to a real API. These are observations of automated operation, not real users' completion rate.
- ANSI logs and frames with output offsets are saved. The limited VT reconstruction is distinguished from a real Noa screen.

## Scores before the changes

| Area/item | Weight | Rating | Evidence | Uncertainty |
|---|---:|---:|---|---|
| DQI Separation of responsibilities | 20 | 4 | E1: full survey of the responsibilities owned by core/provider/agent/tools/Noa/CLI | Maintenance cost across multiple real extensions not measured |
| DQI Cohesion | 15 | 4 | E1: the traits/APIs and the functions of each module fit their purpose | No comprehension test with independent developers |
| DQI Interface and contract clarity | 15 | 3 | E1/E2: typed contracts and HTTP tests; agent last_text returns only the last Text | Additional regressions for composite reports are still to be run |
| DQI Ease of change and extension | 15 | 4 | E1: S1–S4 are localized to responsibilities and wiring | The effort of hypothetical scenarios is not measured |
| DQI Readability and understandability | 10 | 4 | E1/E2: feature map, naming, fmt/clippy pass | No test with first-time readers |
| DQI Testability | 15 | 3 | E2: mock/time/FS substitution available, 65 passes, 2 failures from OS prerequisites | The full suite does not pass on this host |
| DQI Invariants and error handling | 10 | 3 | E2: history/resume tests hold; loss of the skill selection reproduced in a PTY | Races and the OS as a whole unverified |
| AQI Boundaries and dependency direction | 20 | 3 | E2: 0 cycles/0 violations, quality gate 10/18 | Not every feature/target combination |
| AQI Layering and data flow | 15 | 4 | E1/E2: append/log/Observer, serial side effects and parallel reads | Live paths unverified |
| AQI Locality of change | 15 | 4 | E1: responsibilities and dependency paths of S1–S4 | Effort for new features not measured |
| AQI Cross-system contracts and consistency | 15 | 3 | E1/E2: tests of saving/restoring opaque blocks; missing text in composite final reports | Live on both providers/Noa unverified |
| AQI Fault tolerance | 10 | 4 | E2: 4 CLI integration tests for retry/permanent failure/disconnection/resume pass | Recovery time from production failures not measured |
| AQI Security boundaries | 10 | 3 | E1/E2: private sessions/protected paths/environment removal; sandbox test constraint | Remaining candidates: abnormal index, reflected errors, real OS boundaries |
| AQI Observability and operations | 10 | 3 | E2: verify/retry notifications present; false success in the verifier reproduced | No monitoring in real Noa |
| AQI Scalability | 5 | Unverified | E0: no representative load conditions | CPU/memory/latency under load not measured |
| VQI Visual hierarchy | 20 | 4 | E1/E2: banner/request/response/state checked in a PTY | No discovery test with real users |
| VQI Style consistency | 20 | 3 | E1: labels/notices are shared; commands are displayed directly | No systematic design tokens |
| VQI Text and readability | 15 | 3 | E2: multi-line Japanese under 8 conditions; complex Unicode widths remain | ZWJ/all fonts unverified |
| VQI Layout | 15 | 3 | E2: /help missing at 44/60 columns; input wrapping works | Resizing in real Noa unverified |
| VQI State visibility | 10 | 4 | E1/E2: retry/empty/selected/error/interrupt expressed in text | No check that real users understand every state |
| VQI Color and contrast | 10 | Unverified | E0: no real terminal palette | Conformance is not inferred from ANSI color names or NO_COLOR |
| VQI Spacing and information density | 10 | 4 | E1/E2: input of at most 6 lines, scrollback and fixed widths observed | No extended use by real users |
| UXQI Task completion | 25 | 3 | E2: the main paths work but skill recovery fails | Not real users' completion rate |
| UXQI Discoverability | 15 | 3 | E2: hints at the main widths 2/6 | First-time discovery time not measured |
| UXQI Predictability | 15 | 3 | E2: Enter/newline/history preserved; constraints on Unicode columns | Grapheme operations unverified |
| UXQI Feedback | 10 | 4 | E1/E2: Running/Ready/Retrying/error/wait information | Understanding with assistive technology unverified |
| UXQI Error prevention and recovery | 10 | 3 | E2: draft kept 8/8, skill selection kept 0/8 | No recovery test with real APIs/users |
| UXQI Accessibility | 15 | 3 | E1/E2: keyboard/NO_COLOR/plain; labels that do not rely on color | Screen readers and full Unicode unverified |
| UXQI Perceived performance | 10 | 3 | E1/E2: flush/streaming and response to fixed input | No prior time measurement, no subjective user data |

| Index | Baseline value | Coverage | Status |
|---|---:|---:|---|
| DQI | 72.0 | 100% | Includes E1 expert assessment |
| AQI | 68.4 | 95% | Provisional value; scalability unverified |
| VQI | 68.9 | 90% | Provisional value; color/contrast unverified |
| UXQI | 62.0 | 100% | Assessment of the implementation/automated operation. Not an assessment by real users |
| SQI | 67.8 | 96.25% of all item weights | Provisional value. Not a measured physical quantity |

Additional evidence obtained later under the same conditions applies to both before and after. We do not fill unverified items with 0 points or exclude assessment targets in order to lower the baseline.
