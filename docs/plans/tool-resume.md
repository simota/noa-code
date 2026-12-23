# Resuming work from tool execution after a forced termination

## Why this target was chosen

`noa-code` investigates, edits and verifies in Noa and in ordinary terminals. Handoff at the context limit meets its [existing completion criteria](context-limits.md). The diff at the start of work and the completion verdict can also be saved in the session. The comparison below is from when this work started; the behaviour after the fix is described in [Verification results](#verification-results).

| Barrier | Value and constraint removed | Evidence and how to demonstrate it | Work and risks |
|---|---|---|---|
| A forced termination loses even the results of tools that had finished | Long tasks with editing and verification can continue across processes. Reduces double execution and unnecessary re-investigation | `Agent::run_from` first saves results only after every tool in a set has run. Forcibly terminate the real CLI during the second command, then check the next model request against the writes to files | Touches both scheduling and JSONL. Verify save failures, old logs and the ordering of parallel work |
| Enforcing required verification for completion in repositories other than Noa | Extends use to other projects and lets the success report reflect whether the verification commands passed | `Profile::detect` and the creation of the CLI's `Verify` are limited to the bundled Noa profile. The exit code of the real CLI can be checked in any repository | Needs a design for where verification commands are specified, their permissions, and their settings on resume |
| Acceptance checks with the live APIs and Noa | Allows a judgment on compatibility in the deployment environment | The [design decisions](noa-code-harness.md) contain steps for checking live models, the cache and panes. The environment at the time had neither API's key nor a Noa pane | Can be investigated with synthetic data, but needs an environment where the live APIs and Noa are available |

The first barrier occurs regardless of provider or profile, and leaves only the effects of the operations in the working tree. Being able to continue saved work safely takes priority.

## Limitations before the fix and their cause

If the process ends partway through a response that makes several tool calls, the last saved conversation message is the assistant response containing those calls. On resume, every call gets the same "effect unknown" result. Operations that completed, operations cut off after they started, and operations still waiting cannot be told apart.

## Target and completion criteria

When a saved session is resumed in another process, it carries over the finalized tool results, tells the model the state of each remaining operation, and can continue the work.

- **C1** Even if the real CLI is forcibly terminated during the second command of a serial batch, the output and outcome of the command that completed first go into the next model request, the second is marked as effect unknown, and the third as not run. The CLI does not rerun the commands in this batch, and the continuation with the mock model ends with exit code 0.
- **C2** When forking from the same state, every byte of the original file matches. Resuming in the same original file with a partially written tail also preserves the C1 results, and the conversation saved after resuming can be opened again.
- **C3** In both normal runs and resumes, the pairing and order of calls and results and the append-only history sent to the model are preserved. In a parallel batch, other results are saved without waiting for earlier calls to complete. The log is identical whether recorded from the start or saved later with `/save`, and old logs can be resumed with the existing safe-side handling.
- **C4** The next request is sent only after results are finalized. A call whose start record could not be saved is not run, and after a failure to save a result the next serial call is not started. An inconsistent complete line is an error. Existing permissions and Ctrl+C behaviour are preserved, and all verification passes.

Records are appended to the existing JSONL, and both providers are given a single tool result message arranged in call order. The side effects of the commands themselves are not part of the same transaction as the session. Without a completion record, noa-code does not assert whether a command ran, and tells the model to inspect the working tree before retrying.

The design assumptions are that child commands may outlive the process after it stops, and that synced records can be read back from the complete lines already saved. A parallel batch records its starts together, so a call with no result is treated as effect unknown. When parallel tools complete in a different order in independent runs, the physical order of the JSONL changes. The restored conversation is always in call order.

## Verification order

1. Connect the real CLI to a mock model, detect the start of a command through a file, and forcibly terminate it. Before the change, the output of the completed first command is predicted to be lost.
2. Save the start of tool execution and the results as records separate from the conversation itself, and assemble the results on both resume and fork. In a parallel batch, save in completion order and arrange in call order when sending to the model.
3. Check success of the same reproduction, synchronous write failures, parallel results arriving in reverse order, old logs and deferred saving. Finally, run `scripts/verify.sh --full`.

## Verification results

- **C1 and C2** `a_killed_process_preserves_completed_tool_results_on_resume_and_fork` detected that, before the change, the results of commands that had already run were lost on resume. After the change, it passed forced termination, a partially written tail, forking, and resuming from the same file against the Anthropic mock server. The bytes of the fork source and the number of times the real commands ran were checked.
- **C3** `a_parallel_result_is_saved_before_the_first_call_finishes` confirmed that the failure of a later tool is saved first and that results are returned to the model in call order. Call IDs, reasoning items and the output format for success and failure were also confirmed against the OpenAI mock server. Resuming old JSONL, and the byte-for-byte match between initial and deferred saving with the real CLI, also passed.
- **C4** Confirmed that a serial batch does not advance when recording fails, and that inconsistent complete lines are rejected. With Ctrl+C on a real PTY, the result of the running command was kept, commands not yet run were skipped, and the next request was accepted. `scripts/verify.sh --full`, a workspace build with Rust 1.92.0, and the existing PTY regressions at terminal widths of 40, 60 and 80 columns passed.

## Improving the working guidelines

The observed problem was that even operations that the working tree showed had run looked undetermined in the model input on resume. From now on, when changing persistence or parallel execution, check the next model input and the side effects that actually occurred before and after the stopping point, in addition to the exit code. For parallel work, hold the first operation on the test side and confirm that later results are saved first. Applying this procedure to the parallel batch here, and changing an isolated copy to receive results in call order, the regression test detected a save delay that the normal-completion test could not distinguish.
