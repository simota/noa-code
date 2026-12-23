# Command discovery, model selection, status checks and first startup

This record is for developers who use `noa-code` (`repl`) in a Noa pane (40–80 columns). Following [the improvements to decisions, discovery and recovery](repl-usability.md), it covers the places where people still get stuck in the main flows.

## Barriers to overcome (observed on the real screen before the change)

The baseline is `5c76a8a`. We operated it from tmux with a synthetic model (`scripts/quality/tui_mock_model.py`), the same working directory and HOME, at 80×24 and 40×14, with color and with `NO_COLOR=1`.

| Flow | Screen / state | Observation | Impact | Priority |
|---|---|---|---|---|
| First run | Starting without an API key | It exits with only `ANTHROPIC_API_KEY is not set` | Users cannot tell what to put where to make it work, and stop at the first step | High |
| Discovery | The command list in `/help` | About 90 commands are listed alphabetically, 2 lines each, with descriptions cut off. For `/sandbox` and others, "Use /help to list commands…" appears instead of a description. There is no filtering and no way to select and use a command | Users cannot find the command they want, and cannot read what it means when they do | High |
| Settings | `/model` | The model in use has no mark, and nothing says what aliases such as `default`, `haiku` and `opusplan` actually run. The key hints are packed into the title and cut off | Users cannot tell the current state or the result of a selection | High |
| Check | `/status` | The column where values start varies by item (only `Session kind` sticks out to the right). For a session being saved, the save location is not shown | Users cannot read the status at a glance or confirm where it is recorded | Medium |
| Running | Input frame at 40 columns | Only the bottom edge of the frame has no corners (also with `NO_COLOR`), the Tip is cut partway, and `Attempt…` in the frame title is cut to a meaningless length | The frame looks broken and the cut text cannot be read | Medium |
| Approval | Right before the approval screen | `Approval required` follows the preceding output with no gap | Users overlook where the decision starts | Low |

## Goals and evaluation method

| Item | Content |
|---|---|
| Users and tasks | First startup → find and use a command → check and change the model → check the status and save location → read the frame while running |
| Baseline state | Debug build of `5c76a8a`, the synthetic model, and the terminal sizes and color conditions above |
| Target | All barriers in the table above are removed, and each flow can be completed by following what the screen says |
| Visual quality target | Order: heading → list (by category) → details of the focused item → key hints. Values start in the same column. No cut-off words; secondary information that does not fit is omitted entirely |
| Conditions to preserve | Existing key operations (switching with Tab, ↑↓, Esc, custom key bindings), backward compatibility of the wire format for model selection in attached sessions, non-interactive output, existing tests |
| Evaluation method | tmux operation and image comparison under the same conditions, checks of results such as files, unit and integration tests and `scripts/verify.sh` |
| Rejection conditions | A main operation becomes impossible, required information is missing, or a test that passed before the change newly fails |
| Unverified assumptions | Evaluation by real users, the real Anthropic API, a real Noa pane, screen readers |

## Design direction

