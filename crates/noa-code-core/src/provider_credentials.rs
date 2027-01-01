use std::ffi::OsStr;
use std::process::Command;

pub const PROVIDER_CREDENTIAL_ENV: [&str; 12] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "TYPESAFE_API_KEY",
];

pub fn withhold_provider_credentials(command: &mut Command) {
    for name in PROVIDER_CREDENTIAL_ENV {
        command.env_remove(name);
    }
}

pub fn credential_free_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    withhold_provider_credentials(&mut command);
    command
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{PROVIDER_CREDENTIAL_ENV, credential_free_command, withhold_provider_credentials};

    #[test]
    fn a_credential_free_command_removes_every_listed_variable() {
        let command = credential_free_command("git");
        assert_eq!(command.get_program(), "git");
        for name in PROVIDER_CREDENTIAL_ENV {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none()),
                "{name}"
            );
        }
    }

    #[test]
    fn a_child_starts_without_any_provider_credential_and_keeps_other_variables() {
        let credentials = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_AWS_API_KEY",
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
            "ANTHROPIC_IDENTITY_TOKEN",
            "ANTHROPIC_IDENTITY_TOKEN_FILE",
            "AWS_BEARER_TOKEN_BEDROCK",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
            "OPENAI_API_KEY",
            "TYPESAFE_API_KEY",
        ];
        let mut command = Command::new("/usr/bin/env");
        command
            .env("UNRELATED_FIXTURE", "kept")
            .envs(credentials.map(|name| (name, "withheld-fixture")));
        withhold_provider_credentials(&mut command);
        let output = command.output().unwrap();
        assert!(output.status.success());
        let environment = String::from_utf8(output.stdout).unwrap();
        assert!(environment.contains("UNRELATED_FIXTURE=kept"));
        assert!(!environment.contains("withheld-fixture"), "{environment}");
    }
}
