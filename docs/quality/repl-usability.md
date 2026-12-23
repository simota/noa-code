# Decisions, discovery and recovery in the interactive REPL

This record is for developers who use `noa-code` (`repl`) in a Noa pane (40–80 columns). It covers the barriers to decisions, discovery and recovery that remained after [the scrollback display improvements](tui-scrollback.md).

## Barriers to overcome (observed on the real screen before the change)

The baseline is `b285feb`. We operated it with a synthetic model (`scripts/quality/tui_mock_model.py`), the same working directory and HOME, at 80×24, 60×16 and 40×14, with color and with `NO_COLOR=1`. For the approval screen, we confirmed the same broken layout in a real Noa pane.

| Flow | Screen / state | Observation | Impact | Priority |
|---|---|---|---|---|
| First run | Trust dialog at 40 columns | The target path and description are cut with `…`. There is no heading, and the selected row has only `>` | Users cannot read what they are trusting | High |
| Common | Selection menus (trust, model, plan, copy, plugins) | The selected row is distinguished only by the single character `>` | Users overlook the current selection | Medium |
| Approval | Approving a write | The proposed diff is output with LF only and drifts like a staircase (`@@` starts at column 29, `+hello` at column 44). The diff after a denial does the same | Users cannot read what they are approving | High |
| Approval | Same as above | It says that anything other than yes is a denial, but after choosing with ↑/↓ an empty Enter allows. With nothing selected, `(Allow)` appears at the end, yet pressing Enter as is denies. The selected button is not highlighted | The display and the result disagree | High |
| Approval | After a denial | `✗ write notes.txt · Tool requires permission, but no permission decision was a…` | The user denied it, but it reads as if no decision was made | Medium |
| Discovery | Typing `/` | Only the names of about 90 commands appear on 1 line, in internal declaration order, without descriptions and cut off. ↓ only rotates the list; neither the draft nor the selection is visible | Users cannot tell what commands mean or what is selected | High |
| Recover | 401 | The raw `noa-code: Model request failed: … invalid x-api-ke` / `y` breaks in the middle of a word, with the remedy notice below it | What happened is garbled and hard to read | Medium |
| Recover | Retrying a 500 | The same `Retrying …` line piles up for each attempt, up to 10 lines | The body text and progress are buried | Medium |
| Recover | Ctrl+C | `noa-code: Turn interrupted. Submit …` and `Interrupted  Turn stopped … Send …` say the same thing in different words on 2 lines | Duplication and inconsistent terms | Low |

## Goals and evaluation method

| Item | Content |
|---|---|
| Current barriers | The table above. The basis for decisions (approval and trust) cannot be read, the display does not match the result of the operation, commands cannot be discovered, and failure messages are garbled and duplicated |
| Users and tasks | Developers who use the REPL in a Noa pane go from first startup through requests, approvals, checking replies, recovering from failures and running commands |
| Baseline state | Debug build of `b285feb`, the synthetic model, the synthetic repository, and the terminal sizes and color conditions above |
| Target | All high and medium barriers in the table above are removed at every supported width, and approval, trust, command selection and recovery from failure can be completed by following what the screen says |
| Visual quality target | Order: decision heading → target → basis → choices → key hints. Wrapping uses word boundaries and indentation, raw LF does not shift columns, and selection is shown in reverse video without relying on color |
| Conditions to preserve | Existing key operations and typed responses (`yes`/`no`/`auto`/`version`), mouse operation, screen reader display, non-interactive output (`exec`, `-p`, `--plain`, pipes), existing tests |
| Evaluation method | Real PTY operation and image comparison under the same conditions, checks of results such as files, comparison in a real Noa pane, unit tests and `scripts/verify.sh` |
| Rejection conditions | A main operation becomes impossible, required information is missing, a test that passed before the change newly fails, or non-interactive output changes |
| Completion conditions | With the same final binary, the flows above can be operated at 40/60/80 columns with and without color, confirming that each barrier is removed and checking the results |
| Unverified assumptions | Evaluation by real users, the real Anthropic API, speech output from a screen reader |

## Design direction

1. The priority order is: the decision being asked for now > the user's text and replies > tool activity > measurements. Decision screens are ordered as heading, target, basis, choices and key hints.
2. Lines written in raw mode are separated by CRLF and go through the wrapping in `tui/render.rs` (word boundaries, hanging indent). Paths inside the workspace are shown as relative paths.
3. Show the selection on the item itself in reverse video (visible even with `NO_COLOR`). Do not show it only with a note at the end.
4. Key hints list only keys that actually work, using the vocabulary "Enter …", "Esc …", "↑↓ …" and "Tab …". At narrow widths, drop the least important items first and keep the main action.
5. Keep the existing roles of colors (blue = user, cyan = structure, yellow = attention or in progress, green = success, red = failure or denial, gray = secondary). Do not rely on color alone.
6. Show a failure as 1 block (heading word, what happened, next action) and do not repeat the same content. Combine repeated occurrences of the same event.

## Changes

