use std::ffi::OsString;

use clap::{CommandFactory, Parser};

use super::*;
use crate::{providers, team_panes};

#[test]
fn beta_arguments_support_variadic_and_repeated_values() {
    let cli = Cli::try_parse_from([
        "noa-code",
        "-p",
        "--betas",
        "fixture-unknown",
        "context-1m-2025-08-07",
        "--betas=context-1m-2025-08-07",
        "--",
        "query",
    ])
    .unwrap();
    assert_eq!(cli.arguments.task.as_deref(), Some("query"));
    assert_eq!(
        providers::supported_beta_flags(cli.betas),
        ["context-1m-2025-08-07", "context-1m-2025-08-07"],
    );
    assert!(Cli::try_parse_from(["noa-code", "-p", "query", "--betas"]).is_err());
}

#[test]
fn teammate_mode_flag_is_documented_and_parses_all_modes() {
    let help = Cli::command().render_long_help().to_string();
    assert!(help.contains("--teammate-mode"), "{help}");
    for (arg, expected) in [
        ("in-process", team_panes::Mode::InProcess),
        ("auto", team_panes::Mode::Auto),
        ("tmux", team_panes::Mode::Tmux),
        ("iterm2", team_panes::Mode::Iterm2),
    ] {
        let cli = parse_cli_args(&[
            OsString::from("noa-code"),
            OsString::from("--teammate-mode"),
            OsString::from(arg),
        ]);
        assert_eq!(cli.teammate_mode, Some(expected));
    }
}
