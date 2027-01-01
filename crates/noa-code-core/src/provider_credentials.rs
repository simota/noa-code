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

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::withhold_provider_credentials;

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