- Shared menus (`read_menu_on` in `tui.rs`, model selection, plan selection, `tui/copy.rs`): the selected row is now in reverse video (`selected_text`). Titles wrap at word boundaries as long as the lines fit (`menu_title_lines`); when they do not fit, they are cut with `…` as before. The first line (the question) is bold.
- Trust dialog: the order is `Do you trust this workspace?` → path (without debug quotes) → what it allows. The non-interactive `[y/N]` display is unchanged.
- Approval (`approval_prompt` in `main.rs`, `tui/approval_choices.rs`, `show_approval_request` in `tui.rs`, `sdk_hooks.rs`): the order is `Approval required` → what will be done (workspace-relative path, wrapped with indentation) → diff (CRLF; `No changes` if the content is identical) → button row → key hints. At first no button is selected, shown by `nothing chosen` and `Enter decline` (an empty Enter denies and continues, as before). ↑ selects Allow, ↓ selects Deny, and the selected button is in reverse video. The key hints show what Enter does in each state (allow / deny / decline / allow + Auto mode …). Typed `yes`, `no`, `auto` and `version` and mouse operation still work. The tool row for a denial and the result sent to the model are now `Declined by the user.` (an explicit Deny is still `The user denied permission.`).
- Slash commands (`CommandMenu` in `tui/completion.rs`, `rank_commands` and `command_description` in `tui.rs`, `tui/keybindings.rs`): when the draft is only `/…`, show a list with descriptions of up to 8 rows (1/3 of the terminal height; 4 rows at 40×14). The selected row has `›` and reverse video, a position such as `3/88` appears when items are hidden, and key hints are built from the configured key bindings. The order is exact match → frequently used (`/help /model /status /clear /resume /compact /diff /review`) → the previous declaration order. ↑↓ move only the selection, Tab/Enter complete, Enter runs a completed command, and closing with Esc keeps the draft.
- Failures (`finish_report_with` in `main.rs`, `runtime.rs`, `tui/failure.rs`): the interactive screen no longer prints the raw `noa-code:` line; it wraps `Failed  Model request failed: …` and the next action as 1 block. Retries of the same error write only 1 line to the scrollback (`… · up to 11 attempts`), and after that update the display at the bottom. An interruption is 1 line: `Interrupted  Turn interrupted. Submit a new prompt to continue. (8.0s)`. The retry display at the bottom is now `Attempt 5 of 11 after an error`, so the count is readable even at 40 columns. The content of `exec`, `-p`, `--plain`, pipes, screen readers and `NOA_RESULT` is unchanged.

## Before and after

In each image under `screenshots/repl-usability/`, the left side is `b285feb` and the right side is the final version. Both were captured with the same procedure (the same synthetic model, synthetic repository, HOME, terminal size and key input). The images reproduce the PTY output as a VT and are drawn with `scripts/quality/render_tmux.py`; they are not the fonts and theme of real Noa. Procedure: start at 40×14 with a new HOME (trust dialog) / `EDIT write a notes file` with `--permission-mode default`, then ↑ / `/`, then ↓↓ / `ERR401 hi`, `ERR500 hi`, and Ctrl+C after 8 seconds.

| Image | Before | After |
|---|---|---|
| `trust-40x14.png` | The path and description are cut with `…` | The question, path and description are wrapped and shown in full. The selected row is in reverse video |
| `approval-80x24.png` | The diff is a staircase, the heading shifts to the right, and the absolute path breaks in the middle of a word. The statement that anything other than yes is a denial disagrees with `(Allow)` | Heading → `Write notes.txt` → left-aligned diff → `nothing chosen` → `Enter decline` |
| `approval-80x24-up.png` | Pressing ↑ selects `(Deny)`. The selection appears only in the note at the end | ↑ puts `[Allow]` in reverse video, with `Enter allow` |
| `slash-80x24.png` / `-down2.png` | Names only, on 1 line. ↓ only rotates the list | 8 rows with descriptions, starting with `/help`. ↓↓ selects `/status`, with `3/88` |
| `failures-80x24.png` | The raw 401 line breaks in the middle of a word. `Retrying` grows with each attempt. The interruption takes 2 lines | The 401 is 1 block, `Retrying` is 1 line, and the interruption is 1 line |

## What was verified

- With the final binary, we did the following in a real PTY (our own VT reproduction) at 80×24 (with color) and 40×14 (`NO_COLOR=1`): first-run trust (↓ Enter) → a request and tool execution → write approvals (↑ Enter, ↓ Enter, typing `yes`), checking each time whether the file existed → completion from `/` and `/mo`, execution and Esc → 401, Ctrl+C while retrying a 500, and recovery with a normal request.
- 60×16, pressing Enter as is, Ctrl+C and mouse clicks on the approval screen, resizing while a menu is shown, and recalling a failed request with ↑ were verified with the binaries of the individual work branches before integration. The final version goes through the same components, but we did not repeat these operations on it.
- In an actual Noa pane, we confirmed that the final binary's approval screen (↑ for `[Allow]`, Enter for `Approved`, file created) and slash menu look the same as in the PTY.
- The non-interactive `--plain` approval display is byte-for-byte the same as before the change (compared during the approval work).
- We added checks for the approval, menu and failure behaviour to the unit tests and the PTY integration tests (`session_workflow`). Existing expectations that matched raw byte sequences or screen strings were updated for the intended display changes (each commit's description has a list).

## Unverified items and remaining issues

- We did not measure evaluation by real users or changes in task time or error rate. The comparison above checks screens and operation results; it is not usage data showing better usability.
- Speech output from a screen reader, display with the real Anthropic API, and contrast in real Noa themes were not verified.
- The candidates shown in the input area while working (during a turn) are still the previous 1 line (only the order changes). Plugin, skill and MCP commands are listed without descriptions.
- In the fullscreen display (`CLAUDE_CODE_NO_FLICKER=1`), failure and retry notices do not remain in the scrollback (same as before the change).
- For time-limited approvals (Auto mode review, deletion of important paths) and approvals for protected paths and sandbox re-execution, we only confirmed in the code that they go through the same components; we did not actually operate them.
- The selected row in the question dialog (`tui/questionnaire.rs`) is still shown by color and `>`; it is not in reverse video.
