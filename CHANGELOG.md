# Changelog

## 0.1.0 (unreleased)

- `noa-code -c` skips conversations that are open in another noa-code process, continues the next most recent one and says so.
- The fullscreen renderer keeps the replies and tool results of a turn in the terminal, above each approval and after exit.
- Interactive sessions print the command that resumes them on exit, and Ctrl+C on an empty prompt asks for a second press before exiting.
- `/release-notes` shows this changelog, `/restart` (alias `/update`) restarts noa-code and resumes the session, and the hidden `/heapdump` writes a memory diagnostics file.
- `PushNotification` tool sends a desktop notification and skips it while the terminal is focused, unless `CLAUDE_CODE_DISABLE_NOTIFICATION_PRESENCE_CHECK=1`.
- Syntax highlighting for diffs, code blocks and file previews; turn it off with `syntaxHighlightingDisabled`, or for diffs only with `CLAUDE_CODE_SYNTAX_HIGHLIGHT=false`.
- `~~strikethrough~~` renders on terminals that support it; force it with `CLAUDE_CODE_FORCE_STRIKETHROUGH=1`.
- `:shortcode:` emoji suggestions and replacement in the prompt, controlled by `emojiCompletionEnabled`.
- `fileSuggestion` supplies `@` file completion from your own command.
- `spellcheck` underlines misspelled prompt words with aspell, hunspell or ispell.
- `timeZone` shows interface times in an IANA time zone.
- `copyFullResponse` in the global config makes `/copy` skip its picker.
- Terminal options: `CLAUDE_AX_PREPARK_MS`, `CLAUDE_CODE_ACCESSIBILITY`, `CLAUDE_CODE_BS_AS_CTRL_BACKSPACE`, `CLAUDE_CODE_DISABLE_VIRTUAL_SCROLL`, `CLAUDE_CODE_HIDE_CWD`, `CLAUDE_CODE_RESUME_HINT_COMMAND` and `CLAUDE_CODE_TMUX_TRUECOLOR`.
