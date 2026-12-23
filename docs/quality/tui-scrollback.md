# Scrollback display in the interactive REPL

This record covers the main flow of developers who use `noa-code` (`repl`) in a terminal: send a request → watch progress → judge tool activity and approvals → read the reply → recover from failures.
`exec`, `-p`, `repl --plain` and piped output are out of scope, and their output is the same as before the change (`ResponseLine::default()` is still raw text, and non-TTY error lines are also unchanged).

## Barriers observed before the change

We operated it with the same synthetic model (a loopback Anthropic-compatible server) and the same working directory, in tmux at 80×24 and 40×14.

| Screen / state | Observation | Impact |
|---|---|---|
| Replies, errors, `/help` | Wrapping was left to the terminal, so words are cut in the middle (`terminal w` / `idth`, `/reload-p` / `lugins`). Continuation lines start with a space | The main information (the reply body) is hard to read. The narrower the pane, the worse it gets |
| Markdown replies | `##`, `**`, `` ` `` and bullet symbols are shown as is | The structure cannot be read |
| Turns | There is no separator between turns. `Running  Ctrl+C to interrupt` stays in the history after the turn ends. A `Response` label and `Cache  4200 input tokens read` appear every time | It is hard to tell where you are and where a turn ends, and secondary information buries the body text |
| Tools | The call `Tool read Cargo.toml` and the result `Tool done read` are separate, and the result has neither the target nor any information beyond success or failure. grep shows the path (`.`) instead of the pattern | With parallel calls, users cannot tell which result belongs to which call |
| Running | The bottom shows only `Working · /btw side question · Ctrl+C interrupt`. What it is waiting for and the elapsed time are not shown | Users cannot judge whether it has stalled |
| Failure | The raw JSON body wraps in the middle of words, and it says `Check /status for the reason`, but `/status` shows the same JSON. Even for a wrong API key, no remedy is shown | The cause and the way to recover are unclear |
| Approval | Only `Type yes to approve.`. Answering `y` denies without showing anything, and the tool fails with `permission required by Claude Code settings` | Users do not notice the mistake |

## Design direction

- Priority: the request (`You`) and reply body are primary, tool rows are secondary, and measurements such as tokens and duration come last (gathered in the status line and the turn-end line).
- Text flow: all prose written to the scrollback wraps at word boundaries to the terminal width (between characters for Japanese), and labelled lines use a hanging indent aligned with the start of the body (`render::wrap` / `render::labelled`). Single-word values such as paths and model names are not cut in the middle.
- Roles of colors: blue = user, cyan = structure (headings, bullet symbols, running display), yellow = in progress or attention, green = success, red = failure or denial, magenta = code, gray = secondary. Do not rely on color alone; also distinguish with `▸` `✓` `✗` and words (`Done`, `Failed`, `Declined`). With `NO_COLOR`, keep the Markdown symbols.
- State vocabulary: the status below the input area (`● Ready / Complete / Failed`), the running display (`Working · …`) and the turn-end line (`Done` / `Failed` / `Stopped` / `Interrupted`) correspond to each other.
- Failures: show "what happened (summary)" and "what to do next" on 2 lines. State explicitly that the conversation is kept.
- Approval: state explicitly which words allow, and always leave the result (`Approved` / `Declined` and the reason) in the history.

## Changes

- `tui/render.rs`: wrapping that handles width and CJK, hanging indents, and line-by-line Markdown display (headings, bullets, numbered lists, quotes, horizontal rules, inline code, `**emphasis**`, code fences). `__` is not treated as emphasis, so that identifiers are not broken.
- `tui/working.rs`: `ResponseLine::markdown()` formats the reply one completed line at a time. The fence state is initialized only at the start of a turn, so notices in the middle do not break it. It holds the current activity (waiting for the model, running a tool, writing the reply, retrying) and the elapsed time, and redraws below the input area on each change and every second.
- `runtime.rs`: a blank line before each turn, `▸` call lines, `✓` / `✗` result lines with the target and a summary (shortened to `  ✓ summary` when it is a single call and the lines are adjacent), `Done  Turn completed in 1.3s`, and a notice per stop reason (`stop_notice`). The 1-line result summary shows body text only for failures and for write/edit; for read results, whose content may include secrets, it shows only the number of lines.
- `tui/failure.rs`: extracts the kind, message and number of attempts from text such as `HTTP 401: {json}`, and returns a remedy for each of 401/403, 429, 5xx and the 400 family. Last turn in `/status` uses the same summary.
- `main.rs`: in an interactive terminal, shows the notice above instead of the `noa-code:` line on failure. Adds the denial condition to the approval prompt and prints a result line.
- `/help` moved to a help browser with tabs (`tui/transcript.rs`) on the `main` side, so the body of `/help <topic>` (e.g. `/help commands`) is wrapped with `render::paragraph` at word boundaries with a hanging indent, at the width when it was opened. Last turn in `/status` wraps the same way.
- When the elapsed time display is enabled in the settings from `main`, the turn-end line is `Done  Turn completed · 3s elapsed · done 10:42` (otherwise `Done  Turn completed in 1.3s`). The user's request line `You` is wrapped while keeping the display with a background color from `main` (`write_message_text`).
- Code highlighting (`code_highlighting`) and strikethrough (`strikethrough`) from `main` also go through Markdown drawing. Lines in a fence with a language name are colored by `syntax::paint` (lines without a grammar stay magenta as before), and `~~word~~` loses its symbols, gets the strikethrough attribute, and then wraps word by word.
- Issue reference links (OSC 8) from the `main` side are added to lines already formatted as Markdown (`render::linked`). Link control characters are not counted in the width, and links are not added inside code fences.
- In the verbose output mode (showing tool arguments and output in full) and screen reader mode from the `main` side, tool rows are left to each mode's own display, and only the update of the running display (`Running …`) is shared.

## Verification procedure

1. `cargo build -p noa-code`
2. Synthetic model `python3 scripts/quality/tui_mock_model.py 18431 requests.log`: a loopback server that returns the corresponding response when the last user text contains `TOOLS` (parallel read/bash/grep calls), `EDIT` (write), `LONG` (Markdown), `SLOW` (split into chunks sent every 1 second), `ERR401` or `ERR500`. Point `ANTHROPIC_BASE_URL` at it, and use a synthetic value for `ANTHROPIC_API_KEY`.
3. Start tmux at 80×24, 60×20 (`NO_COLOR=1`) and 40×14/16, and go through the requests above, `/help`, `/status`, `y` and `yes` for approvals, and a long Japanese request, in that order. Compare the output of `tmux capture-pane -p -e` by converting it to PNG with `python3 scripts/quality/render_tmux.py <capture.ansi> <out.png> <columns> <rows> <title> [cursor column,row]`, using the same fonts (DejaVu Sans Mono / Noto Sans Mono CJK JP) and colors.
4. `python3 scripts/quality/pty_draft_regressions.py --binary target/debug/noa-code` (the split display during streaming and resizing pass; the `Context full · /handoff` check in the context overflow case is an existing mismatch that also fails with the binary before the change).

The comparison images are in `screenshots/tui-scrollback/` (the left side is `edf0d06`, before the change, and the right side is after the change).

## Regression checks

- `cargo test -p noa-code`: the set of failures matches the one before the change (`edf0d06`, same container) (13 unit; integration: `session_workflow` 7, `context_limits` 1, `routing` 4; all due to the environment, such as permissions for creating temporary files and loopback communication). Passing unit tests went from 348 → 361 (13 added).
- `scripts/verify.sh`: format, suppressions and boundaries pass. lint stops on tests in `noa-code-tools` and `noa-code-agent`, which this change did not touch, because of new lints in clippy 1.97. With `cargo clippy -p noa-code --all-targets -- -D warnings`, 0 findings come from this change (the remaining 2 are in the unchanged `plugins/manage/automatic.rs` and `shell_mode/websocket.rs`).
- The output of non-interactive paths (`exec`, `-p`, `--plain`, pipes) is unchanged. The only difference is that the grep/glob call display becomes "pattern in path".

## What was verified and what was not

- Verified: we operated the flow above in an actual PTY and saw how tool results are matched to calls, the denial shown for `y` and the write made with `yes` on approval, the 401/500 summaries and the display while retrying, the elapsed time updating during streaming (3s→6s), wrapping at 40 columns, and no color escapes with `NO_COLOR` (0 occurrences of `\x1b[3x`).
- Unverified: how it looks in a real Noa pane, display with the real API, speech output from a screen reader, and evaluation by users. Improvements in satisfaction or task time were not measured.
- Known limitation: after the terminal is resized, scrollback that was already written is not rewrapped (a property of inline display).

## Checklist for the next work

- View replies, notices and help at 40 / 60 / 80 columns, and confirm that there are no line breaks in the middle of words and no spaces at the start of lines.
- With parallel tool calls, the target appears on each result line.
- Answer approvals with `y`, an empty Enter and `yes`, and confirm that a result line remains.
- For 401 / 429 / 5xx and failures with a number of attempts, the 2 lines of summary and remedy appear.
- With `NO_COLOR=1`, Markdown symbols remain and no color codes are output.
