# Design decisions for noa-code

A coding agent that runs inside Noa and a working profile for use in the Noa repository live in the same CLI. See the [README](../../README.md) for usage and the [Feature map](../feature-map.md) for how the implementation maps to tests.

## Choose a provider per role

The executor holds the conversation, while the reviewer and explorer run in independent contexts. Claude's signed thinking and OpenAI's encrypted reasoning items cannot be exchanged within the same conversation, so resuming a conversation keeps its provider. A switch made with `/model` applies from the next request and does not rewrite earlier history. Only the diff under review, the original request and the verification results are passed to the reviewer. The explorer is given read tools and its assigned request, and returns a summary to the parent.

History sent to the API is append-only. Provider-specific blocks are also kept without interpretation when saved. Context compaction for long conversations is left to each API, and the compaction block is appended. This preserves the original history, its signatures and the cache prefix match. Anthropic's official SDKs do not include Rust, so both clients use HTTP directly. [Anthropic SDK list](https://platform.claude.com/docs/en/cli-sdks-libraries/overview) [Anthropic threshold compaction](https://platform.claude.com/docs/en/build-with-claude/compaction-threshold) [OpenAI context compaction](https://developers.openai.com/api/docs/guides/compaction)

OpenAI Responses requests use `stream: true` and `store: false`. Delta events are used for display, and the existing decoder builds the history and tool calls from the output of the finalized response. If the connection drops before the end, the request can be retried from the same history. The same receive deadline applies to the reviewer and explorer. [Responses streaming specification](https://developers.openai.com/api/reference/resources/responses/streaming-events)

## Get past transient failures without losing the conversation

Retries happen in the agent loop shared by all providers. Each client classifies failures as `ModelError`, treats 429, 5xx, dropped connections and mid-stream overload as transient failures, and passes on `retry-after`. The loop appends nothing to the history until a response is complete, so the history stays append-only even when a request is resent. Ctrl+C also interrupts while waiting. A failure that exhausts its retries is returned as the result of the turn rather than as an error, leaving the history up to that point with the caller.

## Get past the context limit with a new context

The agent loop uniformly brings tool results within the limit before appending them to the history. Context overflow is classified per provider as `ModelError::ContextOverflow` and `StopReason::ContextExceeded`, and the same history is not resent. Instead of editing the append-only history, `--handoff` and `/handoff` start a new conversation whose first request is a handoff built deterministically from the original conversation. Thinking blocks are not carried over. The target and completion criteria are in [Continuing work past the context limit](context-limits.md).

## Keep the boundary with Noa on its public surface

noa-code does not depend on Noa's crates; it uses OSC 7501, `NOA_RESULT` and `"$NOA_BIN" +ctl`. Noa's `spawn --task` is limited to supported agent types, so exploration workers are started with `spawn -- noa-code exec --task-file …`. The child's credentials are passed over a Unix socket in a temporary directory with restricted permissions. Exploration that creates a worktree is left to Noa's worktree management.

Noa's repository requirements live in the bundled [noa.toml](../../crates/noa-code-noa/profiles/noa.toml). Without changing the app's dependencies or Noa's own settings, the verification commands and protected targets switch when Noa's repository layout is detected. When verification is required, the CLI's exit result also reflects the outcome of the checks.

## Scope of the initial design

The initial design covered one-shot execution and interactive input that leaves its output in the scrollback. Fullscreen display, an MCP client, image input and per-repository required verification were added later. See the [README](../../README.md) for the current launch requirements and settings.

## Remaining acceptance checks

- The Noa pane state and the path using local mock responses of the real API have been confirmed. Also run one round trip of `exec` on Noa with the live Anthropic API, and check the state against the final report.
- Pass a diff from a Claude run to the live OpenAI API and receive structured findings.
- On each of the live Anthropic and OpenAI APIs, resume with the same prefix preserved and confirm that the cache read tokens in `--usage` are greater than 0. The mock API is used to check that the prefix and history match, that the settings for normal conversation and review differ, and that the reported reads and writes are displayed.

Run this in a Noa pane with `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENAI_MODEL` available from the environment. Use a verification environment that does not load personal instructions, skills, hooks or custom API endpoints. The first run disables Jev and is pinned to Anthropic. Use the same pane until the conversation has been resumed, and resume right after the first run finishes. [Anthropic cache lifetime and minimum token count](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)

```sh
cargo build --locked -p noa-code
noa_code_bin="$PWD/target/debug/noa-code"
noa_code_smoke="$(mktemp -d "${TMPDIR:-/tmp}/noa-code-smoke.XXXXXXXX")"
git init -q "$noa_code_smoke/repo"
printf 'items = [1, 2, 3]\n' > "$noa_code_smoke/repo/example.py"
python3 - <<'PY' > "$noa_code_smoke/repo/AGENTS.md"
print("Use only the synthetic files in this fixture. Do not modify them.")
for i in range(400):
    print(f"Synthetic inventory record {i}: warehouse, shelf, package, dispatch, receipt.")
PY
git -C "$noa_code_smoke/repo" add example.py AGENTS.md
git -C "$noa_code_smoke/repo" -c user.name=Smoke -c user.email=smoke@example.invalid \
  -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -qm fixture
printf 'items = [1, 2, 3]\nprint(items[3])\n' > "$noa_code_smoke/repo/example.py"
printf 'Read example.py and identify any out-of-bounds access. Leave the file untouched.\n' > "$noa_code_smoke/task.txt"

NOA_RESULT="$noa_code_smoke/report.txt" "$noa_code_bin" exec --no-auto-route --provider anthropic \
  --cwd "$noa_code_smoke/repo" --trust-project-instructions --permissions read-only --review \
  --session "$noa_code_smoke/session.jsonl" --task-file "$noa_code_smoke/task.txt"

NOA_RESULT="$noa_code_smoke/resumed.txt" "$noa_code_bin" exec \
  --usage --trust-project-instructions --resume "$noa_code_smoke/session.jsonl" "Give the safe indices in one Japanese sentence" \
  2> "$noa_code_smoke/resumed.stderr"

"$noa_code_bin" exec --provider openai --model gpt-6.2-sol \
  --cwd "$noa_code_smoke/repo" --trust-project-instructions --permissions read-only --usage \
  --session "$noa_code_smoke/openai.jsonl" "Check the indices in example.py" \
  2> "$noa_code_smoke/openai-first.stderr"
"$noa_code_bin" exec --usage --trust-project-instructions --resume "$noa_code_smoke/openai.jsonl" \
  "Give the safe indices in one Japanese sentence" 2> "$noa_code_smoke/openai-resumed.stderr"

rg -n 'Review findings|example\.py' "$noa_code_smoke/report.txt"
rg -n '^usage: .*"cache_read_input_tokens":[1-9][0-9]*' "$noa_code_smoke/resumed.stderr"
rg -n '^usage: .*"cache_read_input_tokens":[1-9][0-9]*' "$noa_code_smoke/openai-resumed.stderr"
```

In Noa, check the state transition from running to complete. Confirm that each run ends with exit code 0, that the structured review in `report.txt` includes the out-of-bounds access on line 2 of `example.py`, and that `resumed.txt` records the answer after resuming. The cache check passes if a positive cache read token count appears in the standard error of each resumed provider. When comparing cache costs, apply each model's own rates to input, cache reads, cache writes and output. Subtracting reads and writes from `input_tokens` gives the number of regular input tokens. [Anthropic pricing](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) · [OpenAI pricing](https://developers.openai.com/api/docs/guides/prompt-caching)
