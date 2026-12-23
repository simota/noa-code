# Inspect reports, empty states and suggested changes in the REPL

This record is for developers who use `noa-code` (`repl`) in a Noa pane (40–80 columns). It follows [resuming work, questions and narrow panes](resume-flow.md) and covers the flow of checking the session: what it costs, how full the context is, what is configured and what `/doctor` proposes.

## Barriers to overcome (observed on the real screen before the change)

The baseline is `835ddfd`. We operated it from tmux with the synthetic model (`scripts/quality/tui_mock_model.py`), the same synthetic repository and a fresh copy of the same HOME for each run, at 80×24, 60×16–24, 40×24 and 80×48, with color and with `NO_COLOR=1`.

| Flow | Screen / state | Observation | Impact | Priority |
|---|---|---|---|---|
| Check | `/cost` in the inline REPL | No heading at all: the first line is `Estimated cost:` directly under the previous output. At 40 columns the terminal wraps mid-word and mid-number (`outp` / `ut`, `($0.0` / `007)`) and continuation lines start at column 0, under the labels | Users cannot tell where the report starts or read the per-model amounts | High |
| Check | `/context`, `/doctor`, `/skills`, `/agents`, `/sessions`, `/ide` | Every line is plain text: section titles (`Usage by model:`, `Extensions in this session`, `Context usage`) look the same as values. Lines longer than the pane break mid-word (`Mar` / `kdown`, `CLAUDE_CONFIG_D` / `IR`) | The report is hard to scan; words are cut | High |
| Decide | `/doctor` | Its optional proposal (for example making `auto` the default permission mode) appears under `Approval required`, the heading used for tool calls the agent needs. After Deny it says `The tool call was not run.` | An optional suggestion reads as a required approval, and the result names an action that never existed | Medium |
| Recover | `/diff` with a clean tree | A full-screen viewer opens only to say `No changes.`, without saying what was compared, and needs Esc to close | Users cannot tell whether nothing changed or the comparison was wrong, and lose their place | Medium |
| Recover | `/skills`, `/mcp`, `/sessions` with nothing configured | `No skills available.`, `No MCP servers configured.`, `No saved JSONL sessions in <path>` with no next step. `/sessions` lists only files saved with `/save`, while recorded conversations are under `/resume`, and nothing says so | Users do not know how to add a skill or server, or think their conversations were lost | Medium |

Two remaining issues from the earlier records were checked again: the selected row of the question dialog is already drawn in reverse video (SGR 7 observed), so nothing was changed there, and `/diff` without context is handled above.

## Goals and evaluation method

| Item | Content |
|---|---|
| Users and tasks | Check cost and context during a session → read `/doctor` and decide on its proposals → look for skills, MCP servers and saved sessions → check uncommitted changes |
| Baseline state | Debug build of `835ddfd`, the synthetic model, and the terminal sizes and color conditions above |
| Target | Every inspect report in the inline REPL starts with a heading, separates its sections, and wraps at word boundaries with continuation lines indented under their value. Optional proposals are labelled as optional. Empty states say what was looked at and what to do next |
| Visual quality target | Heading (bold cyan) → rows. A blank line before each section. Continuations hang under the value column, or 2 columns under the row when that column is past half the width. Unbreakable values (paths) continue in place after their label |
| Conditions to preserve | Text and JSON of `-p`, `--plain`, pipes and screen readers (the renderer passes text through unchanged there); the fullscreen report panels; `noa-code mcp list` and `noa-code sessions` output; the approval keys and results; existing tests |
| Evaluation method | tmux operation and image comparison under the same conditions, checking the settings file after each approval choice, unit tests, the same failing-test list on the baseline, and `scripts/verify.sh` |
| Rejection conditions | A main operation becomes impossible, required information is missing, non-interactive output changes, or a test that passes on the baseline newly fails |
| Unverified assumptions | Evaluation by real users, the real Anthropic API, the fonts and themes of a real Noa pane, screen readers |

## Design direction

1. Carry over the earlier direction: cyan = structure, yellow = attention, gray = secondary; no meaning carried by color alone; drop or wrap whole words instead of cutting them.
2. One renderer for every printed report (`tui::print_report`). Reports keep their plain text, so `-p` and the inline REPL say the same thing; only the inline terminal adds structure. No per-screen layout.
3. Structure comes from the text: the first line or a given title is the heading; a line with no indent, no `: `, no double space and no final period that is followed by more lines is a section heading; `Label: value`, `Label  value` and `- item` rows hang their continuations under the value.
4. A heading says what kind of decision is asked. Tool calls the agent needs keep `Approval required`; proposals from `/doctor` and `/usage` read `Suggested change · optional`, and declining them says `Nothing was changed.`
5. Empty states follow "what was looked at → what to do next", using paths and commands that exist.

## Main changes

| Screen | Change | Main files |
|---|---|---|
| All inline reports | New shared renderer: blank line before the report and each section, bold cyan headings, word-boundary wrapping with hanging indent, in-place breaking of long paths. Passes text through unchanged when stdout is not a terminal or a screen reader is enabled | `tui/report_text.rs` (`print_report`, `report_rows`) |
| `/cost` | `Session cost` heading in the inline REPL, the same title as the fullscreen panel | `usage_view/interactive.rs` |
| `/context`, `/doctor` | Rendered through the shared renderer when interactive; `-p` keeps the plain report | `context_view/view.rs` (`show_inline`), `conversation/reports.rs`, `launch/initial_command.rs`, `prompt_loop/*.rs` |
| `/skills`, `/agents`, `/sessions`, `/ide`, `/mcp` (empty) | Shared renderer, with `Skills`, `Subagents` and `MCP servers` headings | `tui/composer/commands.rs`, `tui/composer/read_task.rs`, `prompt_loop/composed.rs`, `mcp/menu.rs` |
| Empty states | `/skills` names both skill folders; interactive `/mcp` names `noa-code mcp add` and `--mcp-config`; `/sessions` says it lists files saved with `/save` and points to `/resume` | `tui/commands.rs`, `mcp/menu.rs`, `tui/composer/commands.rs` |
| `/diff` | With a clean tree and no turn edits, prints `No uncommitted changes: tracked files match the last commit and there are no new files.` inline instead of opening a viewer. Changes still open the file dialog | `tui/diff_panel/dialog.rs`, `tui/composer/diff.rs` |
| Suggested changes | `Suggested change · optional` heading and `Nothing was changed.` after declining, for `permission default`, `read-only permission`, `settings repair`, `instruction repair` and `usage recommendation` | `approval_dialog.rs` |

