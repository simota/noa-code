# Resuming work, answering questions and status display in narrow panes

This record is for developers who use `noa-code` (`repl`) in a Noa pane (40–80 columns). Following [command discovery, model selection and status checks](ui-completeness.md), it covers the flow of returning to interrupted work and the places where people get stuck along the way.

## Barriers to overcome (observed on the real screen before the change)

The baseline is `e812941`. We operated it from tmux with a synthetic model (`scripts/quality/tui_mock_model.py`), the same synthetic repository and HOME, at 80×24, 60×16 and 40×14, with color and with `NO_COLOR=1`. We prepared 5 sessions (2 completed, 1 interrupted, 1 with no reply because of a 401, 1 left open in another terminal) and staggered their update times to 40 minutes, 2 hours, 1 day and 3 days ago.

| Flow | Screen / state | Observation | Impact | Priority |
|---|---|---|---|---|
| Resume | Right after `/resume`, `--continue` or `-r` | Only the same frame as at startup appears. The screen does not show which conversation was opened, or what was last asked and answered | Users cannot confirm that they returned to the right conversation, so they cannot write the next request | High |
| Select | The `/resume` list | Each row has only a title. Conversations with the same name (2 named `EDIT write notes`) cannot be told apart. The date and time, the count, interruption or failure, the current conversation, and use in another terminal are not shown. Nothing explains what Enter does | Users must preview conversations one by one to choose which to return to | High |
| Recover | Selecting a conversation that is in use, or `--continue` / `-r` | `Cannot open session: operation would block` (the raw OS error text) | The cause (another process has it open) and the remedy are unclear | High |
| Select | Selecting the current conversation | The same `operation would block` as above | It looks like a failure even though it is the current conversation | Medium |
| Question | A single-choice question | Choices have `[ ]` checkboxes, so it looks as if several can be selected. `Other` has no description | Users misunderstand how to choose and what will result | Medium |
| Question | The tool row after answering | The answer is buried after the full question text, as in `└ ✓  - Which storage backend should …? JSON files` | It is hard to see what was chosen | Medium |
| Status | The status line and startup frame at 40 columns | Model names are cut where they can no longer be identified, as in `● Ready · workspace-write · claude-son…` and `Model  anthropic / claude-sonnet-5…` | Users cannot tell which model is in use | Medium |
| Recover | `/save` failure (nonexistent folder) | `Cannot save session: No such file or dir` / `ectory (os error 2)`. It gives neither the destination nor a remedy, and breaks in the middle of a word | Users cannot tell what is missing or what to do next | Medium |

## Goals and evaluation method

| Item | Content |
|---|---|
| Users and tasks | Return to interrupted work (choose from the list → open → confirm what was being done → continue). Understand the situation and go back after choosing a conversation that is in use or current. Answer the agent's questions and check the answers later. Read the status in a narrow pane. |
| Baseline state | Debug build of `e812941`, the synthetic model, and the terminal sizes, color conditions and set of sessions above |
| Target | All barriers in the table above are removed: the list alone is enough to choose the conversation to return to, the last exchange is visible right after opening, and on failure the screen shows the cause and the next action |
| Visual quality target | List rows read "title (left) → state, age and count (right-aligned, dim)". At narrow widths, the count is dropped first and then the age; the state stays. On resume, use the same `You` / `●` notation as the conversation, up to 2 and 3 lines. Show where text was cut with `…`. Wrap notices at word boundaries |
| Conditions to preserve | Existing key operations (Space, Ctrl+R/A/W/B, `/` search, pasting a PR URL, j/k), the numbered lists for screen readers and `--plain`, the output of `/sessions`, the session file format, the detailed `/status` display, and callers that depend on the lock's `ErrorKind::WouldBlock` |
| Evaluation method | tmux operation and image comparison under the same conditions, checks of the screen, files and lock state after each operation, unit and PTY integration tests, and `scripts/verify.sh` |
| Rejection conditions | A main operation becomes impossible, required information is missing, or a test that passes on the baseline newly fails |
| Unverified assumptions | Evaluation by real users, the real Anthropic API, the fonts and themes of a real Noa pane, screen readers |

## Design direction

