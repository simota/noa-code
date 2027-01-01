use super::commands::HELP;

pub(crate) fn command_help(topic: &str, advisor_enabled: bool) -> String {
    let detail = match topic.strip_prefix('/').unwrap_or(topic) {
        "" | "help" | "commands" => {
            let doctor = if crate::doctor::enabled() {
                " /doctor"
            } else {
                ""
            };
            let advisor = if advisor_enabled { " /advisor" } else { "" };
            return format!(
                "{HELP}\nCtrl+C clears · Ctrl+D deletes\nOn an empty draft, press Ctrl+D twice to exit.\n\n\
                 /help  Show shortcuts and commands\n\
                 Inspect   /status{doctor} /debug /context /usage /diff /review /security-review /btw /tasks /workflows /focus\n\
                 Settings  /config /keybindings /terminal-setup /tui /scroll-speed /hooks /memory\n\
                 Model     /model{advisor} /effort /fast /autocompact\n\
                 Workspace /init /cd /add-dir /mcp\n\
                 Access    /permissions /plan · Shift+Tab cycle mode\n\
                 Agents    /agents /team /skills /skill /skill-doctor /skill - /reload-skills /plugin /reload-plugins\n\
                 Schedule  /loop\n\
                 Sessions  /sessions /resume /rename /color /clear /branch /bg /fork /subtask /rewind /compact /handoff\n\
                 Save      /copy /save /export\n\
                 Leave     /exit\n\
                 Details   /help <command> or /help keys"
            );
        }
        "keys" => concat!(
            "Editing keys\nEnter sends the draft.\nAlt+Enter or Ctrl+J inserts a newline.\n",
            "Type \\ then Enter to insert a newline in place of the backslash.\n",
            "Alt+T (Option+T on macOS) opens the session's thinking options. Ctrl+T toggles the task checklist.\n",
            "Ctrl+O opens the conversation transcript.\n",
            "Ctrl+G or Ctrl+X Ctrl+E opens the input in an external editor. Use /keybindings to customize it.\n",
            "Ctrl+S stashes the draft. Press it again with an empty input to restore the draft.\n",
            "Ctrl+_ or Ctrl+Shift+- undoes the last draft edit.\n",
            "Ctrl+K/U/W cut to the end of the line, start of the line, or previous whitespace. Ctrl+Y pastes the cut text. Alt+Y cycles earlier cuts.\n",
            "Ctrl+V pastes a clipboard image at the cursor. Alt+V or Cmd+V also works when passed through by the terminal.\n",
            "Press Ctrl+X Ctrl+K twice within 3 seconds to stop background subagents.\n",
            "While working, Enter queues the next input. Ctrl+X Enter submits without accepting a completion.\n",
            "↑ from the first line returns queued input to the draft.\n",
            "Ctrl+Enter or Ctrl+X Ctrl+S sends queued messages with the draft. Esc interrupts and keeps the draft.\n",
            "← opens background sessions when the draft is empty.\n",
            "Tab completes a slash command. Press again for the next match.\n",
            "↑↓ moves through lines, then history.\nHome / End moves to either line end.\n",
            "Ctrl+R searches prompt history.\n",
            "Ctrl+C clears the draft.\nCtrl+D deletes at the cursor.\nOn an empty draft, press Ctrl+D twice to exit."
        ),
        "status" => "/status\nShow model, permissions and workspace.",
        "focus" => "/focus\nToggle the fullscreen view of the latest prompt, tools, and reply.",
        "tui" => "/tui [classic|fullscreen]\nShow or switch the terminal renderer.",
        "scroll-speed" => "/scroll-speed\nPreview and save the mouse wheel speed in fullscreen.",
        "doctor" | "checkup" => {
            "/doctor [prompt-audit [path]]\nDiagnose setup or audit instructions."
        }
        "debug" => {
            "/debug [description]\nEnable session debug logs and investigate a runtime issue."
        }
        "skill-doctor" => {
            "/skill-doctor\nShow listed skills, estimated listing cost and invocation counts."
        }
        "init" => {
            "/init [focus]\nInspect the project and create or suggest improvements to CLAUDE.md."
        }
        "team-onboarding" => {
            "/team-onboarding [focus]\nGenerate an onboarding guide for new teammates from this repository."
        }
        "insights" => "/insights [focus]\nAnalyse recent sessions and write an HTML report.",
        "release-notes" => {
            "/release-notes [version]\nShow the changelog, for one version or for all of them."
        }
        "restart" | "update" => {
            "/restart\nRestart noa-code and resume this session, which applies an installed update. Alias: /update."
        }
        "heapdump" => {
            "/heapdump\nWrite a memory diagnostics file to ~/Desktop, or to your home directory without one."
        }
        "powerup" => "/powerup [topic]\nLearn noa-code features through short interactive lessons.",
        "team" => {
            "/team\nChoose a teammate to message or switch back to the lead. Alt+Down also opens the list. Up/Down selects, Enter opens, and x stops a teammate. From the lead prompt, type @name followed by your message. Tab completes active names."
        }
        "reload-skills" => "/reload-skills\nReload skills and commands from disk.",
        "plugin" | "plugins" | "marketplace" => crate::plugins::SESSION_HELP,
        "reload-plugins" => "/reload-plugins [--force]\nApply pending changes to loaded plugins.",
        "output-style" => {
            "/output-style [name]\nList output styles or select a style for this project."
        }
        "theme" => "/theme [name]\nPreview and select a terminal color theme.",
        "loop" | "proactive" => {
            "/loop [interval] [prompt]\nRepeat a prompt while this session is open."
        }
        "usage" | "cost" => {
            "/usage\nShow this session's recorded tokens, API time and estimated cost. Use /stats for local activity."
        }
        "stats" => {
            "/stats\nShow activity across local sessions. In print mode, show the current session's usage."
        }
        "config" | "settings" => {
            "/config [key=value ...]\nChange model, output style, thinking, auto-compaction, or file checkpoint settings. Use /config --help to list keys."
        }
        "keybindings" => "/keybindings\nOpen the personal keyboard shortcuts file.",
        "terminal-setup" => {
            "/terminal-setup\nInstall the terminal shortcut for inserting a newline with Shift+Enter."
        }
        "statusline" => {
            "/statusline [description | clear]\nGenerate or remove a personal status line script."
        }
        "memory" => "/memory\nEdit instruction files and configure auto memory.",
        "mcp" => {
            "/mcp\nInspect MCP servers or change which servers are enabled for this project. Use /mcp reconnect all to retry failed servers."
        }
        "ide" => "/ide\nConnect to an editor for this workspace or disconnect it.",
        "agents" => "/agents\nShow where to create and edit subagent definitions.",
        "tasks" | "bashes" => {
            "/tasks\nList background tasks. Use /tasks <ID or name> for details or /tasks stop <ID or name> to stop one."
        }
        "workflows" => {
            "/workflows\nWatch, pause, resume, stop, restart, or save dynamic workflow runs. Use /workflows <ID> for details or /workflows run <name> [args] to start one."
        }
        "deep-research" => {
            "/deep-research <question>\nRun the bundled deep-research dynamic workflow across multiple search and verification angles."
        }
        "workflow-authoring" => {
            "/workflow-authoring\nLoad the reference for writing and editing dynamic workflow JavaScript scripts."
        }
        "permissions" | "allowed-tools" => {
            "/permissions [mode | auto-mode | recently-blocked]\nShow loaded permission rules, edit auto mode settings, or review denied operations."
        }
        "auto-mode-setup" => {
            "/auto-mode-setup\nDraft auto mode rules for this project and review them before saving."
        }
        "plan" => {
            "/plan [description]\nEnter plan mode and optionally start planning. Press Shift+Tab to cycle modes."
        }
        "model" => {
            "/model [name]\nChoose a model for the conversation. Press s in the picker to keep it session-only."
        }
        "advisor" if advisor_enabled => {
            "/advisor [model|off]\nChoose the consultation model. Press s in the picker to keep it session-only."
        }
        "effort" => {
            "/effort [level|status]\nChoose the reasoning effort. Use status to show the effective level."
        }
        "fast" => "/fast [on|off]\nChange the inference speed on supported Claude models.",
        "autocompact" => {
            "/autocompact [auto|tokens]\nShow or set the automatic compaction window for the current Claude model."
        }
        "diff" => {
            "/diff\nCompare the workspace with HEAD, including untracked files.\nIn fullscreen, run /diff again to close the live pane."
        }
        "review" => {
            "/review\nReview workspace changes independently.\nAttach findings to the next prompt."
        }
        "security-review" => {
            "/security-review\nAnalyze branch changes against origin's default branch for security vulnerabilities.\nAttach findings to the next prompt."
        }
        "hooks" => "/hooks\nBrowse configured hooks by event and inspect their sources.",
        "skills" => {
            "/skills\nList available skills.\nThe selected skill is marked.\nStart a terminal prompt with up to six skill names to share the trailing arguments."
        }
        "skill" | "skill -" => {
            "/skill <name>\nApply a skill to the next prompt.\nList names with /skills.\nClear the selection with /skill -."
        }
        "sessions" => {
            "/sessions [directory]\nList saved sessions by number.\nUse /resume <number> to open one."
        }
        "resume" | "continue" => {
            "/resume [ID, name, or path]\nChoose or open a saved conversation.\nA number from /sessions opens that entry."
        }
        "rename" => "/rename [name]\nSet the session name. Omit it to use the first task.",
        "list-agents" | "peers" => "/list-agents [query]\nList other reachable local sessions.",
        "color" => {
            "/color [red|blue|green|yellow|purple|orange|pink|cyan|default]\nChange this session's input color. Omit the color to pick one at random."
        }
        "clear" | "reset" | "new" => {
            "/clear [name]\nStart a fresh conversation. Optionally name the previous one."
        }
        "branch" => "/branch [name]\nCopy the current conversation and switch to the copy.",
        "bg" | "background" => {
            "/bg [prompt]\nContinue this conversation in the background. Use noa-code attach to reopen it."
        }
        "fork" => {
            "/fork [prompt]\nCopy this conversation to a background session, or start a conversation fork when agent view is off."
        }
        "subtask" => {
            "/subtask <prompt>\nRun a background subagent that inherits this conversation."
        }
        "rewind" | "undo" | "checkpoint" => {
            "/rewind\nChoose a prompt or return to the session before /clear. Press Esc twice to open the same menu. In plain mode, use /rewind previous to return."
        }
        "compact" => "/compact [focus]\nSummarize earlier context and continue in this session.",
        "context" => "/context [all]\nShow context usage and optionally the instruction files.",
        "goal" => {
            "/goal [condition|clear]\nSet a completion condition and check it after each turn. Use /goal to see its status."
        }
        "btw" => {
            "/btw [question]\nAsk about the conversation without adding to its history.\nOmit the question to read the latest answer."
        }
        "recap" => "/recap\nShow or generate a recap of the current conversation.",
        "copy" => {
            "/copy [N]\nCopy the Nth most recent assistant response.\nChoose a block or the full response when the picker opens."
        }
        "add-dir" => {
            "/add-dir <path>\nAdd a working directory or load skills from a subdirectory. Use Tab to complete the path."
        }
        "cd" => {
            "/cd <path>\nMove the current conversation to another working directory. Use Tab to complete the path."
        }
        "handoff" => {
            "/handoff [path]\nStart a fresh context with a summary\nof this conversation. Supply a new path\nto save the new session."
        }
        "save" => "/save <path>\nSave this session to a new file.\nLater turns are recorded there.",
        "export" => {
            "/export [path]\nExport the conversation. With a path, save to a new file. Without a path, choose clipboard or file."
        }
        "sandbox" => "/sandbox\nShow and change how Bash commands use the sandbox.",
        "import" => {
            return format!(
                "/import\n{}",
                <crate::import_config::Arguments as clap::CommandFactory>::command()
                    .get_about()
                    .expect("import description")
            );
        }
        "setup-bedrock" => "/setup-bedrock\nSet up Amazon Bedrock as the model provider.",
        "setup-vertex" => "/setup-vertex\nSet up Google Vertex AI as the model provider.",
        "exit" | "quit" => "/exit\nLeave this session.",
        _ => "Unknown help topic.\nUse /help to list commands.\nUse /help keys for editing.",
    };
    detail.to_owned()
}
