use crate::support::cli::noa_code_command;
use crate::support::workspace::Workspace;
use std::process::Command;

pub(super) const PR_LOOKUP: &str = r#"set -eu
[ "$1" = pr ]
if [ "$2" = merge ]; then
  touch fixture-merged
  exit 0
fi
[ "$2" = view ]
[ "$GH_HOST" = github.com ]
[ -z "${GH_REPO+x}" ]
touch fixture-lookup
branch=$(git symbolic-ref --short HEAD)
state=OPEN
if [ -e fixture-merged ]; then state=MERGED; fi
printf '{"headRefName":"%s","state":"%s","url":"https://github.com/team/app/pull/42","reviewDecision":"APPROVED"}\n' "$branch" "$state"
"#;

pub(super) fn pr_footer_fixture(workspace: &Workspace) -> Command {
    workspace.init_git();
    workspace.git(&["remote", "add", "origin", "git@github.com:team/app.git"]);
    let fake = workspace.path("gh");
    noa_code_tools::subprocess::write_started_script(&fake, PR_LOOKUP).unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(config.join("settings.json"), r#"{"disableAgentView":true}"#).unwrap();
    let path = std::env::join_paths(
        std::iter::once(workspace.0.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("PATH", path)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env_remove("GH_HOST")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env("FORCE_HYPERLINK", "1")
        .env("TERM", "xterm");
    command
}
