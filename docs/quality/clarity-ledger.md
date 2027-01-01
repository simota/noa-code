# Clarity ledger

Scope: ambiguity (one thing that can be read or computed in more than one way) and redundancy (the same rule kept in more than one place, or code nothing uses) in the whole workspace as of `2af352c`.
States: suspected, confirmed, being fixed, fixed/awaiting verification, resolution confirmed, kept with a reason, on hold.
Kinds of change: **P** keeps behaviour and only makes it clearer, **D** fixes a confirmed defect, **S** changes the specification by the maintainer's decision.

Verdict: **not complete, stopped**. Every confirmed item that could be settled from the code, tests and documents is resolved. No decision is open, but the areas under "Not surveyed" have not been read.

## Resolution confirmed

| ID | Location | What diverged or was repeated | Effect | Fix and kind | Verification |
|---|---|---|---|---|---|
| C1 | Child command launches in `noa-code-tools`, `noa-code-anthropic` and `bin/noa-code` | Each launch carried its own list of provider credentials, and the lists differed: some left out the Foundry key and token, others `TYPESAFE_API_KEY` | A credential hidden from one child command was visible to another | One list and one function in `crates/noa-code-core/src/provider_credentials.rs`. D | `noa-code-core` `provider_credentials`; the extended Bash worker test fails on the old code |
| C2 | `crates/noa-code-tools/src/powershell.rs` | Bash returned the output printed before a timeout and PowerShell discarded it; both had their own result formatting | The model could not see where a PowerShell command stopped | PowerShell uses Bash's formatting. D | `powershell_timeout_keeps_the_output_printed_before_it` (not run against the old code, which visibly dropped the buffer) |
| C3 | `noa-code-agent`, `-anthropic`, `-core`, `-tools` public functions | Nine functions had no caller, and nine instruction loaders were only used by tests | The public API suggested entry points the product does not use | Unused functions removed; loaders still needed are test helpers. P | Clippy and the instruction tests |
| C4 | `bin/noa-code/src/launch/turns/sdk_input/` | Session start hooks and the input wait answered the same idle SDK requests and compared the same selection fields separately | A request added to one would be missed in the other | `selection.rs`. P | `session_workflow` SDK tests |
| C5 | `bin/noa-code/src/plugin_reload/auto_update.rs` | Two schedulers reloaded settings with the same steps | As C4 | `StoreInputs`. P | `bin/noa-code` plugin tests |
| C6 | `review/attached.rs`, `tui/file_preview/attached.rs` | The same private FIFO type twice | As C4 | `background_sessions::PrivateFifo`. P | `session_workflow` |
| C7 | About ten files | Markup escaping, the effective uid, Unix seconds, Base64, the Markdown indent rule and the descriptor flag call had several definitions | Escaping rules could drift apart | `noa-code-core` `markup` and `effective_uid`; `wall_clock::unix_seconds`; existing helpers reused. P | `markup` tests and the full suite |
| C8 | `bin/noa-code/src/settings/env_allowlist.rs` | `ENABLE_AUTO_MODE_ENV` named a setting that is accepted and has no effect | Read as an active switch | Internal name is now `LEGACY_ENABLE_AUTO_MODE_ENV`; the variable is unchanged. P | Clippy |
| C9 | `MCP_TIMEOUT` in `noa-code-tools` and three places in `bin/noa-code/src/mcp*` | `0` meant the 30-second default when connecting and an immediate timeout when waiting for startup; the default was written 13 times | `MCP_TIMEOUT=0` started servers and did not wait for them | One parser, `mcp::startup_timeout_from`; `0` is the default everywhere. D | `a_startup_timeout_of_zero_or_an_invalid_value_means_the_default`; `a_zero_mcp_timeout_still_waits_for_a_server_that_starts_slowly` fails with the old parsing |
| C10 | `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS` in the advisor, tool search and `mcp serve` | The advisor accepted `1`, `true`, `yes`, `on`; tool search only `1` and `true` | `yes` turned off one beta and left the other on | `Settings::experimental_betas_disabled`. D | `experimental_betas_switch_accepts_every_enabled_word` |
| C11 | `DISABLE_PROMPT_CACHING` in `settings/caching.rs` and `settings/global_config.rs` | Requests turn caching off only for `1`; the workflow stagger treated `true` as off too | With `true`, requests were cached and siblings started without the stagger that lets them share the cache | The stagger asks the same function as the requests. D | `workflow_stagger_is_skipped_only_when_prompt_caching_is_really_off` |
| C12 | `brief.rs`, `settings/compaction.rs`, `settings/context_window.rs`, `settings/environment.rs` | The `1`/`true`/`yes`/`on` rule was written out again | As C4 | `enabled_switch`, which now uses `noa_code_core::env::switch`. P | Settings tests |
| C13 | `plugins/git.rs`, `plugins/command.rs`, `settings/local.rs`, `settings/permission_files.rs`, `mcp/catalog.rs`, `mcp/profiles.rs`, `launch/base_tools.rs`, `launch/file_state.rs` | The SHA-256 command, the list of plugin component paths, opening the private permission state (three times), connection batch sizes, `CLAUDE_AUTO_BACKGROUND_TASKS` and `CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME` were each implemented more than once | As C4 | One function each. P | Full suite |
| C14 | `bin/noa-code/src/review.rs` | `git show-ref --verify` was used to look for `CHERRY_PICK_HEAD` and `REVERT_HEAD`; Git 2.43 does not treat them as references there, so the answer was "no operation" | `/diff` and review read a half-finished cherry-pick or revert | `git rev-parse --verify --quiet`. D | `workspace_diff_waits_for_replays_to_end` failed on every run on Git 2.43 before the fix |
| C15 | `attached_chat_send_now_submits_the_draft_after_existing_queued_input` | The test sent its interrupt without waiting for the hook whose start it asserts | The result depended on timing | The test waits for the hook first; its expectations are unchanged. P | Repeated runs, alone and in the full suite |
| C16 (was H2) | `noa-code-core` `provider_credentials`; `api_key_helper.rs`, `custom_headers_helper.rs`, `mcp/headers.rs`, `plugins/hosted.rs`, `plugins/command.rs` | `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` reached Bash and other child commands, and five kinds of helper command received every provider credential while `otelHeadersHelper` received none | A command the user did not mean to trust with model access could read it | The maintainer decided that no child or helper command receives them. Both names joined the shared list and the five helpers use it. S | `auth::helper_environment` (three tests) and the Bash worker test fail on the old code |
| C17 | `end_conversation.rs`, `mcp/search.rs`, `setup_wizards/configure.rs` | The release in a Claude model name was parsed twice and the context suffix stripped in three places; `EndConversation` knew only `[1m]`, the others `[1M]` too | With the extended context disabled, a model named with `[1M]` lost `EndConversation` | `noa-code-core` `model_name`. D | `model_support_ignores_either_spelling_of_the_context_suffix` fails on the old code |
| C18 | `launch_model.rs`, `launch/`, `first_routing.rs`, `mcp/prompts.rs`, `background_tasks/`, `plugins/manage*`, `plugins/installation.rs`, `settings/local.rs`, `telemetry/tool_events.rs`, `print_output/results.rs`, `tui/questionnaire.rs`, `js_sandbox/worker/globals.rs`, `conversation*`; `noa-code-agent` `model_fallback`, `TaskInput`, `SessionTiming`; `noa-code-tools` `bash/prepare.rs` | Among 122 near-duplicate pairs, 38 repeated a rule: the backend a saved session implies (six times), model choice for local commands, the current fallback model, the state of a background task, opening an existing plugin registry, whether managed settings let an installation apply, and similar | As C4 | One function for each rule. P | The full suite |
| C19 | `plugin_monitors_follow_the_interactive_session_and_skill_triggers` | The test looked once for the killed monitor as soon as the session exited, before the system had reaped it | Failed in 9 of 60 runs under load before C17 and C18, and in 14 of 60 after | The test waits up to five seconds for the process to go; a monitor that stays still fails it. P | 120 runs under the same load |
| C20 | `terminal_help_tabs_browse_builtins_and_available_custom_commands` | The test opened `/help` without waiting for the MCP server whose prompt it expects there | Failed once in CI; with a server that starts a second late it failed before C18 too | The session starts with `MCP_CONNECTION_NONBLOCKING=0`; the expectations are unchanged. P | Passes with the same slow server |
| C21 (was H1) | `noa-code-noa` `control_command()` | `noa +ctl` withheld four credential names, not the shared twelve | Eight credentials reached Noa | The shared list, through a new dependency on `noa-code-core`, which adds one line to `Cargo.lock`. S, decided by the maintainer | `noa_control_starts_without_any_provider_credential` |
| C22 (was H3) | `settings/environment.rs`, `settings/plugins.rs`, `plugins/catalog.rs`, `plugins/manage*`, `tui/status.rs`, `launch/turns/turn_work.rs` | Any non-empty `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `0` included, stopped pull request lookups and generated titles; only `1` stopped plugin updates and refreshes | `true` left plugin traffic on | Any non-empty value stops all of them, and settings win over the process everywhere. S, decided by the maintainer | `any_nonempty_nonessential_traffic_value_also_stops_plugin_updates` |
| C23 (was H4) | `noa-code-tools` `tool_options.rs`, `settings/permissions.rs`, `launch/workspace_settings.rs` | `CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR` did not accept `on`; `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1` in the process could not be switched off in settings | Differed from the other switches | Both follow the common switch, and settings win over the process. S, decided by the maintainer | `bash_returns_to_the_project_directory_when_the_option_is_on`, `startup_failure_results_can_be_switched_off_in_settings`; the order of the two sources by hand, with a managed minimum version |
| C24 (was H5) | `plugins/manage/automatic.rs` | `first-party-plugins` and `claude-tag-plugins` have trusted skills but do not update unless `autoUpdate` is set, without a test saying so | Could be read as an omission | The maintainer decided to keep it. P | `settings_preference_overrides_registry_and_defaults_only_for_official_sources` covers both names |

## On hold: a decision is needed

None.

## Kept, with the reason

| Item | Reason |
|---|---|
| Header variable list for HTTP hooks; lists in `plugins/eval.rs`, `console_login.rs`, `cloud_gateway/shell.rs`, `background_gateway.rs` | Each answers a different question (what may be expanded, what an evaluation needs, what a login replaces) |
| MCP protocol versions in the client and in `mcp serve`; image JSON in both providers and the SDK output | Separate wire contracts that can change independently |
| `launch/turns.rs` and `startup_input.rs` SDK request handling | They act on a running turn and on a session that does not exist yet |
| Plugin panel settings load; daemon FIFO registration | Different load mode; different lifetime and cleanup |
| `LEGACY_PIPE`, `COMPARISON_PIPE` and other legacy names | Needed to talk to older workers and saved settings |
| Process-environment fallbacks beside settings lookups in `tools` | `noa-code-tools` is also used without the settings layer |
| Clock helpers in other units; `nonempty_text`/`nonempty_string`; `quantile` in three measurement scripts | Different failure behaviour, crate boundaries, or scripts meant to be reproducible alone |
| Git environment hardening in worktrees, plugins, evaluations and permission checks | Different threat models |
| Entry points used only by tests (`with_idle_timeout`, `preload_skills`, `default_tools*` and similar) | The tests check behaviour that has no cheaper entry |
| Building the terminal input in `launch/composer_setup.rs` and `launch/execution_model.rs` | A shared builder needs about fourteen inputs, named at both calls, which is as long as the calls it replaces |
| Long matching field lists in `launch/` (`BaseTools`, `LaunchFlags`, `Conversation`, turn contexts) | One side builds the value and the other takes it apart; the compiler checks both |
| Shell keyword lists in hook conditions and permission rules | The permission parser rejects `{` and `}` before the list is used, and `]]` cannot start a command in the hook parser, so both reject the same commands |
| Minimum model versions for tool search and for ending a conversation | Different capabilities with different minimums |
| `eq` in two hook configuration files; unsupported-platform messages in `shutdown.rs` | A few lines on unrelated types |
| The other 84 near-duplicate pairs, apart from those with their own row | Parameter lists, struct fields and destructuring that the compiler checks; trait methods with a fixed signature; calls that pass the same arguments; menus and messages with different text; platform variants in `sandbox.rs`; word lists of different languages in `tui/syntax.rs` |
| Task states in hook input and in `/tasks` | Hook input reports a task that waits for approval as `running`; `/tasks` says `awaiting approval`. The hook values are an outside contract, and no test or document shows the difference to be a mistake |
| Error exits that record the background session state, in `launch/turns/sdk_input*` | The record is already one function; only the exit type differs |
| Running `headersHelper` in four places | Credentials are now handled alike, but trust checks, process groups, variables and error text differ |
| The managed policy helper still receives the environment unchanged | The administrator installs it, and the decision on C16 did not name it |

## Surveyed

- Every production function of the workspace, by comparing bodies for exact duplicates and seven-line windows for near duplicates. All 122 pairs found were read and judged (C18 and "Kept").
- Public functions of the library crates with no caller outside tests.
- Environment variables read in more than one production file, comparing how each site interprets the value.
- README statements about limits, defaults and timeouts (a sample of about twenty), paths in `docs/feature-map.md`, `.github/CODEOWNERS` and the Markdown links.
- Python scripts, for duplicate functions.

## Not surveyed

- Most function bodies, line by line, in particular `tui/`, `conversation/`, `background_sessions/` and `plugins/eval/`.
- Error messages and `--help` text, saved session formats, and README statements outside the sample.
- Redundancy between test cases, and repetition shorter than seven lines or with renamed variables.

Next: judge the shorter pairs above, then read the directories in the order listed.

## Method rules learned

- Run tests in an empty environment. Variables of the calling session changed results in the first run.
- Compare values, not only names: list every reader of a setting and what each does with `0`, an empty string, `true` and `on`.
- Compare lists that serve one purpose member by member. Identical-body search cannot find lists that have already drifted.
- Before calling a failing test flaky, run it alone several times and read the assertion. C14 was first assumed to be flaky and was a real defect.
- Check that a setting is read from the source a test uses. `MCP_TIMEOUT` is read only from the process environment, so a settings-based test could not exercise it.
- Do not widen a setting's accepted values because another setting accepts them. Only two readings of the same setting are a defect. Widening needs the maintainer's decision, as in C23.