1. Carry over [the previous direction](repl-usability.md#design-direction): the roles of colors (blue = user, cyan = structure, yellow = attention, green = success, red = failure, gray = secondary) and distinctions that do not rely on color alone.
2. Order lists by purpose. The categories in `/help` are built from the same `COMMAND_GROUPS` as the categories in the `/help` overview (Inspect, Settings, Model, …), so that neither can change alone.
3. Show the "now" state with symbols. The current model is `●` and the focus is `›`/`>`. They are readable even without color.
4. When width is short, drop secondary information entirely instead of cutting it in the middle of a word (the Tip, additional key hints, frame title details). Keep the body text and main keys.
5. Write failure messages in the order "what is missing → where to put it → what to do next", and show paths that really exist.

## Main changes

| Screen | Change | Main files |
|---|---|---|
| `/help` commands | A one-line-per-command list with category headings, filtering by typing (name prefix match > partial name match > description match), the full description and `Usage:` wrapped for the focused item, Enter puts `/<command> ` in the input area and closes, an explanation when nothing matches, and Esc clears the filter first | `tui/transcript/help.rs`, `tui/commands.rs`, `tui/transcript/view/input.rs`, `tui/transcript/screens.rs`, `tui/composer/commands.rs` |
| `/model` | `●` on the current row, what each alias resolves to (e.g. `opusplan` → `Opus 5.5 in plan mode, Sonnet 5.5 otherwise`), a bold title and a separate key hint line (dropping `←→ effort` and `● current` first, depending on the width). Attached sessions receive the same information (`current` and `notes` are optional) | `model_controls/picker.rs`, `tui/model_setting.rs`, `model_controls/advisor.rs`, `model_controls/command.rs` |
| `/status` | A blank line before the heading, values aligned with a 12-column item width at 50 columns or more, and `Recording to file` and `File <absolute path>` while saving | `tui/composer/summary.rs`, `tui/composer.rs` |
| First run | When there is no key, show the variable name, the absolute path of the file to create, its permissions (0600) and the next action. Also show the full path when the file cannot be read | `credentials.rs` |
| Input frame | Draw corners on the bottom edge only when the top edge has corners. Do not show a Tip that does not fit. Omit the frame title details if they would be cut to fewer than 12 columns | `tui/prompt/frame.rs` |
| Approval | A blank line before the approval screen | `approval_dialog.rs` |

## Before and after

Captured with the same synthetic model, the same operations and the same terminal sizes. In each image, the left side is `5c76a8a` and the right side is after the change.

| Screen | Image | Change |
|---|---|---|
| `/help` 80×24 | [help-80x24.png](screenshots/ui-completeness/help-80x24.png) | Alphabetical display with 2 lines each → display with 1 line each with category headings, a specific description for every command, and a filter line |
| `/model` 80×24 | [model-80x24.png](screenshots/ui-completeness/model-80x24.png) | No mark for the current model → `●`, what aliases resolve to, and key hints that are not cut |
| `/status` 80×24 | [status-80x24.png](screenshots/ui-completeness/status-80x24.png) | Value columns out of line → the same column, plus a save location row |
| Running 40×14 | [running40-40x14.png](screenshots/ui-completeness/running40-40x14.png) | No corners on the bottom edge, a cut Tip and `Attemp…` → corners, no Tip and `6s` |

## What was verified

We operated the binary after the change from tmux against the synthetic model.

- Type `sav` in `/help` → `Filter: sav` and the matching row → Enter → the input area has `/save ` → type a path → the file is created with `-rw-------` → `/status` shows `File <path>`.
- In `/model`, `●` is on the current row. The → key raises the effort, and `s` applies it to this session only (`Set model to … for this session only`).
- A blank line appears before a write approval. With ↓ Enter (Deny), no file is created and the turn is interrupted.
- At 40×14, the four corners of the frame line up both with color and with `NO_COLOR=1`. While running, the frame title shows only the elapsed seconds.
- Start without a key → write the key to a 0600 file as instructed → `-p` works. With 0644, it reports `cannot read <full path>: use a file owned by the current user with permissions 0600`.
- Tests: `transcript::tests::help` (6 tests), `model_controls::tests::picker`, `tui::composer::tests::wide_status_aligns_every_value_and_names_the_recording_file`, new tests in `credentials`, and updated integration tests (`help::tabs_and_shortcuts`, `reports::while_busy`; in `fullscreen::mouse_controls`, the key hints take 1 more line, so the last row visible at first was changed to `Picker 19`).

### Tests that already failed in this environment before the change

We reproduced the same failures on the baseline `5c76a8a`. They are unrelated to the change.

- `review::tests::workspace_diff_waits_for_replays_to_end` (how git 2.43 handles cherry-pick conflicts).
- `team::reopening::a_background_worker_reopens_the_same_team_and_wakes_an_idle_carried_teammate` (stack overflow in the worker).
- Only when the whole suite runs in parallel, `background::recalled_input::attached_chat_send_now_…` (the hook does not start), `handoff::fork_and_remove::foreground_fork_creates_…` and `plugins::monitors::plugin_monitors_follow_…` sometimes fail. They pass when run alone.
- If variables such as `ANTHROPIC_BASE_URL` in the execution environment, or a global git configuration that requires signing, are inherited, many more unit tests fail. With the variables unset and a HOME whose git configuration does not sign, everything except the first 2 tests above passes, apart from the failures seen only in parallel runs.

## Unverified items and remaining issues

- Not verified in a real Noa pane, with the real Anthropic API or with a screen reader. There is no user evaluation data.
- Many notices (such as `Saved to …` from `/save`) rely on the terminal's automatic wrapping and break in the middle of words at narrow widths.
- The running footer at 40 columns omits `Ctrl+C interrupt` (an intended design from the previous round).
- `/resume` rows have no date or time. `/diff` shows `No changes.` without saying what it compared against.
- When `default` and `opus` refer to the same model, `●` goes on `default`, which is listed first.

To resume this work, take the remaining issues above in order, capturing the screen before each change with the same synthetic model and tmux procedure before proceeding.
