use serde_json::{Map, Value};

use super::Settings;

pub(super) const KEY: &str = "attribution";
pub(super) const LEGACY_KEY: &str = "includeCoAuthoredBy";
const DEFAULT_PR: &str = "🤖 Generated with noa-code";

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Default,
    Hidden,
    Text(String),
}

struct Resolved {
    line: Line,
    managed: bool,
}

fn configured(layer: &Map<String, Value>, part: &str) -> Option<Line> {
    match layer.get(KEY)? {
        Value::Bool(false) => Some(Line::Hidden),
        Value::Object(values) => values.get(part)?.as_str().map(|text| {
            if text.is_empty() {
                Line::Hidden
            } else {
                Line::Text(text.to_owned())
            }
        }),
        _ => None,
    }
}

impl Settings {
    fn attribution_line(&self, managed: &[Map<String, Value>], part: &str) -> Option<Resolved> {
        if let Some(line) = managed
            .iter()
            .rev()
            .find_map(|layer| configured(layer, part))
        {
            return Some(Resolved {
                line,
                managed: true,
            });
        }
        self.layers
            .iter()
            .rev()
            .find_map(|layer| configured(layer, part))
            .map(|line| Resolved {
                line,
                managed: false,
            })
    }

    pub(crate) fn git_attribution_instructions(&self) -> String {
        let (_, managed) = self.managed_plugins.configuration();
        let commit = self.attribution_line(&managed, "commit");
        let pr = self.attribution_line(&managed, "pr");
        let legacy_off = commit.is_none()
            && pr.is_none()
            && self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get(LEGACY_KEY)?.as_bool())
                == Some(false);
        let resolve = |resolved: Option<Resolved>| {
            resolved.unwrap_or(Resolved {
                line: if legacy_off {
                    Line::Hidden
                } else {
                    Line::Default
                },
                managed: false,
            })
        };
        let (commit, pr) = (resolve(commit), resolve(pr));
        let mut paragraphs = vec![
            match &commit.line {
                Line::Text(text) => format!(
                    "When you create a commit, end the commit message with exactly this attribution, including any trailers:\n{text}"
                ),
                Line::Default => "When you create a commit, end the commit message with this trailer, naming the model you are running as, such as Claude Sonnet 5, or Claude alone when you cannot confirm the exact version:\nCo-Authored-By: <model name> <noreply@anthropic.com>".into(),
                Line::Hidden => "Do not add attribution, such as a Co-Authored-By trailer, to commit messages.".into(),
            },
            match &pr.line {
                Line::Text(text) => format!(
                    "When you create a pull request, end its description with exactly this text:\n{text}"
                ),
                Line::Default => format!(
                    "When you create a pull request, end its description with this text:\n{DEFAULT_PR}"
                ),
                Line::Hidden => "Do not add attribution text to pull request descriptions.".into(),
            },
        ];
        if !(commit.managed && pr.managed) {
            paragraphs.push("The user's own instructions about attribution, such as a CLAUDE.md or memory rule, take precedence over the attribution lines above that managed settings do not set.".into());
        }
        paragraphs.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use noa_code_agent::InstructionSources;

    use super::*;

    fn instructions(user: &str, flag: &str, managed: Option<&str>) -> String {
        let fixture = noa_code_tools::tempdir().unwrap();
        let cwd = fixture.path();
        let (config, policy) = (cwd.join("config"), cwd.join("managed"));
        fs::create_dir(&config).unwrap();
        fs::create_dir(&policy).unwrap();
        fs::write(config.join("settings.json"), user).unwrap();
        if let Some(managed) = managed {
            fs::write(policy.join("managed-settings.json"), managed).unwrap();
        }
        Settings::load_with_managed(
            cwd,
            Some(&config),
            InstructionSources::ALL,
            Some(super::super::read_override(flag.as_ref()).unwrap()),
            &policy,
        )
        .unwrap()
        .git_attribution_instructions()
    }

    #[test]
    fn default_attribution_names_the_model_and_the_noa_code_pull_request_line() {
        let text = instructions("{}", "{}", None);
        assert!(
            text.contains("Co-Authored-By: <model name> <noreply@anthropic.com>"),
            "{text}"
        );
        assert!(text.contains(DEFAULT_PR), "{text}");
        assert!(text.contains("take precedence"), "{text}");
    }

    #[test]
    fn attribution_parts_replace_or_hide_each_line_and_override_the_legacy_switch() {
        let text = instructions(
            r#"{"includeCoAuthoredBy":false}"#,
            r#"{"attribution":{"commit":"Generated with AI\n\nCo-Authored-By: AI <ai@example.com>"}}"#,
            None,
        );
        assert!(
            text.contains("exactly this attribution, including any trailers:\nGenerated with AI"),
            "{text}"
        );
        assert!(text.contains(DEFAULT_PR), "{text}");
        let text = instructions(r#"{"attribution":{"commit":"","pr":""}}"#, "{}", None);
        assert!(
            text.contains("Do not add attribution, such as a Co-Authored-By"),
            "{text}"
        );
        assert!(
            text.contains("Do not add attribution text to pull request"),
            "{text}"
        );
        assert!(!text.contains("<noreply@anthropic.com>"), "{text}");
        let text = instructions(r#"{"attribution":false}"#, "{}", None);
        assert!(
            text.contains("Do not add attribution, such as a Co-Authored-By"),
            "{text}"
        );
        assert!(!text.contains(DEFAULT_PR), "{text}");
    }

    #[test]
    fn include_co_authored_by_false_hides_both_lines_only_without_attribution() {
        let text = instructions(r#"{"includeCoAuthoredBy":false}"#, "{}", None);
        assert!(
            text.contains("Do not add attribution, such as a Co-Authored-By"),
            "{text}"
        );
        assert!(
            text.contains("Do not add attribution text to pull request"),
            "{text}"
        );
        let text = instructions(r#"{"includeCoAuthoredBy":true}"#, "{}", None);
        assert!(text.contains("<noreply@anthropic.com>"), "{text}");
    }

    #[test]
    fn managed_attribution_wins_and_is_not_overridable_by_user_instructions() {
        let text = instructions(
            r#"{"attribution":{"commit":"","pr":""}}"#,
            "{}",
            Some(r#"{"attribution":{"commit":"Org-Trailer: fixture","pr":"Org PR fixture"}}"#),
        );
        assert!(text.contains("Org-Trailer: fixture"), "{text}");
        assert!(text.contains("Org PR fixture"), "{text}");
        assert!(!text.contains("take precedence"), "{text}");
    }
}
