# AGENTS.md

noa-code is a Rust coding-agent harness built to run inside the Noa terminal.
The design and the build order are in `docs/plans/noa-code-harness.md`.

## Architecture

- Cargo workspace: `crates/*` and the thin binary `bin/noa-code`. Rust 1.92 or newer, edition 2024.
- `noa-code-core` holds the provider-neutral types (`Block`, `Message`, `ModelClient`, `Tool`) and depends on no other workspace crate.
- The only workspace dependency allowed for `noa-code-anthropic` and `noa-code-openai` is `noa-code-core`. `noa-code-core`, `noa-code-tools`, `noa-code-agent` and `noa-code-noa` never depend on a provider crate. The `boundaries` step of `scripts/verify.sh` checks the normal dependency trees of these six crates.
- `noa-code-noa` talks to Noa only through OSC 7501, `NOA_RESULT` and `"$NOA_BIN" +ctl`; it never depends on Noa's crates (also `boundaries`).
- Conversation history is append-only: never edit or drop a message already sent to the API. Claude's thinking blocks are bound to the history they came from.
- Change only what the task needs. Unrelated edits go in their own commit.

## Coding

- New behaviour comes with a test for it. To find a feature's code and tests: `docs/feature-map.md`.
- No test is deleted, skipped or `#[ignore]`d, and no lint is silenced with `#[allow]`. The `suppressions` step searches tracked and non-ignored untracked Rust files for `allow` and `ignore` attributes. Review the diff for deleted tests and changes that prevent tests from running.
- No comment in code, except a cited outside constraint, a directive a tool reads (doc comments clap turns into `--help` are one), a `#TODO(agent):` marker, or a licence header.
- Format with `cargo fmt --all`.

## Verification

- Run `scripts/verify.sh` after every change. It checks formatting, suppressions, boundaries and Clippy (`-D warnings`). Changes under `crates/<package>/` or `bin/noa-code/` select tests for those packages and their dependents. See [README](README.md#verification-during-development) for the comparison base and separate Python checks.
- Run `scripts/verify.sh --full` before merging to `main`. The script also selects all workspace tests when a changed path no longer exists, when the root `Cargo.toml` or `Cargo.lock` changes, or when a repository-relative path starts with `scripts/verify.sh`, `.github/` or `rust-toolchain`.
- A failing check is named in the output; its full log is `.verify/<check>.log`, timings are in `.verify/timings`.
- In a sandbox, set `CARGO_NET_OFFLINE=true`. `crates/noa-code-anthropic/tests/http.rs` binds a loopback port, so it fails with `PermissionDenied` inside a sandbox that forbids local binding; run it outside.
- Not covered by any check: secret scanning, a build on Rust 1.92, a request to the live Anthropic API, and the pane state shown inside Noa. Verify those by hand and say so.

## Safety

- Never print, commit or write secrets. Read API keys from the environment or the user's private noa-code/env configuration file. Keep file-sourced keys out of the process environment.
- These need the maintainer's agreement before the change is made: a new dependency or a `Cargo.lock` change, `scripts/verify.sh`, and this file.

## Commits

- Conventional Commits, imperative and under about 72 characters, e.g. `feat: add …`, `docs: …`.

## Discipline — nothing checks these

- Append-only history.
- Change only what the task needs.
- New behaviour comes with a test.
- The comment rule.
- The secret rule and the agreement rule under Safety: CI does not check them; `.github/CODEOWNERS` requests the maintainer's review only for the paths it lists.
