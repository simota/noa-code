# SQI assessment protocol v1

## Fixed scope and aggregation method

- Date fixed: 2026-12-01 (Japan time). Written before any change to product code. This file is an English translation; the fixed Japanese original is the blob at commit `7a02778baf8ca73ad3eed0b96bc242e0c3974d73`.
- Baseline commit: `e384b16feab924bd323ef22c92aaac56f94e9d5b`.
- All 42 retrieved files match their Git blob SHAs, and the root tree matches `3b22f551a523f4e216cf0418c8c237756b1b5710`. The original signed commit object is also reconstructed and its SHA checked.
- Scope: all 7 packages of the Rust workspace, the CLI/TUI, persistence, 2 providers, the tools, the public Noa protocol, the design documents and the verification script. Build outputs, dependency libraries, the contents of Cargo.lock and the user's other work are not to be changed.
- The TUI is an actual front end, so it is assessed under VQI/UXQI. Web, mobile, DOM and LCP/INP/CLS are out of scope. The screens of Noa itself are not implemented in this repository.
- The area weights are 25% each for DQI/AQI/VQI/UXQI. The item weights use the values specified in the request and are not changed.
- Each item is rated with an integer from 0 to 5 in the tables below. The rating is the highest one whose conditions are all met. A 5 requires exceptional cases and independent corroboration. Something not carried out is not treated as "defective".
- Area that can be fully assessed: `Σ(weight×rating/5)`. Area with an E0: a **provisional score**, the total weighted points of the verified items divided by the total weight of those items and multiplied by 100. Zero or an average is never substituted for E0.
- Coverage: the total weight of the items scored with evidence ÷100. The same set of items is used before and after. An SQI that includes a provisional value is also labelled provisional. Rounding is to 1 decimal place, for display only.
- E0 = unverified, E1 = code/screen observation, E2 = reproducible static analysis, automated test or systematic manual test, E3 = measurement or multiple independent sources of evidence. E1 scoring is a provisional expert judgment. Automated PTY operation is not a real-user test.
- No points are added merely for lines of code, number of files, number of dependency edges, amount of decoration or added tests. The evidence is the reproduction and removal of defects and the actual preservation of contracts.

## Fixed environment and tasks

Rust 1.92.0 / Cargo 1.92.0, the same Cargo.lock, Linux x86_64, the same host. After the existing dependencies are fetched, verification runs with `CARGO_NET_OFFLINE=true`. For temporary space, `TMPDIR` points to a writable working directory. API keys are synthetic test values only, and no real API is contacted. The model is a fixed HTTP/SSE mock on localhost.

The primary screens are the rich REPL (80 columns by 24 rows, 60 columns by 16 rows, 44 columns by 12 rows); the supplementary stress condition is 40 columns by 12 rows. Normal ANSI color and `NO_COLOR=1`, `TERM=xterm-256color`, the same ASCII/Japanese fixture. Because the terminal decides fonts and colors, real Noa theme contrast and screen reader conformance are kept separate as unverified. If images rendered from local PTY recordings are used, they are not called screenshots of real Noa.

| ID | Starting condition | Success condition |
|---|---|---|
| T1 | Empty REPL at the fixed widths above | Guidance to submit and to help is shown, and `/help`, `/status` and `/exit` work. 40 columns is a supplementary observation and is not part of the scoring conditions for primary guidance |
| T2 | Multi-line ASCII/Japanese draft, 2 existing history entries | Enter/newline/paste/movement/history recall send the expected string to the mock, and the draft is not lost |
| T3 | Select a discovered skill, then temporarily remove its file | Submission stops, and the draft and selection are kept. On resending after recovery, the skill body is attached exactly once |
| T4 | Valid and invalid JSONL and a nonexistent directory | The session list, numbers and errors can be told apart, and input is still possible after a failure |
| T5 | Temporary API failure/disconnection/permanent failure with tool side effects | Retries, stops and resumes as the existing integration test contract requires, without rerunning completed tools |
| T6 | Completed Text/Opaque/Text response, and the same saved history | All displayed Text is included in the final report in order, and the opaque block and existing history are unchanged |
| T7 | Verifier fixtures for normal, forbidden dependency and parse failure | Inability to run and boundary violations are not shown as success, and a failure to select related tests does not exit successfully |

Representative change scenarios: (S1) new tool = implementation in tools and registration, (S2) added provider = new adapter and CLI wiring, (S3) changed display hint = TUI, (S4) final report consistency = response extraction in agent. Reachability of the implementation files is examined. The effort or productivity of hypothetical changes is not presented as a measured value.

