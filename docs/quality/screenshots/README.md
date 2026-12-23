# Redrawing PTY output

The 6 images `before-*.png` and `after-*.png` are for comparison. They were made by loading the ANSI output recorded from the binaries before and after the change into `@xterm/headless 5.5.0` and drawing it with the same fonts and palette. The images themselves also state this distinction.

The conditions are 44×12 with color and with NO_COLOR, and 80×24 with color, all right after startup. The inputs are `terminal.ansi`, `frames.json` and `result.json` in each of `../evidence/pty-before/` and `../evidence/pty-after/`. Playback runs up to the `output_offset` of the first frame. The images do not capture every state during operation.

- ANSI interpretation: `@xterm/headless@5.5.0`, the specified columns/rows, `allowProposedApi: true`.
- Latin: DejaVu Sans Mono 18px; Japanese: Noto Sans Mono CJK JP 18px.
- Headings/notes: Noto Sans CJK JP 16px/11px.
- Cell: 11×26px. Fixed dark background `#111318`, normal text `#d4d4d4`.
- Drawing: Pillow. The palette details are fixed in `scripts/quality/render_terminal.py`.

Prepare the required drawing dependencies in any working directory, and run the commands from the repository root. Set `NODE_PATH` so that `@xterm/headless@5.5.0` in that environment can be resolved. Do not change the product's Cargo manifest/lock.

```sh
node scripts/quality/replay_terminal.cjs docs/quality/evidence/pty-before ../sqi-rerun/replay before
node scripts/quality/replay_terminal.cjs docs/quality/evidence/pty-after ../sqi-rerun/replay after
python3 scripts/quality/render_terminal.py ../sqi-rerun/replay ../sqi-rerun/images
```

The PNG byte sequence can change with the actual font version or the Pillow environment. Check the guidance text and its position against the ANSI cell data. The fixed palette does not show the contrast of real Noa, so the VQI contrast item remains unverified.

## REPL startup, operation and drafts

[The 40-column operation comparison](repl-workflow-40x12.png) is a window capture of the REPL running in Ghostty on macOS. The version before the change is `4fb815b`. Startup, `/status` and `/help` were compared with the same working directory, model, read permissions, 40×12 size and NO_COLOR.

[Editing wrapped rows](repl-draft-44x12.png) redraws the terminal cells and cursor right after pasting the same 329-character draft into a 44×12 tmux and pressing ↑. To check for recurrence, in addition to comparing the screens, confirm that the character inserted at the editing position and the original draft are included in the actual model request.

After `cargo build --locked -p noa-code`, `python3 scripts/quality/pty_draft_regressions.py --binary target/debug/noa-code` can re-verify editing and handoff at 40×12, 60×16 and 80×24. It goes through exceeding the context, failing to create the handoff target, restoring the draft after success, and resending with a skill attached, in that order.

## Command discovery, model selection and status checks

The 4 images in [ui-completeness/](ui-completeness/) come from pointing the debug builds of `5c76a8a` (left) and after the change (right) at the synthetic model (`scripts/quality/tui_mock_model.py`), recording the screen with `tmux capture-pane -e` right after the same operation in tmux, and drawing it with `scripts/quality/render_tmux.py`. `help`, `model` and `status` are 80×24; `running40` is 40×14, during a run after sending `LONG`. For the comparison, see [ui-completeness.md](../ui-completeness.md#before-and-after).

## Resuming work, questions and narrow panes

The 9 images in [resume-flow/](resume-flow/) come from pointing the debug builds of `e812941` (left) and after the change (right) at the synthetic model (`scripts/quality/tui_mock_model.py`), recording the screen with `tmux capture-pane -e` right after the same operation from tmux with the same HOME, set of sessions and update times, and drawing it with `scripts/quality/render_tmux.py`. This environment has no CJK font, so Japanese titles are drawn as boxes. For the comparison, see [resume-flow.md](../resume-flow.md#before-and-after).

## Inspect reports, empty states and suggested changes

The 6 images in [inspect-reports/](inspect-reports/) come from pointing the debug builds of `835ddfd` (left) and after the change (right) at the synthetic model (`scripts/quality/tui_mock_model.py`), recording the screen with `tmux capture-pane -e` right after the same operation from tmux with a fresh copy of the same HOME and the same synthetic repository, and drawing it with `scripts/quality/render_tmux.py`. For the comparison, see [inspect-reports.md](../inspect-reports.md#before-and-after).
