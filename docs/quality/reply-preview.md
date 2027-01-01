# Live preview of held replies

Record of improvements made on 2027-01-01. The baseline commit is `61c416a`. Raw samples are in [evidence/reply-preview](evidence/reply-preview/).

## Performance barrier

The inline REPL shows the part of a reply that is not yet in the scrollback above the input area. When terminal links are on and the reply mentions an issue (`owner/repo#42`), the whole reply is held until it ends, because Markdown that arrives later decides whether the reference is a link. The hold lasts up to 100,000 characters or 1,000 lines (`issue_links::over_limit`).

The input area is redrawn after every network chunk, and `ResponseLine::visible_rows` laid out the whole held text each time to show its last rows. The work grew with the square of the reply: about 80% of the CPU time of the process for a 990-line reply.

## Target and metrics

- **Target:** the time spent on computing the preview, summed over one reply of 990 lines that arrives 20 bytes at a time, falls to 1/100 or less.
- **Refuted by:** a ratio below 100 in any run, or one frame whose rows differ from a whole redraw.
- **Constraint metrics:** CPU time of the real CLI, key echo, and replies that are not held.
- **Not a target:** 100× for the whole process. Without any hold, the same stream uses about 0.5 s of CPU time, so the whole process can gain at most about 5×.

## Change

`Preview` in `bin/noa-code/src/tui/working/response_preview.rs` keeps the rows of the lines that can no longer change, and the Markdown state after them. A frame lays out only the rest.

Why a kept row stays correct: the rows of a line depend on the layout, the lines before it, and, only for the first line of a table, on up to 40 lines after it. `settled_end` therefore leaves out an unfinished line and a trailing table of fewer than 40 lines. The kept rows are used only if the width, the color setting and the starting Markdown state are equal and the held text still starts with the kept text; otherwise everything is laid out again. This is an argument checked by tests, not a machine-checked proof.

## Results

Linux 6.18 VM, 4 logical CPUs, release builds.

| Measure | Before | After | Ratio |
|---|---|---|---|
| Preview computation for one reply, 1,733 frames (n=9, median) | 1,463 ms [1,430, 1,587] | 10.3 ms [9.5, 11.0] | 148× [134, 162] |
| CPU time of the CLI, held reply (n=5, median) | 2,534 ms [2,498, 2,649] | 538 ms [523, 550] | 4.7× |
| CPU time of the CLI, same reply without a reference (n=5, median) | 538 ms [515, 568] | 532 ms [507, 558] | no difference |
| Key echo in the last fifth of a held reply (n=5, median of medians) | 6.9 ms | 5.1 ms | 1.4× |

The first row compares the previous algorithm, kept in the tests as `whole_reply_rows`, with `Preview` in one binary. The other rows compare the two binaries.

## Equality with a whole redraw

| Check | Kind of evidence | Result |
|---|---|---|
| All 6,561 replies of 4 lines from 9 line kinds, 3 frames per line, width 24 | Bounded check | No counterexample |
| 300 random replies with tables of 37 to 42 rows, resizes, color and Markdown changes, and replaced text | Test | No counterexample |
| 200 random held replies: the rows of the preview are the rows committed at the end | Test | No counterexample |
| Bytes laid out are below 1/100 of whole redraws | Test, independent of machine speed | Holds |

Each of these deliberate faults made at least one of these tests fail: ignoring the width, the color, the Markdown state or the held text when reusing rows; settling a table early; settling an unfinished line; and carrying the state of the unfinished part into the next frame. The color fault survived the first version of the tests, whose generator always changed strikethrough together with color. The generator was corrected.

## Limits

- A single line without a line break is still laid out whole on every frame.
- Comparing the held text with the kept text is linear, a memory comparison of at most the hold limit.
- The preview repaints the same rows as before, so the amount of terminal output is unchanged.
- The fullscreen renderer already kept its settled rows (`StreamingRows`) and is unchanged.

## Reproduce

```sh
cargo test -p noa-code --bin noa-code response_preview
cargo test --release -p noa-code --bin noa-code lays_out -- --nocapture
python3 scripts/quality/bench_streaming.py --binary <before> --binary <after> --output held.json
python3 scripts/quality/bench_streaming.py --binary <before> --binary <after> --unlinked --output unheld.json
```

`<before>` and `<after>` are `target/release/noa-code` built at `61c416a` and at this change. The second command prints the ratio; the other tests do not depend on timing.