## Rubric by item

### DQI

| Item and weight | 0 | 1 | 2 | 3 | 4 | 5 |
|---|---|---|---|---|---|---|
| Separation of responsibilities 20 | Execution/display/persistence cannot be separated | Reasons to change multiple features are mixed throughout | Boundaries exist, but several concerns cut across them | core/provider/tools/agent/CLI can be identified | Display, storage and communication have clear owners that follow actual reasons to change; no unnecessary layers | 4, plus separation verified through multiple independent changes |
| Cohesion 15 | Purpose of the APIs cannot be determined | Many unrelated public operations | Unrelated utilities/public details repeatedly mixed in | Module purposes and APIs broadly agree | APIs fit their purpose across the whole workspace, without excessive back-and-forth splitting | 4, plus independent review down to the exceptions of every public API |
| Contracts 15 | Normal input/output does not work | Several primary contracts are broken | Types/contracts are vague, with gaps even in normal cases | enums/traits make primary contracts explicit; limited defects in compound responses and similar | Known defects in normal, compound and boundary responses are covered by regressions, and existing public types are preserved | Corroborated through the real API of every provider and storage compatibility |
| Ease of change 15 | A local change requires modifying almost everything | S1–S4 all spread widely | Several scenarios spread into unnecessary layers | The main change points and wiring can be traced | S1–S4 are localized along responsibilities, with no unnecessary spread this time either | Cost/impact confirmed through multiple independent feature extensions |
| Readability 10 | The meaning of control flow/naming cannot be followed | Many ambiguous branches and names | Reading the main path takes repeated guessing | Meaningful names, fmt and a feature map exist | Main and error paths can be followed, and names and explanations match the implementation | Systematic confirmation that new readers understand it as well |
| Testability 15 | Cannot be verified without a real external environment | Almost everything requires a live environment | Mocks exist, but primary failure cases cannot be injected | provider/tool/session can be substituted | Retry timing, failure, interruption and a temporary FS can be injected and the suite can run | Independent contract tests that include a real OS/real provider also hold |
| Invariants/errors 10 | Consistency of history/storage/side effects collapses | Several serious silent failures | State is repeatedly lost on primary errors | Append-only, atomic saving and so on exist, with limited recovery defects | Regressions prevent the known state loss/missing reports targeted this time, and existing invariants are preserved | Confirmed through corruption, contention and fault injection on every OS |

### AQI

| Item and weight | 0 | 1 | 2 | 3 | 4 | 5 |
| Boundaries/dependency direction 20 | Multiple cycles/implementation dependencies in core | Multiple forbidden dependencies | Boundary violations remain | The current graph is sound, but the verifier has gaps/false success | Declared boundaries including both providers are checked, failing closed even on parse failure | 4, plus an independent boundary check of every feature/target |
| Layers/data flow 15 | State owner unknown | Much bidirectional/implicit sharing | Responsibility flows backwards on primary paths | CLI→agent→trait→adapter and the storage path are clear | History owner, sequential/parallel tools and display notifications can be traced and the existing tests hold | Every path corroborated under multiple production conditions |
| Locality of change 15 | Every change spreads everywhere | S1–S4 repeatedly need cross-cutting changes | Unnecessary chains across several boundaries | Responsibilities/affected areas of S1–S4 are explicit | Private helpers and wiring contain the change, preserving the contracts of other layers | Sustained record of independent feature extensions and measured change cost |
| Cross-system contracts/consistency 15 | History/final results normally break | Saving/resuming is corrupted on several paths | Important information is missing in normal cases | Opaque/append-only/JSONL are protected; limited gaps in compound reports | Compound response→final report→resumption confirmed with the same fixture | Confirmed under the same conditions through both live providers/Noa |
| Fault tolerance 10 | Failure loses the whole history/reruns side effects | Several failure paths cannot be recovered | Only partial retry, with unstable recovery | retry/timeout/interruption/storage recovery are implemented | Temporary/permanent failures and recovery of partly run tools confirmed by running against a mock | Fault isolation and recovery time measured with the real API/real Noa |
| Security boundaries 10 | Demonstrated serious leak/boundary crossing | Several serious gaps in defence | Concrete holes recur in basic defences | Private storage, protected paths, environment keys and an OS sandbox exist; partly unverified | Hostile input, secret reflection, boundary crossing and approval paths confirmed on the target OS | Corroborated by an independent security review and on every real OS |
| Observability/operations 10 | Success and failure cannot be told apart | Several important failures go unreported | Logs exist, but primary failures are misreported | retry/tool/verify logs exist; false success is limited to the verifier | Exit status/logs for required check failures are consistent, including related test selection | Independently confirmed through production Noa monitoring and recovery |
| Scalability 5 | Unusable under normal load | Repeated failures under light load | Unbounded elements are a measured bottleneck | Limits/parallel execution work under representative load | CPU/memory/latency measured under increasing load and within limits | Confirmed under real operating load and by independent remeasurement |

