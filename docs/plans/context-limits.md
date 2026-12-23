# Continuing work past the context limit

Status: complete (the target and completion criteria were fixed on 2026-12-01, and C1–C4 were confirmed the same day). Not yet checked against the live APIs (see below).

## Limitations before the fix

In long tasks or large repositories, the session becomes permanently unusable once the conversation exceeds the model's context limit.

- Tool results have no overall limit. `read` returns up to 2000 lines but does not limit line length, so reading a minified file with a single 2 MB line puts the whole line into the history. `grep` does not limit the length of matching lines either. Only `bash` (30,000 characters) and exploration summaries have a limit.
- The history is append-only, so once an oversized result is recorded, every retry, `--resume` and subsequent request sends the same oversized request and repeats the same failure.
- Context overflow (Anthropic's 400 `prompt is too long`, 413 `request_too_large` and stop reason `model_context_window_exceeded`, and OpenAI's `context_length_exceeded`) is not distinguished from other 400s and is shown only as `HTTP 400: …`. Neither the cause nor a way to continue is given.
- The API's context compaction handles accumulated history, but it cannot rescue a result that does not fit in a single request, a `--no-compaction` conversation, or huge input passed with `--task-file -`.

## Cause of the barrier

There is no size invariant at the point where tool output enters the history (the agent loop), no failure type that represents context overflow, and no way to move to a new context without breaking the append-only history.

## Target

1. Every tool's result fits within a fixed limit before it enters the history. When `read` or `grep` exceeds the limit, it returns how to read the rest (such as the next `offset`).
2. Context overflow is treated as a dedicated failure: it is not retried, and the cause and the way to continue are shown.
3. A session stopped by context overflow can continue in a new context without changing the original history (`exec --resume <original> --handoff`, or `/handoff` in the REPL). The new conversation starts from a deterministic handoff that summarizes the original request, the operations performed and the last report. This takes the form of the "simple compaction" Anthropic recommends (start the next request from a single summary and do not resend anything before it), and thinking blocks are not carried over.

## Completion criteria

- C1 Reproduction of real use: against a mock server that rejects requests over the limit with a 400 in the same form as Anthropic's, an `exec` that reads a 2 MB single-line file and an `exec` that runs a `grep` returning many long matching lines both finish with exit code 0. Record that before the change the same steps fail, and that `--resume` repeats the same failure.
- C2 Uniform limit: the result of a tool that returns 10 million characters (including tools that are not built in) is at or below the limit in the history and includes a truncation notice. Following the continuation guidance from `read` reaches every line of the file.
- C3 Classification: the 4 kinds of context overflow above are classified as the dedicated failure, the request is sent only once, and the message includes the cause and `--handoff` / `/handoff`. The handling of other 400s and transient failures does not change.
- C4 Recovery: continuing a session that overflowed its context on a huge request with `exec --resume old.jsonl --session new.jsonl --handoff "continue"` gives exit code 0, and the request sent is within the limit and contains the original request (limited in length) and the new request. `old.jsonl` does not change by a single byte, and `new.jsonl` can be used with `--resume`. The same holds for `/handoff` in the REPL. The session list shows sessions with context overflow distinctly.

## Conditions to preserve

The append-only history, loading of existing JSONL sessions, existing tests and `scripts/verify.sh --full`, adding no new dependency, and the existing limits and output formats of `bash` and exploration.

## Unverified assumptions

- The wording of context overflow errors from the live APIs. The implementation follows the publicly documented `prompt is too long` (400), `request_too_large` (413) and OpenAI's `context_length_exceeded`, and treats Anthropic's `input length and max_tokens exceed context limit` the same way. This cannot be checked against the live APIs because no keys are available.
- That the tool result limit of 80,000 characters (roughly 20,000 tokens) does not get in the way of work on models with a 1M context. It was chosen as a size that can hold the 30,000 characters of `bash` and the 4×16,000 characters of exploration.

## Verification method

Run the real binary against a mock server in `bin/noa-code/tests/context_limits.rs` (C1, C3 and C4). The limits and classification are covered by unit tests in each crate (C2 and C3). Finally, run `scripts/verify.sh --full`.

## Results

- Before the change: an `exec` that reads a 2 MB file against the mock server ended with `HTTP 400: … prompt is too long` and exit code 1. Resuming the same session with `--resume` and sending a short request still produced a 2,003,724-byte request and the same failure. The message gave the incorrect guidance that work could continue with a new request or by resuming.
- C1: `reading_and_searching_oversized_files_keeps_the_session_within_the_context` passes (all requests within the limit, exit code 0). The same test was confirmed to fail on the code before the change.
- C2: a unit test in which a tool result of 10 million characters becomes 80,000 characters or fewer, a unit test that reads every line of a 3000-line file by following the guidance from `read`, and a unit test of `grep` with long lines and a large number of matches. The corresponding tests were also confirmed to fail when the limit handling is removed.
- C3: unit tests of the classification for each provider, a test that the agent sends the request only once, and `a_context_overflow_is_sent_once_and_names_the_way_to_continue` (it is not sent on resume either, and the list shows `context full`).
- C4: `a_session_that_outgrew_the_context_continues_after_a_handoff` (the original file is unchanged byte for byte, the request after the handoff is no more than 1/4 of the limit, and the new file can be resumed), and `the_repl_hands_off_to_a_fresh_context_and_logs_it_to_a_new_file` for the REPL.
- `scripts/verify.sh --full` passes.

Unverified: the occurrence and wording of context overflow on the live Anthropic and OpenAI APIs, and the display in a Noa pane.