1. Carry over [the previous direction](ui-completeness.md#design-direction) (the roles of colors, symbols that mark "now", dropping whole pieces of secondary information when width is short, and "what → why → what next" for failures).
2. Put the information needed for choosing in the list row. The title goes on the left; the deciding details (state, age, count) are right-aligned and dim, which separates the strength of primary and secondary information. Do not write a state for normal completion; write only states that need attention (`current`, `in use`, `interrupted`, `no reply`, `failed` and so on).
3. Implement the list's secondary information as a feature of the shared selection menu (separated by `MENU_DETAIL`), and do not create a layout per screen.
4. Right after resuming, show the last request and the beginning of the reply in the conversation's own notation (`You`, `●`), with a way into the full text (Ctrl+O). Do not show this in `/status`.
5. List key hints starting with the main action (Enter), and describe toggles by the result of pressing them (`Ctrl+A all projects` ⇔ `Ctrl+A this project`).

## Main changes

| Screen | Change | Main files |
|---|---|---|
| `/resume` list | The title includes the count (`· 6 sessions`). The key hints are now `Enter resume · Space preview · … · Esc cancel`, and toggle labels change with the state. The search field text is condensed to `Type to filter or paste a PR URL`. The state, age and count are right-aligned and dim on each row; at narrow widths the count is dropped first and then the age | `sessions/catalog.rs` (`picker_label`), `tui/menu.rs` (`menu_row`), `tui/menu/event_loop.rs`, `tui/session_picker.rs`, `session_picker.rs` |
| Current conversation in `/resume` | Instead of failing, it shows `Already in this session. Run /resume again to switch to another one.` and returns | `session_picker.rs` |
| Conversation in use | A failure to take the lock (`WouldBlock`) now reads `it is open in another noa-code process; exit it there with /exit, or choose another session`. The error kind is unchanged. The REPL wraps it at word boundaries | `noa-code-agent/src/session/resume.rs`, `conversation/background.rs` |
| Right after resuming | Below the startup frame, show the last request (`You`, up to 2 lines), the beginning of the reply that followed (`●`, up to 3 lines without Markdown symbols and code blocks) and `Ctrl+O shows the full conversation`. When there is no reply (interrupted or failed), show only the request | `tui/composer.rs` (`last_exchange`), `tui/composer/summary.rs` |
| Questions | Single choice uses `( )` / `(•)`; multiple choice keeps `[ ]` / `[x]`. `Other` has `Type your own answer`. The row after answering is `Storage: JSON files` (header: answer; notes use `Note:`) | `tui/questionnaire.rs`, `runtime/tool_display.rs` |
| Narrow status | The model name uses the first form that fits, in the order `anthropic / claude-sonnet-5-5` → `claude-sonnet-5-5` → `sonnet-5-5`. If none fits, it moves to the second line (after `Saved`). The startup frame chooses in the same order | `tui/status.rs` (`model_names`), `tui/composer/summary.rs` |
| `/save` failure | `Cannot save to missing/dir/s.jsonl: the folder missing/dir does not exist. Create it, or choose another path.` (relative paths inside the working directory; existing files and insufficient permissions also get a remedy). Wrapped at word boundaries | `conversation.rs` (`save_failure`) |

## Before and after

In each image under `screenshots/resume-flow/`, the left side is `e812941` and the right side is after the change. Both were captured with the same procedure (the same synthetic model, synthetic repository, HOME, set of sessions and update times, terminal size and key input), and the `tmux capture-pane -e` recordings were drawn with `scripts/quality/render_tmux.py`. These are not the fonts and theme of real Noa. This environment has no CJK font, so Japanese titles are drawn as boxes in the images (the terminal cells are correct; the strings below are the recorded terminal text).

| Image | Before | After |
|---|---|---|
| `picker-80x24.png` | 6 rows with titles only. No distinction between current, in use, interrupted and no reply | `current · just now · 1 task`, `in use · …`, `no reply · 40m ago · …`, `interrupted · 2h ago · …`, `3d ago · 1 task` |
| `picker-40x14.png` | Same as above | `summarize the cra…  current · just now`, `explain the ret…  interrupted · 2h ago` (the count is dropped and the state stays) |
| `resumed-80x24.png` | Frame only | Below the frame: `You  TOOLS inspect the workspace layout`, `● I read the files. …`, `Ctrl+O shows the full conversation` |
| `continue-40x14.png` | Frame only, `claude-sonnet-5…`, `claude-…` | The last request and the beginning of the reply, with `claude-sonnet-5-5` on the second status line |
| `inuse-80x24.png` | `Cannot open session: operation would block` | States that another process has it open and that `/exit` releases it |
| `ask-80x24.png` | `[ ]` and `Other` without a description | `( )` and `Other  Type your own answer` |
| `asked-80x24.png` | `└ ✓  - Which storage backend …? JSON` / `files` | `└ ✓  Storage: JSON files` |
| `start-40x14.png` | `claude-sonnet-5…`, `claude-son…` | `claude-sonnet-5-5`, `sonnet-5-5` |
| `save-error-40x14.png` | `No such file or dir` / `ectory (os error 2)` | The destination, the missing folder and the next action |

## What was verified

We operated the final binary from tmux against the synthetic model (a real PTY; tmux draws the terminal).

- List (80×24, 40×14, and 60×18 with `NO_COLOR=1`): Ctrl+A changes it to `All projects` and `Ctrl+A this project`, and pressing it again reverts it. Typing `retry` → one line reading `Filter: retry` → Esc clears the search → `retry` again → Enter opens the interrupted conversation, with `Last turn  interrupted` in the frame, `You  SLOW explain the retry policy`, no reply line, and `■ STOPPED` on the input frame. With `NO_COLOR=1`, the secondary information on the right uses only the dim attribute (SGR 2), and the selected row is shown in reverse video.
- Filter by `inspect` and open a completed conversation → the last request and the beginning of the reply → Ctrl+O opens the full text.
- Select a conversation left open in another tmux → a failure with an explanation, then back to the input area with the original conversation unchanged. Opening the same conversation with `-r <ID>` → exits with `noa-code: cannot resume …: it is open in another noa-code process; …`. A unit test confirmed that it can be opened after the lock is released.
- Select the current conversation (`current`) → `Already in this session. …` (wrapped at a word boundary at 60 columns), and the conversation stays as it was.
- Question: choose `JSON files` with ↓ Enter → the tool row reads `Storage: JSON files`, and the result sent to the model is as before (the body of `User answers` is unchanged).
- `/save <nonexistent folder>/s.jsonl` → 3 lines with the relative path and a remedy. No file is created.
- At 40×14, the model name is readable in the status line and the startup frame, both right after startup and after a reply.
- Tests: added `opening_a_session_held_by_another_process_explains_how_to_free_it` (agent), `a_resumed_banner_recalls_the_last_request_and_reply_but_status_does_not`, `menu_rows_right_align_details_and_drop_the_least_important_first`, `narrow_status_shortens_the_model_name_before_clipping_it`, `question_answers_lead_with_each_header_and_the_chosen_answer` and `save_failures_name_the_path_and_the_next_step`, an extension of `catalog_orders_newest_first_and_reports_status_and_last_task`, and the PTY integration test `resuming_from_the_picker_names_each_session_and_recalls_the_last_exchange`. Expectations updated to match intended display changes: `[ ]` → `( )` in questions (`narrow_questions_show_every_word_and_map_rows_to_their_option`), and the wording of the list's search field (`resume_picker_previews_and_renames_the_highlighted_session`, `resume_name_finds_other_git_worktrees_and_asks_for_a_choice_on_ambiguity`).

### Regression checks

- We ran `cargo test -p noa-code -p noa-code-tools -p noa-code-agent --no-fail-fast` on the baseline (`e812941`) and after the change under the same conditions (a `TMPDIR` of the same length, `ANTHROPIC_*` unset, standard input from `/dev/null`). There were 93 failures on the baseline and 92 after the change; 91 of them are common to both (they do not pass in this environment even on the baseline).
- Only 1 test failed solely after the change: `background::recalled_input::attached_chat_send_now_submits_the_draft_after_existing_queued_input`. Run alone 3 times, it passed 1 time after the change. On the baseline it also failed all 6 times when run alone, so this change is not the cause. The 2 tests that failed only on the baseline passed after the change.
- In intermediate runs, the following 2 kinds of failure occurred only after the change.
  - `max_prose_width_wraps_live_and_saved_replies_but_keeps_code_tables_and_print`: the reply excerpt shown on resume ignored `maxProseWidth` (a real regression). Fixed by limiting the excerpt width to `maxProseWidth`.
  - 2 of the 3 tests in `agents_view::grouping`: the temporary directory path was 1 character longer than on the baseline, so the path in the heading was cut with `…`. With a short `TMPDIR`, all 3 pass.

## Unverified items and remaining issues

- Not verified in a real Noa pane, with the real Anthropic API or with a screen reader. There is no user evaluation data, and we did not measure whether choosing and resuming became faster.
- `--continue` selects the most recently used conversation even when it is in use, and fails (the wording is improved, but the behaviour was not changed to choose the next most recent conversation).
- Startup failures beginning with `noa-code:` still rely on the terminal's automatic wrapping and break in the middle of words. So do many notices inside the REPL (this time, only `/save` and `/resume` failures are wrapped).
- The display right after resuming in fullscreen mode (`CLAUDE_CODE_NO_FLICKER=1`) was not verified.
- The synthetic model now also responds to title generation (`scripts/quality/tui_mock_model.py`). The titles of the interrupted and 401 conversations are synthetic text, not titles from a real model.

To resume this work, take the remaining issues above in order, capturing the screen before each change with the same synthetic model and tmux procedure before proceeding.