Scalability is E0 if representative load conditions cannot be set up in this work. No performance points are given merely for a parallel implementation in the code.

### VQI

| Item and weight | 0 | 1 | 2 | 3 | 4 | 5 |
| Visual hierarchy 20 | Request/response/status cannot be told apart | Several pieces of primary information cannot be found | Only some separation exists | Banner, request, response and final status can be identified | Priority/primary operations are consistent on the fixed screens | Also corroborated by a discovery test with real users |
| Style consistency 20 | Every instance of the same role looks different | Many reversed meanings | Label/spacing mismatches recur | Shared labels/notices exist; some direct output remains | All primary status/command output follows the same convention | Independently confirmed across real themes, including exceptions |
| Text/readability 15 | Basic text cannot be read | ASCII/Japanese widely missing | Ordinary sentences are repeatedly cut off | ASCII/Japanese can be read, with known limitations in complex Unicode | Long text/Japanese/complex Unicode confirmed at the fixed widths | Confirmed through real fonts/magnification/assistive technology |
| Layout 15 | Input/results are off screen and unusable | Permanently broken at primary widths | Several primary areas are cut off | Input window/wrapping work, but supplementary guidance is missing at narrow widths | Input window and guidance to submit/help are kept at 44/60/80 columns | Confirmed through resize/all Unicode/real Noa |
| State visibility 10 | Success/failure cannot be told apart | Several primary states are mistaken | loading/selected/error and similar are repeatedly missing | Text identifies normal, in progress, completed and failed | retry/empty/selected/approval/interrupt are shown consistently | Exceptional states also confirmed with real users/assistive technology |
| Color/contrast 10 | Primary information measured as invisible | Seriously low contrast in several themes | Violations in the basic theme | Primary information in the target themes meets the criteria | Meaning and contrast confirmed in every state, with normal color and without color | Every real Noa theme/independent accessibility assessment |
| Spacing/information density 10 | Information overlaps and operation is impossible | Repeated overlap on primary screens | Overcrowded with long input/output | Scrollback and the input window are separated | Input of up to 6 rows/labels/spacing are orderly at the fixed widths | Also corroborated in long tasks by real users |

Color/contrast is E0 because no terminal with a managed palette or real Noa is available. Conformance to the criteria is not inferred merely from ANSI color names or NO_COLOR support.

### UXQI

| Item and weight | 0 | 1 | 2 | 3 | 4 | 5 |
| Task completion 25 | Primary tasks cannot be carried out | Several ordinary tasks fail | Repeated trouble in normal operation | The main path is usable, with limited defects in the fixed recovery/compound report tasks | The target contracts of T1–T6 confirmed by automated/systematic operation | Also corroborated by real-user success/error rates |
| Discoverability 15 | No entry point to operations | The meaning of many primary operations is unknown | External documentation is frequently the only way | Hints/labels exist; guidance to help is missing at some widths | Submit/help are visible at the 3 primary widths and the command list can be reached | Discovery time/hesitation of first-time users also measured |
| Predictability 15 | The same operation behaves erratically | Several operations do the opposite of what is shown | Repeated inconsistency in editing/history | Enter/newline/history are consistent; limitations in Unicode columns and similar | Every fixed edit/cancel/recovery state is consistent | Exceptions also confirmed with real users/several terminals |
| Feedback 10 | Success/failure/progress is not reported | Several primary states are misreported | Repeatedly missing for failure/asynchronous states | Running/success/failure are shown | Retry count/wait time, tool results and interruption can be confirmed in text | Understanding also confirmed with assistive technology/real users |
| Error prevention/recovery 10 | Errors lose input/history | Several primary errors cannot be recovered from | Recovery repeatedly demands the same input | API retry/draft restoration exist; some selection state is lost | Draft/selection kept on skill failure and submitted correctly after recovery | Successful recovery also confirmed with the real API/real users |
| Accessibility 15 | Cannot be operated with the keyboard alone | Barriers in several primary operations | Keyboard/non-color information repeatedly insufficient | Keyboard/NO_COLOR/plain paths exist; assistive technology unverified | Magnification/focus/Unicode/screen reader systematically confirmed | Independent assistive technology test and confirmation by actual users |
| Perceived performance 10 | Input normally does not respond | Input/display stalls continuously | Repeated waiting in representative tasks | flush/streaming/progress notices work and the fixed operations respond | Input rendering/startup time measured under identical conditions with no regression | Responsiveness also corroborated under real load/with real users |