## Before and after

In each image under `screenshots/inspect-reports/`, the left side is `835ddfd` and the right side is after the change. Both were captured with the same procedure (the same synthetic model, synthetic repository, a fresh copy of the same HOME, terminal size and key input), and the `tmux capture-pane -e` recordings were drawn with `scripts/quality/render_tmux.py`. These are not the fonts and theme of real Noa.

| Image | Before | After |
|---|---|---|
| `cost-80x24.png` (`hello`, then `/cost`) | No heading; per-model rows wrap at column 0 | `Session cost` heading, `Usage by model:` as a section, amounts hang under the value column |
| `cost-40x24-no-color.png` | `outp` / `ut`, `($0.0` / `007)` | Whole words and numbers, continuations indented under each row |
| `doctor-80x48.png` | Section titles look like values; the proposal is headed `Approval required` | Bold cyan section titles; `Suggested change · optional`; the path no longer splits before `.` |
| `empty-states-60x24.png` (`/mcp`, `/skills`) | `No MCP servers configured.` / `No skills available.` | Headings and the next step for each |
| `diff-60x16.png` (`/diff`, clean tree) | Full-screen viewer with `No changes.` | One inline line saying what was compared |
| `sessions-agents-60x24.png` (`/sessions`, `/agents`) | `scra` / `tchpad`, `Mar` / `kdown`, `CLAUDE_CONFIG_D` / `IR` | Word-boundary wrapping, `Subagents` heading, a pointer to `/resume` |

The baseline `/doctor` already separated its sections with blank lines; the change there is the heading style, the wrapping and the proposal heading.

## What was verified

We operated the final binary from tmux against the synthetic model.

- `/cost`, `/context`, `/context all`, `/doctor`, `/skills` (with and without a project skill), `/mcp`, `/agents`, `/sessions`, `/ide` and `/diff` at 80, 60 and 40 columns, with color and with `NO_COLOR=1`. With `NO_COLOR=1` no SGR sequences are written; structure comes from blank lines and indentation.
- `/diff` with an untracked file still opens the `Workspace changes` dialog with the file listed; Esc closes it.
- `/doctor` → the auto-default proposal → ↓ Enter (Deny): `Declined  Nothing was changed.` and no `settings.json` is created. Again → ↑ Enter (Allow): `settings.json` contains `"defaultMode": "auto"`.
- `noa-code mcp list` and `noa-code sessions <dir>` keep their exact output (their tests assert it), and `-p` reports are not passed through the renderer.
- Tests added: `tui::tests::report_text` (4 tests: sections and hanging values, word wrapping and a repeated title, narrow continuation indent, in-place path breaking) and `approval_dialog::tests::doctor_suggestions_read_as_optional_while_tool_calls_still_require_approval`.

### Regression checks

- `scripts/verify.sh` after the change: changes, format, suppressions, boundaries and lint (Clippy `-D warnings`) pass; `related` fails.
- We ran `cargo test -p noa-code --bin noa-code`, `--test session_workflow` and `--test model_failures` with `--no-fail-fast` on the baseline (`835ddfd`, a separate worktree and target) under the same conditions (`ANTHROPIC_*` unset, standard input from `/dev/null`). The baseline fails 42 unit tests, 6 `session_workflow` tests and 1 `model_failures` test. The `related` run after the change fails the same 42 unit tests and the same `model_failures` test; it does not fail 2 of the baseline's `session_workflow` failures and fails 2 others.
- Those 2 (`chat::editor::working_chat_prompt_keeps_the_edited_draft_and_reports_the_running_hook`, `terminal_ui::input_modes::screen_reader_numbered_menus_retry_and_preserve_effort_save_scope`) failed with `terminal fixture timed out` while the baseline build ran on the same machine. Run alone, they pass 3 times out of 3 after the change, and they also pass alone on the baseline.
- The tests failing on both sides cover model catalogs, providers, managed settings, plugin catalogs (an unreachable `catalog.example.test`), auto-mode Git history and background workers; none touches the code changed here.

## Unverified items and remaining issues

- Not verified in a real Noa pane, with the real Anthropic API or with a screen reader. There is no user evaluation data, and we did not measure whether checking the session became faster.
- Section headings are detected from the text. A future report line that looks like a heading (short, no colon, no final period, followed by another line) would be styled as one; reports that need different structure should get a title or explicit rows.
- Startup failures beginning with `noa-code:` and other one-line notices (`Saved to …`, `Cannot change working directory: …`) still rely on the terminal's wrapping.
- `No available IDEs detected.` gives no next step; what makes an IDE detectable was not investigated.
- The fullscreen report panels (`CLAUDE_CODE_NO_FLICKER=1`) wrap at word boundaries but do not hang continuation lines.

To resume this work, take the remaining issues above in order, capturing the screen before each change with the same synthetic model and tmux procedure before proceeding.
