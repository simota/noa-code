# noa-code

A coding agent for Noa. It runs in Noa panes on macOS and in terminals on macOS and Linux.

noa-code is an independent, unofficial project. It is not affiliated with, endorsed by or sponsored by Anthropic or OpenAI. It reads some Claude Code settings and `CLAUDE_CODE_*` environment variables for compatibility only. Claude and Claude Code are trademarks of Anthropic; other product names belong to their respective owners.

## Getting started

Build with Rust 1.92 or newer. Set the API key of the provider you use in an environment variable or in the user configuration file. Setting `TYPESAFE_API_KEY` enables [automatic model selection with Jev](#automatic-model-selection-with-jev). Without automatic selection, the default executor is Claude Opus 5.5 (`claude-opus-5-5`).

The configuration file is `~/.config/noa-code/env`. If `XDG_CONFIG_HOME` is set to an absolute path, `noa-code/env` under that path is used. Create it as a regular file that you own with permissions `0600`, and write whichever of `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `TYPESAFE_API_KEY` you use, one per line, in `KEY=value` form. Blank lines and lines starting with `#` are skipped as comments. `export` and quotation marks are not needed, and values undergo no variable expansion or command execution.

If the same key is in the environment, the environment variable takes precedence, and an explicitly empty value is an error. Keys read from the file are not added to the environment of child processes. Models and endpoint URLs are still configured with environment variables.

```sh
./scripts/install.sh
noa-code --version
noa-code exec "List the crates and explain their roles"
noa-code
```

`noa-code` starts an interactive session. `noa-code "request"` sends the first request and then continues the conversation. `noa-code -p "request"` writes the final response to standard output and exits; it also accepts piped input.

`noa-code -p --output-format json "request"` returns the response, the session ID and the usage reported in this run as JSON. `--output-format stream-json --verbose` prints conversation events one per line, and adding `--include-partial-messages` also delivers text while it is being generated.

With `noa-code -p --json-schema '{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]}' --output-format json "Count the items"`, you can read an answer validated against JSON Schema Draft 7 from `structured_output`.

`noa-code -p --input-format stream-json --output-format stream-json --verbose` reads standard input one line at a time in the form `{"type":"user","message":{"role":"user","content":"request"}}`. While standard input stays open, you can receive the result of each request and send the next request to the same conversation. With `--replay-user-messages`, accepted requests are also printed. A `control_request` whose `request.subtype` is `interrupt` interrupts the turn that is responding. Setting `request.cancel_queued` to `true` also cancels waiting requests and returns their UUIDs in `cancelled` of the acknowledgement.

If `message.content` is an array, `text` blocks and `image` blocks can be included in the same request. For an image, set `source.type` to `base64`, `source.media_type` to the MIME type of PNG, JPEG, GIF or WebP, and `source.data` to the Base64 data. Images are saved in the conversation history and carried over after a resume.

`noa-code -p "request" --tools Read,Glob` narrows the tools the model can use. `--tools ""` disables tools, and `--tools default` uses the default set. `--disallowedTools Bash` excludes the specified tool.

Clone the repository before running the installer. The default destination is the Cargo install location (normally `~/.cargo/bin`). To install elsewhere, run `./scripts/install.sh --root "$HOME/.local"` and add its `bin` directory to `PATH`.

Normally, the executor consults `AGENTS.md` and `CLAUDE.md` as project material when needed. To review their content and apply it as higher-level instructions, start with `noa-code --trust-project-instructions "request"`. From the root of the Git repository down to the launch directory, `CLAUDE.md`, `.claude/CLAUDE.md` and `CLAUDE.local.md` at each level are read in order. If none of those files exists, `AGENTS.md` and `.claude/AGENTS.md` are used. Outside Git, only the working directory is considered. The combined body text is limited to 128 KiB. The Noa-specific profile reads the documents it specifies, and exploration workers treat project documents as reference material.

Your personal `~/.claude/CLAUDE.md` is read at startup and applied before trusted project instructions. If `CLAUDE_CONFIG_DIR` is set, `CLAUDE.md` in that directory is used. Personal instructions also have a 128 KiB limit, and resuming a session uses the saved content. `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1` disables automatic loading into new contexts. To rebuild the context from a session that already has saved instructions, specify `--handoff`.

`--setting-sources user,project,local` selects where settings, instructions and custom skills are loaded from. The default is all three. `--setting-sources ""` disables automatic loading. If saved instructions fall outside the selected sources, start a new context with `--handoff`.

Personal settings use `~/.noa-code/settings.json`; if it does not exist, `~/.claude/settings.json` is read. The contents of the two are not merged. If `CLAUDE_CONFIG_DIR` specifies another directory, `settings.json` in that directory is used.

The model and reasoning effort of a new Claude session are overridden in this order: personal settings, then `.claude/settings.json` in the working directory, then `.claude/settings.local.json`. `--settings ./settings.json` or `--settings '{"model":"sonnet","effortLevel":"low"}'` overrides them for this run only.

When continuing a session that contains trusted instructions, specifying `--trust-project-instructions` together with `--resume` reuses the instructions as saved. When starting a new context with `--resume <file> --handoff`, you can choose again whether to trust standing instructions.

`exec` takes one task, returns the result and exits. `--task-file` reads a multi-line request. `--task-file -` reads from standard input, so you can use a command's output directly as the request, as in `cargo test 2>&1 | noa-code exec --task-file -`. In that case, questions and approvals from the terminal are unavailable. `--cwd` specifies the working directory.

On the interactive screen of `repl`, responses and tool logs flow in the upper part, and you can edit the next request in the `Input` area at the bottom. If you type an ordinary request during a run and press Enter, `Queued:` is displayed and the request waits to be sent. To keep it as a draft, do not press Enter; check it after the turn ends and then send it. Questions and approvals from the agent are answered in the `Reply` area. Responses and tool logs stay in the terminal's scrollback.

While you edit a draft, the input area is overwritten without being cleared. In fullscreen mode, only the changed lines of the conversation are updated. If the terminal display becomes corrupted, press Ctrl+L to redraw the screen.

On the normal interactive screen, `You` marks the start of a request and `●` the start of an answer. Operations available during a run are shown below the input area. `read`, `grep` and `glob` show their result together with the target: `✓` for success, or `✗` and the reason for failure. When `glob` finds more than 100 files, the displayed and total counts are shown as `100 of 103 files`. For command execution and file changes, `▸` also shows the target at the start.

The state of the current turn is shown at the upper right of the input area. `▶ RUNNING` means running, `○ IDLE` waiting for the next request, and `◇ WAITING` waiting for a reply or approval. `■ STOPPED` means processing stopped because of an interruption, an error, a reached limit or a similar cause.

In fullscreen mode, when the target and result of a successful tool fit, the running line is updated so that both are on one line. On failure, the target and the reason are shown on separate lines. Clicking `[+]` expands the arguments and the result together.

In color display, the Markdown of an answer is formatted while it is being generated. Headings and bold text are emphasized, and the wrapping of lists and tables is aligned. Code blocks are set off with ruled lines, and the symbols inside them are shown as is. The saved conversation and the Markdown export use the original text.

With `USE_BUILTIN_RIPGREP=0`, `grep` uses the system `rg` and returns results in path order. The built-in search is used when there are read restrictions, or when search conditions, such as a pattern that includes a directory, cannot be handled with the same meaning. Both shorten long matching lines and say so at the end when results were omitted because of the output limit.

On a color terminal, the workspace, permissions, model and save state are shown together at startup. If the width allows, a command guide appears alongside. In fullscreen mode with mouse operation enabled, clicking `/diff`, `/model` or `/status` shown below an empty input area enters that command, and Enter runs it.

When the model reports its input token count, `Context` and the conversation's usage percentage are shown next to the cost, depending on the display width. The percentage is based on the automatic compaction threshold if there is one, and otherwise on the model's context limit. At 75% or more it turns the warning color, and at 90% or more the error color; the number is still visible when color is disabled.

In fullscreen mode, with a width of at least 120 columns and a conversation area of at least 15 rows, session statistics open on the right once usage is obtained. They show the model, the number of requests, cumulative tokens, the latest cache read, context usage, and added and deleted lines. Opening `/diff` shows the diff in the same place.

Responses wrap at word boundaries to fit the terminal width (between characters for Japanese), and headings, lists, quotations, inline code, emphasis and tables enclosed in `|` at both ends are formatted for display. Code blocks are shown in a different color with their delimiter lines kept. Setting `NO_COLOR` leaves the symbols as they are. During work, the hint line below the input area shows the current activity, such as waiting for the model's response, running a tool or retrying, and the elapsed time. In color display, if the width allows, it is also shown on the top edge of the input area. At the end of a turn, the time taken is shown; on failure, a summary of the cause and the next action to take are shown. For approvals, only `yes` or `y` grants permission, in upper or lower case, and the result is shown as `Approved` or `Declined`.

While waiting for input, the status line shows the state of the previous turn, the execution permissions and the model. If the terminal has room, it also shows the save state, the selected skill, the token count and cache read rate reported in the latest executor model response, the working directory and the Git branch. `/status` shows the full path and model name.

Interactive terminals show a line such as `Jev standard 128ms → claude-sonnet-5-5 · Σ 12.3k in 803 out · ~$0.0327 · API 3.8s`, depending on the display area. From the left, these are the initial classification and its duration, the selected model, the session's cumulative input and output tokens, the estimated cost and the cumulative API response time. If the classification result could not be used, `fallback` is shown. The classification history is not saved in the session file.

The input count includes cached tokens. When the width is narrow, `↑` is input and `↓` is output. The cost is an estimate based on recorded usage and available pricing, and does not include the cost of Jev classification. If some pricing is unknown, `+` is appended to the amount that could be totaled; if no amount can be calculated, `Cost n/a` is shown. The `routing` and `cost` fields are also available in a custom status line.

Typing `/` in the input area of an interactive terminal shows command name candidates. For example, typing `/sk` and pressing Tab switches to `/skill`, and pressing it again switches to `/skills`. Enter runs the command.

Enter sends, and Alt+Enter or Ctrl+J inserts a newline. Multi-line paste is supported, and ↑↓ moves by on-screen rows, including wrapped ones. Pressing ↑ on the first row recalls the input history. For a long draft, the displayed range is shown as in `Rows 5–10 of 10`. `/help` lists operations by purpose, `/help save` shows how to use an individual command, and `/help keys` lists the editing keys. `/exit`, or Ctrl+D or Ctrl+C pressed twice on an empty input area, quits. `repl --plain` and piped input use a line prompt.

Pressing Ctrl+C while `repl` is running in a terminal interrupts the turn. The initial Jev classification and waits for a model response are cut off. If a tool is running, its result is recorded before returning to the input area, and tool calls that have not started yet are skipped.

`skills/<name>/SKILL.md` and `commands/<name>.md` are read from `~/.claude` and the project's `.claude`. `CLAUDE_CONFIG_DIR` changes the location of personal settings. When skills share a name, the personal one takes precedence. When a legacy command and a skill share a name, the skill takes precedence. Run one with `/name arguments`; `noa-code -p "/name arguments"` also works. `/skills` shows the list, and `/skill <name>` selects the skill for the next request. `/skill -` clears the selection. The arguments are substituted for `$ARGUMENTS`, `$ARGUMENTS[0]`, `$0` and so on in the skill body.

With `--disable-slash-commands`, slash commands and custom skills are disabled for that session, and input such as `/clear` is also sent as request text. An interactive session can be ended with EOF.

`/compact [what to emphasize in the summary]` creates a summary of the conversation within the same session. From the next request on, the summary and the messages after it are passed to the model, and the conversation before compaction also remains in the saved session. A saved session can also be compacted with `noa-code -p -r <ID> "/compact emphasize test results"`.

`/context` shows the number of messages remaining in the current conversation and the token usage most recently reported by the model. `/context all` also shows the cache breakdown, instruction files and summary size. `noa-code -p -r <ID> "/context all"` inspects a saved session without sending an additional request to the model.

`/btw question` answers with reference to the main conversation and tool results. Answering a side question runs no tools, and the question and answer do not enter the main history or the saved file. In an interactive terminal, you can send a side question with Enter even while the main conversation is responding, and cancel only the side question with Esc. Sending `/btw` alone shows the latest answer again.

`/copy` sends the latest answer, and `/copy 2` the one before it, to the clipboard of a supported terminal. If the answer contains code blocks or quotations, a selection screen opens. Choose an item with ↑↓ or Tab and copy it with Enter. Pressing `w` and entering a path saves the selected part to a new file.

`/model sonnet` switches the model from the next request on. `/effort high` changes the reasoning effort, and `/effort status` shows the value in effect. Omitting the argument opens a selection screen in an interactive terminal. Confirming with `s` applies the choice to the current session only. For Claude, confirming the model or reasoning effort with Enter also saves it to the user settings. Changes made with `-p` and the reasoning effort `max` apply to the current session.

Register a stdio MCP server with `noa-code mcp add <name> -- <command> [arguments...]`, and check its state with `/mcp` or `noa-code mcp list`. Servers can also be specified with `--mcp-config <file or JSON>`. With `--strict-mcp-config`, only that specification is loaded. To use a shared `.mcp.json`, approve starting the server interactively, or specify it in `enabledMcpjsonServers` in the user settings or `--settings`. `--allowedTools 'mcp__<server name>__*'` allows tool calls to that server in advance.

Register a remote server with `noa-code mcp add --transport http <name> <URL>`. For a legacy SSE server, you can specify `--transport sse`. Request headers are specified with `--header 'Name: value'`, or with `headers` in a JSON configuration. Values in a JSON configuration can use `${variable_name}`.

`MCP_DISCOVERY_CACHE=1` caches the tool lists of HTTP and SSE servers. Servers with `headersHelper`, an OAuth configuration or saved OAuth state are excluded. The save time `seen` is in Unix milliseconds, and elapsed time is truncated to whole seconds.

- Past `MCP_DISCOVERY_CACHE_TTL_S` (default 900 seconds), the cache is shown while it is refreshed in the background. This applies up to the expiry limit in the next item.
- Past `MCP_DISCOVERY_CACHE_MAX_STALE_S` (default 14,400 seconds, maximum 7 days), or when refresh failures reach `MCP_DISCOVERY_CACHE_STRIKES` (default 1, minimum 1), the cache is not used on the next load. A successful refresh resets the failure count. Each value is a non-negative integer, and a value that cannot be parsed falls back to the default.

To use OpenAI, set `OPENAI_API_KEY`. The default model is `gpt-6.2-sol`, which can be changed with `OPENAI_MODEL`.

Text returned by an OpenAI executor is displayed as it is received. Tools are run and the conversation history is appended only after the end of the response is confirmed. If the connection drops midway, text already displayed may be displayed again on retry. The executor and the reviewer keep waiting for a response beyond 300 seconds as long as data keeps arriving. If the response headers or the next data do not arrive for 300 seconds, it is a communication failure. The explorer has a separate deadline of 300 seconds for its whole task. With compatible endpoints that return JSON all at once, the text is displayed after it has been received in full.

```sh
noa-code exec --provider openai "Explain the structure of this repository"
noa-code exec --review "Implement and verify the change"
```

`--review` passes the request, the diff and the verification results to an independent reviewer. The base of the diff is `HEAD` at the start of each turn (an empty tree before the first commit). Tracked changes that existed at the start, changes committed during the run and later uncommitted changes are covered if they remain in the working tree after verification. Files that remain untracked are included if they were added during the turn. The profile's suppression warnings use the same diff.

In turns started with automatic review or the suppression check enabled, the base tree and the names of files untracked at the start are recorded in the session. Continuing the same request with `exec --resume <session> --review` also includes changes committed before the stop in the review. If you specify a new request, or resume an old session that has no base, a base corresponding to the working tree at that point is taken. If the saved base tree has been lost from Git, automatic review is reported as failed. An untracked file whose leading JSONL header exactly matches that of the conversation being saved is excluded from the automatic checks as a copy of that conversation. The file name and location do not matter.

The default reviewer is OpenAI. It can be changed with `--review-provider` and `--review-model`. The explorer normally uses the same provider and model as the executor at a low reasoning effort, and can be changed with `--explore-provider` and `--explore-model`.

`noa-code exec --provider anthropic --review --review-fix --review-provider openai "Implement the change"` returns OpenAI's review findings to Claude with file names and line numbers, and Claude attempts fixes within the scope of the original request and permissions. Models can also be specified explicitly for each role. With `--review` alone, the run ends after reporting the findings.

`--review-fix` attempts at most two fixes in one run. Each time, it verifies again if required verification is configured, takes a new diff from the same base as at the start of the turn, and reviews again. It completes when there are no more findings. If the limit is reached, it reports the remaining findings and exits with failure; if verification or the repeat review fails, it reports the reason and the latest unverified findings and exits with failure. The additional model calls incur charges.

To use Astra or Fable, specify the model explicitly for the role with `--model`, `--review-model` or `--explore-model`. If `OPENAI_MODEL` or the Jev routing configuration contains one of these models, automatic selection uses the normal model. To continue work in a saved Astra or Fable session, specify the saved model with `--model` together with `--resume`. Server-side model fallback in the Claude API is disabled.

In the repeat review of `--review-fix`, the previous findings are passed to the reviewer as `previous_findings` together with the latest diff and verification results, to check for unresolved problems and new defects. If the same path and finding text are returned again, even with a different line number, the executor is asked to reproduce the problem, investigate why the previous fix did not work, and provide a different fix and a corresponding regression test.

## Automatic model selection with Jev

In new conversations with automatic selection enabled, Jev takes precedence over `model` in personal settings. To use the model in personal settings, specify `--no-auto-route`. If a model is specified in project settings or with `--settings`, that specification takes precedence.

When `TYPESAFE_API_KEY` is set, the first request text of a new conversation is by default sent to [TypeSafe Jev](https://docs.typesafe.ai/primitives/choice), and the execution model is chosen from the load of investigation, implementation, scope of impact and verification. Only the request text is sent to Jev; repository files, the selected skill and the conversation history are not included in the classification. To use both providers, also set `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`.

To start without sending anything to Jev, specify `--no-auto-route`. The normal model settings are also used when the key is not set. The existing `--auto-route` can still be used to request automatic selection explicitly. `--bare` disables automatic selection.

```sh
noa-code exec "Explain what this setting does"
noa-code exec --provider anthropic "Explain what this setting does"
noa-code repl
noa-code repl --no-auto-route
```

| Class | Automatic selection | With `--provider anthropic` | Reasoning effort | Environment variable that overrides the model |
|---|---|---|---|---|
| Light | Default OpenAI model | Claude Haiku 5.5 | `low` | `NOA_CODE_ROUTE_LIGHT_MODEL` |
| Standard | Claude Sonnet 5.5 | Claude Sonnet 5.5 | `medium` | `NOA_CODE_ROUTE_STANDARD_MODEL` |
| Heavy | Claude Opus 5.5 | Claude Opus 5.5 | `high` | `NOA_CODE_ROUTE_HEAVY_MODEL` |

The classification result and the selected settings are shown on standard error. If classification is inconclusive, a communication error occurs, configuration for the selected model is missing, or the request text exceeds 64 KiB, the default model of the specified provider is used. The reasoning effort is `high` if not specified. If no provider is specified either, Claude Opus 5.5 is used. The response deadline for Jev is 5 seconds. The classification model can be specified with `TYPESAFE_MODEL` and defaults to `jev-latest`. `TYPESAFE_BASE_URL`, intended for verification, accepts HTTPS, or HTTP to a loopback IP address.

`--provider` limits automatic selection to that provider. The environment variables in the table apply when the same provider as in the automatic selection column is used. Specifying `--model` explicitly, or choosing a model with `/model` before the first request, skips sending to Jev. The reasoning efforts in the table are defaults. They can be specified with `--effort`. For Claude, an explicit level in `CLAUDE_CODE_EFFORT_LEVEL` takes precedence, and the effort is limited by `maxEffortLevel` in the settings and the range the model supports. Nothing is sent to Jev again when a conversation continues or with `--resume`. For the model used on resume, see [Saving and resuming](#saving-and-resuming). In interactive sessions with automatic selection enabled, `/save`, `/export`, `/review` and `/handoff` become available after the execution model has been decided.

### Using measurement results

Run the comparison benchmark at the end of this document with the existing model and with the candidate model. For standard requests, for example, add `--provider anthropic --noa-effort medium --trials 3` and change only `--noa-model` between `claude-sonnet-5-5` and the name of the candidate model. Save both JSON files and choose tasks that represent that difficulty with `--task`. More than one can be specified. The following aggregation runs offline.

```sh
python3 scripts/quality/routing_profile.py --level standard --task repair \
  baseline.json candidate.json > profile.json
```

`models` in the output lets you compare the success rate, the mean duration (in milliseconds), and the US dollar amount obtained by dividing the total estimated cost, including failures, by the number of successes. With zero successes, the unit cost is `null`. Keep the tasks, scoring method, time limit, version, provider, reasoning effort and number of trials the same, and measure each task at least 3 times with each model. A comparison cannot be adopted if `noa-code --version` could not be obtained, the scoring conditions are empty, the time limit is not a positive integer number of seconds, or cost or time is missing. Because the aggregation records the command's `--effort`, also check that no environment variable or per-model setting changed the specified effort during measurement.

Adding `--speed-premium-pct 20` to `routing_profile.py` selects, among the models with the highest measured success rate, the one with the shortest mean time whose cost per success is at most 20% above the lowest in that group. The value is an integer from 0 to 100 and defaults to 0. It is not a cap on the amount actually billed. If every candidate has zero successes, the existing model is kept.

When the aggregation succeeds, check its content and enable it as follows.

```sh
dir="${XDG_CONFIG_HOME:-$HOME/.config}/noa-code"
mkdir -p "$dir"
install -m 600 profile.json "$dir/routing-anthropic-standard.json"
```

Deleting `routing-<provider>-<level>.json` restores the existing selection. Only a regular file (UTF-8, at most 64 KiB) that you own and that grants no permissions to the group or other users is read. The Jev classification and the provider must match, and the profile must include the existing model. For the existing model and each candidate, the reasoning effort is worked out with configured limits and the like applied, and only candidates for which both match the effort used in measurement are compared. By default, the comparison order is success rate, cost per success, then mean time. Even when a speed premium is specified, the model with the lower cost per success is chosen if the mean times are equal. If the existing model is also tied for first, it stays in use. The compared values and the reason are written to standard error. If results are insufficient or the configuration is invalid, the existing selection is kept. Applicable model override environment variables, and `OPENAI_MODEL` when OpenAI is used, also take precedence.

Ordinary conversations are not aggregated. Results on synthetic tasks do not guarantee improvement in actual development. To verify the effect, measure the existing model and the selected model again on the same evaluation tasks, separately from the data used for selection.

## Prompt cache and usage

For Anthropic's Claude and OpenAI's GPT-5.6 and later, a cache boundary is placed after the leading part that contains the tool definitions and fixed instructions. Fixed instructions and dynamic session information are separate blocks, so the fixed part can be reused even when the session information changes. Tool definitions are sent in name order, so the leading part of the cache does not change when only the registration order, or the enumeration order on reconnection, changes. Older OpenAI models use the previous request format.

| Use | Cached range |
|---|---|
| Normal conversations and agent-type hooks | Fixed instructions, session information and the conversation history that follows. The Anthropic API and Bedrock Mantle use automatic caching; the Bedrock runtime places an explicit boundary at the last supported conversation block. |
| `--review`, `/review`, one-shot decision hooks and similar | Up to the fixed instructions. No new cache write is requested for diffs, verification results and event input, which change every time. |
| Conversation compaction while idle | Carries over the original request's instructions, tool definitions and MCP search target list, and appends the summary request to the end of the conversation. |

When exactly identical questions are repeated within one `explore` call, one exploration result is shared and returned in the specified order with the task numbers. A separate call explores again, so results are not reused after a file change, and neither are previous failures. This is not a feature that permanently caches model answers or write tool results.

The minimum length for a cache to take effect and its lifetime depend on the provider and model. No additional requests are sent to extend the default lifetime. The setting that disables Anthropic caching also applies to auxiliary models. For the scope of the implementation and offline verification, see [Verifying caching and cost](docs/quality/prompt-cache-cost.md). [Anthropic](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) · [OpenAI](https://developers.openai.com/api/docs/guides/prompt-caching)

With `noa-code exec --usage "request"` or `noa-code repl --usage`, JSON following `usage: ` is written to standard error for each finalized response of the executor and the reviewer. `input_tokens` is the total input, including cache reads and writes. The breakdown is `cache_read_input_tokens` and `cache_write_input_tokens`, and the output is `output_tokens`. Unreported values are `null`, and nothing is printed for a response that reported none of the items. Failures before a response is finalized, usage by the explorer and Jev, and monetary amounts are not included.

## Permissions and Noa integration

`noa-code -p /ide` and the SDK's `/ide` do not install the extension even when no IDE to connect to is found. To stop automatic installation by `/ide` in an interactive session, set `autoInstallIdeExtension` to `false` in the user settings.

| `--permissions` | Behaviour |
|---|---|
| `read-only` | Read only. Disables write tools and command escalation, and runs exploration in the same process. |
| `workspace-write` | Default. Limits file edits and command writes to the workspace. Rerunning a command outside the restriction after a permission error requires approval in the terminal. |
| `full` | Removes the workspace restriction on commands. Protected paths in the Noa profile still require approval. |

During an interactive session, `Shift+Tab` switches the permission mode. `/permissions` shows the current mode, where rules were loaded from and additional working directories. `/plan [request]` switches to plan mode and starts immediately if there is a request. SDK streaming input uses `set_permission_mode`. The new mode applies from the next tool call.

The command sandbox uses Seatbelt on macOS, and Landlock ABI 4 or later on Linux aarch64 and x86-64. Landlock restricts file operations and TCP bind and connect. On Linux with the Noa profile, the shell starts without write access in order to protect the protected paths. `write` and `edit` are available for normal editing.

When Noa's control server is enabled and permissions allow it, `explore` runs up to 4 investigations in separate worker panes. The board shows the first line of each assigned task (up to 64 characters) and its state: working, waiting for an answer, waiting for approval, completed or failed. Use `n` to select a worker that needs attention and `g` to open its pane and answer. In an ordinary terminal where only `NOA_BIN` is set, exploration runs without launching panes because `NOA_SURFACE_ID` is absent.

A worker writes its completion report to `NOA_RESULT`. Before closing the pane, the parent saves the beginning of the assigned task and the result or the reason for failure to Noa's local timeline. Press `t` on the board, select the post and press Enter to read it. If the body is long, the first 30 KB are shown. Even if posting to the timeline fails, the exploration result is returned to the parent, and the saved report can be checked from the parent pane with `"$NOA_BIN" +ctl result <pane ID>`.

If the working directory contains both `crates/noa-vt/` and `scripts/verify.sh`, the [bundled Noa profile](crates/noa-code-noa/profiles/noa.toml) is applied. An executor running with `workspace-write` or `full` can complete once verification succeeds. If the model finishes its answer without running `verify`, or uses `write`, `edit` or `bash` after verification, `scripts/verify.sh` is run when completion is judged. Passing `full: true` to the `verify` tool runs the full verification.

### Parallel implementation with multiple workers

Python 3.9 or newer and Git are required. Specify an unused output location outside the repository. The following example makes requests to a model. Each worker edits the HEAD at launch in an independent local clone, and does not read the original uncommitted changes.

```sh
out="$(mktemp -d)/workers"
python3 scripts/parallel.py run "$out" --noa-bin target/debug/noa-code \
  --task 'Implement input validation' --task 'Update the help text' \
  --check 'cargo test --workspace'
cat "$out/report.json"
less "$out/1/change.patch" "$out/2/change.patch"

python3 scripts/parallel.py integrate "$out" --worker 1 --worker 2 \
  --check 'scripts/verify.sh --full'
```

- Give 2 to 4 `--task` options. They are numbered from 1 in the order given, and each directory keeps the working `repo/`, the run log `worker.log`, the diff `change.patch` and, if a check was run, `check.log`. Untracked files ignored by Git are not included. The output contains code and logs, so handle it with care.
- Workers use Read, Glob, Grep, Edit and Write in safe mode. `--check` runs at the root of each clone without shell expansion. Because the check runs code edited by the model with host privileges, use an environment and commands you trust. The time limits for implementation and verification each default to 900 seconds. `--timeout` changes the number of seconds.
- If some workers fail, `run` returns exit code 1. You can select and integrate only the numbers whose `ready` is true. Processing stops on a changed HEAD, a tampered diff, a conflict, a failed check, or a diff altered by the check.
- Integration also happens in a separate clone. Check the `combined.patch` shown on success, and if `git apply --check <patch path>` passes in the original repository, apply it with `git apply <patch path>`. Earlier output is also kept when you rerun the same combination.

### Required verification per repository

For projects to which the Noa-specific profile does not apply, you can register the absolute path of the working directory and a shell command for verification in your personal `~/.config/noa-code/verification.json`. If `XDG_CONFIG_HOME` is set to an absolute path, `noa-code/verification.json` under that path is used. Place the file outside the repository, make it a regular file that you own, and set its permissions to `0600`. The size limit is 64 KiB.

```json
{
  "/Users/me/projects/web": "npm test",
  "/Users/me/projects/service": "cargo test --workspace"
}
```

Use the output of `pwd -P` in the target directory as the key. Only an entry that exactly matches the working directory at launch takes effect. To launch from a subdirectory or another worktree, register each of those paths. The command runs files at that location, so register only projects whose scripts and dependencies you also trust, and do not write secrets in the command.

If an executor with write access skips verification, or edits again after verification, the same command is run when completion is judged. `full: true` for `verify` also uses the same command. If verification still fails, the reason is reported and the run exits with failure. Personal verification is not loaded in read-only mode, for the explorer, when launched with user settings excluded, or with `--bare`, safe mode or restricted mode. Tool execution permissions and sandbox restrictions continue to apply.

## Saving and resuming

The top-level `noa-code` saves the conversation automatically from the first request. The destination is `$XDG_STATE_HOME/noa-code/sessions/`, where `XDG_STATE_HOME` defaults to `~/.local/state`.

`noa-code -c` resumes the interactive conversation last used in the current working directory. `noa-code -p -c "continue"` also searches non-interactive history. If that conversation is open in another noa-code process, `-c` continues the next most recent one that is free and says so; if none is free, it stops with an error. `-c --fork-session` copies the most recent conversation even while it is open. `-r <UUID>` opens the specified conversation, and adding `--fork-session` copies the history to a separate session and continues there. The UUID of a new session or fork can be specified with `--session-id`. `-p --no-session-persistence` does not save this conversation and does not append to the history it resumed from.

`-n "task name"`, or `/rename task name` during an interactive session, names the conversation. `noa-code -r "task name"` opens the conversation with the matching name in the current working directory. `noa-code --resume`, and `/resume` during an interactive session, show candidates in the terminal.

`/clear`, `/reset` and `/new` save the previous conversation and start a new one with an empty context. If you name an automatically saved conversation with `/clear task name`, you can return to it with `/resume task name`.

`/branch [name]` during an interactive session duplicates the current conversation and records the following exchanges in the branch. When `/branch` or `/save` succeeds, changes to the name and model are also recorded in the new destination. The original conversation can be opened from `/resume`.

With `exec` and `repl`, you can save and resume a conversation by specifying a file.

```sh
noa-code exec --session work.jsonl "Start the change"
noa-code exec --resume work.jsonl "Continue the previous work"
noa-code repl --resume work.jsonl
```

The JSONL file is created with permissions that allow access only by its owner. A normal `--resume` uses the saved working directory and provider. When you specify an OpenAI model again, it must match the saved model. In a normal resume with Claude, the model can be changed with `--model` or `ANTHROPIC_MODEL`, but `--resume --handoff` cannot specify a different model. The reasoning effort carries over from the saved value, and explicitly specifying a different value is rejected, except for `ultracode`. `--permissions` can specify the execution permissions on resume; if omitted, the saved permissions are used. In new conversations, the CLI uses the API's context compaction by default. To disable it, add `--no-compaction` to the first run.

On transient model API failures (429, 5xx, overload, or a disconnection before the response is finalized), the agent retries with the same history, up to 10 times by default. Including the first attempt, that is at most 11 attempts. `CLAUDE_CODE_MAX_RETRIES` is the count excluding the first attempt. It is normally capped at 15, and 0 means no retries. Invalid values fall back to the default. The wait is the value of `retry-after` if that is a non-negative integer number of seconds; otherwise it starts at 2 seconds and doubles, up to 64 seconds.

- The wait on overload can be changed with `CLAUDE_CODE_OVERLOADED_RETRY_BASE_DELAY_MS` (500 to 32,000 milliseconds) and `CLAUDE_CODE_OVERLOADED_RETRY_MAX_DELAY_MS` (32,000 to 300,000 milliseconds). If either is valid, the default for the other is 500 or 32,000 respectively. With this setting, the longer of the calculated wait and `retry-after` is used, for ordinary failures as well.
- With `CLAUDE_CODE_RETRY_WATCHDOG=1`, retries for overload and rate limits are not cut off by count. A 429 that indicates a spending limit is excluded. If `CLAUDE_CODE_RETRY_WATCHDOG_MAX_WAIT_MS` is a positive integer, retrying stops at the first failure after the cumulative wait for these reaches the specified number of milliseconds. If it is unspecified or invalid, there is no limit on the wait. The overload-specific doubling settings are not used; for other transient failures, the default number of retries becomes 300 and the cap of 15 is removed.

Text displayed before the response was finalized is not added to the history or the session. When retries are used up, or on failures such as 400 and 401, `exec` exits as failed, and `repl` keeps the conversation and waits for the next input.

`--max-turns` is the number of model responses that the agent loop processing a request may go through. If `--max-turns` is omitted, `CLAUDE_CODE_MAX_TURNS` is used (a positive decimal integer; an invalid value makes startup fail); if both are omitted, the limit is 100. Retries of the same request do not count toward it. When the agent loop is called again in response to the result of required verification, the same limit applies to that call.

If the model stops with `tool_use` but returns no calls at all, the turn is also treated as failed before that response is added to the history. The next request or resume uses the last valid history. If an older version has already recorded such a response, `--resume <original path> --handoff` can hand over to a new conversation.

If required verification does not pass or automatic review fails after the model has finished its answer, the reason and the final report are recorded in the session. `exec --resume` without a request returns the same failure as when it was saved. This operation needs no API key. The full diagnosis can be read with `noa-code export`. To proceed with fixes or verify again, give a new request, and specify `--review` again if you also need automatic review.

Existing JSONL files can be read as they are. Verification and review failures that an older version did not record cannot be restored. Reading a file that contains a failure record (`rejected_completion`) or a conversation name (`session_name`) requires a version that supports the respective record.

Each tool result is cut to at most 80,000 characters before it enters the history. `read` shortens lines longer than 4,000 characters and, when output reaches the limit, shows the `offset` for continuing. `grep` also shortens long matching lines and stops at the limit. If the conversation exceeds the model's context limit (Anthropic's `prompt is too long` and 413, the stop reason `model_context_window_exceeded`, or OpenAI's `context_length_exceeded`), it stops without resending and shows how to continue. Because sending the same history to that session would fail the same way, later requests are not sent.

```sh
noa-code exec --resume work.jsonl --handoff --session next.jsonl "Continue the work"
```

`--handoff` starts a new conversation from a handoff that summarizes the request, the tool calls made and the last response, instead of the full history of the saved session. The original file is not changed. With `--session`, the new conversation is recorded in that file. If the request is omitted, it asks for the remaining work to be continued. In the REPL, `/handoff [path]` does the same, and records to the path if one is specified. It can also be used to lighten a conversation that has grown large before the context reaches its limit.

If you enter a new request on an interactive screen that has reached the context limit, the latest draft is kept in memory. When `/handoff [path]` succeeds, the draft returns to the input area, so check its content and send it with Enter. The draft is not recorded in the session file until you send it.

`/sessions` in the TUI lists the saved JSONL sessions in the working directory, newest first. Each line shows the state (`completed`, `interrupted`, `awaiting a model reply`, `in use` when another process is using it, and so on), the last update, the number of requests, the model and the last request. To look at another location, use `/sessions <directory>`. Open one with `/resume <number or path>`, then enter the next request to continue the work. From outside the TUI, `noa-code sessions [directory]` shows the same list.

```sh
noa-code sessions                                        # List saved sessions
noa-code exec --resume work.jsonl --session try.jsonl "Try a different approach"   # Branch and continue
noa-code export work.jsonl -o work.md                    # Write a Markdown transcript
```

Specifying `--resume` and `--session` together copies the complete lines of the original JSONL unchanged to the new file and then continues. Past stop reasons, interruption records and the completion report of each turn are also carried over. If the last line was cut off by a stop during writing, branching and `--handoff` skip that line and preserve the original file. When the same file is resumed, the incomplete end is removed after the launch configuration has passed validation. Specifying an existing file for `--session` fails.

If the process was killed while a tool was running, you can continue with `noa-code exec --resume work.jsonl`. For the set of tool calls that was in progress, the model is told the recorded output and success or failure, the operations that may have run, and the operations that did not run. The harness does not automatically rerun operations in that set. For an operation whose execution status is unknown, check the actual state, such as the working tree, before retrying it. Reading JSONL that contains the new tool execution records requires a version that supports this format.

`noa-code export` converts a saved session to readable Markdown. It includes requests, responses, tool calls and results (up to 40 lines for long results), verification results and the final report, and excludes provider-specific content such as thinking blocks. With `-o`, it writes to a new file readable only by its owner; without it, it writes to standard output. Sessions in use can also be read.

Newly recorded requests keep the body text as entered. In history recall, export and handoff, skill or handoff tags entered as examples are also included in the body. For logs in the old format, the body is extracted using the delimiter of the additional information. If the same delimiter was entered in a request, it cannot be told apart from additional information, so check the sent text that remains in the original JSONL.

During an interactive session, the following commands save and share the conversation. `/save`, `/export`, `/diff`, `/review` and `/handoff` also work at the line prompt of `repl --plain`.

| Command | Behaviour |
|---|---|
| `/save <path>` | Saves the conversation so far to a new session file and records later turns there as well. Even when started without `--session`, it saves stop reasons and completion reports from the first turn on. If saving fails, you can continue with the current conversation and recording destination. |
| `/export <path>` | Writes the conversation so far as a Markdown transcript. |
| `/diff` | Shows the changes from HEAD in the working directory, including untracked files. Sends no request to the model. |
| `/handoff [path]` | From the next request on, switches to a new context that starts with a summary of this conversation. The session file being saved is not changed; if a path is specified, the conversation from then on is recorded there. Without a path, a conversation that was saved automatically goes on being saved, as a new session. |
| `/review` | Passes the same changes as `/diff`, the latest request and the latest verification results to an independent reviewer and shows its findings. If there are findings, they are attached to the next request so the executor can use them directly for fixes. Ctrl+C interrupts it. |

The reviewer for `/review` is selected with `--review-provider` and `--review-model` (OpenAI by default). These can be specified without `--review`. If started with `--review`, the same reviewer is used.

## Verification during development

Local verification can be run with `scripts/verify.sh --full`. Acceptance checks against the live API are recorded in the [design decisions](docs/plans/noa-code-harness.md).

The verification script uses the current Rust. To check the minimum supported version as well, install Rust 1.92.0 with rustup and separately run `cargo +1.92.0 build --workspace --locked --target-dir target/verify-1.92`. Start the full verification after the build finishes, so that it puts no load on the time-limited terminal and lock tests.

Tests of color display and interactive input need terminal settings that support ANSI. Where `NO_COLOR` is set or `TERM=dumb`, use `env -u NO_COLOR TERM=xterm-256color scripts/verify.sh --full` for the verification process only. Tests of colorless display set `NO_COLOR` explicitly for their child processes.

Without arguments, `scripts/verify.sh` compares the working tree with the merge base of `HEAD` and `main`, and selects the tests of related packages, taking untracked files into account. `VERIFY_BASE` specifies the comparison base. `VERIFY_BUDGET` is the threshold for a duration warning and defaults to 120 seconds. `--full` verifies the whole workspace. The Python helper scripts are tested separately with `python3 -B -m unittest discover -s scripts/tests`. For terminal drafts, handoff and interruption, run `cargo build --locked -p noa-code && python3 -B scripts/quality/pty_draft_regressions.py --binary target/debug/noa-code` with Python 3.11 or newer. It automatically operates the trust confirmation for a temporary project and connects to a local mock API. For the test selection conditions and what to check in the diff, see [AGENTS.md](AGENTS.md#verification).

## Quality assessment

The improvements to the design, architecture and TUI, the fixed SQI scoring criteria, the measurements before and after the improvements, and the unverified items are summarized in the [quality assessment report](docs/quality/sqi-report.md). For recalculating the scores and for regression checks of terminal operations and the verification script, see the [reproduction steps](docs/quality/reproduce.md).

## Comparing three CLIs

`scripts/quality/compare_agents.py` gives the same synthetic files and request text to noa-code, Claude Code and Codex CLI. It measures looking up a setting value, inferring a function's return value, and a one-line answer that fixes a boundary condition. It cannot assess the ability to edit a whole repository or general superiority.

Authenticate each CLI first, and set the model names to use in `ANTHROPIC_MODEL` and `OPENAI_MODEL`. The following example runs each task 3 times, 27 runs in total. With `--live`, each CLI sends requests to a model, so charges may be incurred.

```sh
python3 scripts/quality/compare_agents.py --live --trials 3 --timeout 120 \
  --noa-bin target/debug/noa-code --noa-model "$ANTHROPIC_MODEL" \
  --claude-model "$ANTHROPIC_MODEL" --codex-model "$OPENAI_MODEL" \
  > /tmp/noa-comparison.json
```

- Each run places only the task files in a new temporary Git repository, and the order of the CLIs is rotated. noa-code and Claude Code are limited to Read, and Codex CLI is given the read-only sandbox. Differences in each CLI's personal settings, cache and supported tools remain. With `--provider openai`, specify an OpenAI model name for noa-code's model as well.
- `cases` records all inputs and correct answers, and `tools` records versions and launch arguments. The task's `prompt` goes at the end of each argument list. The pass conditions are exit code 0, an answer that matches exactly apart from leading and trailing whitespace, and unchanged task files; generated code is not executed. Answers and standard error are not saved in the report.
- `runs` holds the results in trial order. `summary` shows, by task and by CLI, the success rate including failures and timeouts, and the median milliseconds from CLI launch to exit. If any trial did not pass, exit code 1 is returned after the report is printed.
- Input tokens include cached tokens. The cost is the estimated US dollar amount reported by the CLI and may differ from the actual bill. Values that cannot be obtained, and the 0 dollars that noa-code also returns when pricing is unknown, are `null`. `observed_sum` is the total over only the trials that have a value, and `available` is their count. Unreported cost is not treated as free.
- To verify the run procedure and aggregation without a live API, run `python3 scripts/tests/test_compare_agents.py`.

### Measuring the effect of automatic review on editing tasks

`scripts/quality/compare_edits.py` has the agents actually edit `.gitignore` in two tasks: fixing an exception rule in the root build directory, and adding a CSV exclusion under exports. It rotates through 4 configurations: plain noa-code, noa-code with automatic review and fixes by OpenAI, Claude Code, and Codex CLI. Both noa-code configurations and Claude Code are given the same Claude model, and the reviewer and Codex CLI are given the same OpenAI model.

For offline verification, use `python3 -B scripts/tests/test_compare_edits.py`. The live measurement example below involves paid model calls: 16 trials (2 tasks × 4 configurations × 2 repetitions), plus calls for reviews and further fixes.

```sh
python3 -B scripts/quality/compare_edits.py --live --trials 2 --timeout 120 \
  --noa-bin target/debug/noa-code --claude-model "$ANTHROPIC_MODEL" \
  --codex-model "$OPENAI_MODEL" > /tmp/noa-edits.json
```

- Trials of the same task start from the same initial commit, each in a new temporary repository. noa-code and Claude Code are given Read, Edit and Write, and Codex CLI uses the workspace-write sandbox. Differences in the available shell, personal settings and cache remain, so run with settings you trust.
- Passing requires a normal exit, a success response, edits to the target file only, and passing every check. The scorer moves the rules to a separate empty Git repository and checks the exclusion results for known paths. The acceptance and regression checks in `cases` group failures of the same requirement into one group. `residual_bugs` is the number of failed groups; an invalid submission counts as 1, and a failure to launch is a missing value. Unknown defects and general implementation ability cannot be measured.
- `summary` shows, by task and configuration, the success rate, the median duration of all trials, the number that could be scored and the mean number of residual bugs. `usd_per_success` divides the total estimated cost, including failures, by the number of successes, and is `null` if any cost is missing or there are zero successes. Approvals, answers to questions and course corrections, which cannot be observed in non-interactive runs, are each `null` in `interventions`.
- `review_delta` is the value with review minus the value of plain noa-code. Improvement is indicated by a positive value for the success rate, and by a negative value for cost, time and the number of residual bugs. Check the missing values and number of trials for each metric. If even one trial fails, exit code 1 is returned after the JSON is printed.

## License

[MIT](LICENSE)