An accessibility rating of 3 or below is a limited assessment of the implementation and operation, not a claim of WCAG or screen reader conformance. Perceived performance is not rated 4 or above without measurement. Satisfaction, productivity and abandonment rate are not measured.

## Measurement and acceptance decisions

1. Record the original Git state, the hashes of all files, the existing `scripts/verify.sh --full` and `cargo build --locked`. Separate the pass and fail counts of fmt, lint, compilation including types, and unit/HTTP/CLI integration tests. Keep logs of environment setup failures too.
2. Compare dependency boundaries/cycles using the Cargo manifests and the resolved tree. Measure failure propagation in the verifier with an independent temporary Git fixture/mock cargo. Do not confuse mock success with real Rust verification.
3. With the task conditions fixed in a PTY, save ANSI logs/display rows/request bodies. Where possible, compare images under the same terminal rendering conditions. A missing image counts as unverified.
4. Measure startup time repeatedly, alternating the before and after binaries on the same host with the same profile, and report the median, P95 and observed range. A degradation beyond measurement noise puts acceptance on hold until the cause is confirmed. Do not infer high-precision P99, CPU/memory, production API latency or load scaling without measurement.
5. Eliminate failures in existing/added tests. Preserve existing public types, CLI arguments, the JSONL format, the output contract for normal cases, append-only history, permission boundaries and the lockfile. Where a fix supplies something missing because of a bug, state the difference in behaviour.
6. Make changes in independent units: reproduce the regression→make the minimal fix→run the existing verify. Do not accept new dependencies, broad refactoring or changes whose compatibility with the real API is unknown. Defer unverified high-risk changes.
7. Finally, run full verification on the integrated state and score all 29 items against the same criteria. For each item, record the file/screen, the problem, the ratings before and after, the evidence level, the measured values and the unverified scope.

## Candidates and prior priorities

The improvement ranges below are predictions, not results. IPI=`I×C×V/(E×R)`, each from 1 to 5. Serious safety problems take precedence over IPI.

| Candidate | Evidence | Metric/predicted rating change | I/C/V/E/R | IPI | Acceptance policy |
|---|---|---|---|---:|---|
| Multiple Text blocks missing from the final report | Mismatch between agent `last_text` and provider notifications | DQI contracts/invariants, AQI consistency, UXQI tasks: at most +1 rating point per item | 4/4/5/2/2 | 20 | Fix after reproducing normal/resume/opaque preservation |
| False success in the verifier and missing OpenAI boundary | verify does not check the cargo tree exit status; only one provider is checked | AQI boundaries/operations: at most +1 rating point each | 4/4/5/2/1 | 40 | Make the minimum necessary fix to the verifier as a specified, safe quality improvement |
| Selection lost on skill failure | Composer takes it before load | DQI invariants, UXQI recovery/tasks: at most +1 rating point each | 3/4/5/2/1 | 30 | Confirm with a regression that the draft and selection are kept together |
| Missing hints at narrow widths | The end of HELP is simply truncated | VQI layout, UXQI discovery: at most +1 rating point each | 3/3/5/1/1 | 45 | Local change so that guidance fits at every primary width |
| False success for a nonexistent grep root | walker/read failures are ignored | DQI errors: at most +1 rating point | 3/3/5/2/2 | 11.25 | Only if the existing search contract and the target boundary can be additionally verified |
| Abnormal provider index/secret reflection | Candidates: allocation driven by an external value, insufficient redaction of errors inside a 200 | AQI security: predicted range undetermined | 4/3/3/3/3 | 4 | Check the specification and a hostile fixture; defer if the evidence is insufficient |
| Unicode graphemes/stream reading of every file | Width of compound emoji, reading huge files | Undetermined | 3/3/2/4/4 | 1.125 | Defer until an environment can show no degradation for all Unicode/UTF-8/real load |

If the assessment needs a new condition, do not silently change this version; record the reason and a reassessment of both before and after in a separate version.
