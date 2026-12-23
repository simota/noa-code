use super::aws::{bedrock_also_uses_mantle, bedrock_region, region_source_label};
use super::claude_platform::{
    claude_google_cloud_destination, claude_google_cloud_location, claude_google_cloud_project,
};
use super::environment::{
    BEDROCK, CLAUDE_AWS, CLAUDE_AWS_WORKSPACE, CLAUDE_GOOGLE_CLOUD, CLAUDE_GOOGLE_CLOUD_WORKSPACE,
    FOUNDRY, FOUNDRY_RESOURCE, MANTLE, VERTEX, VERTEX_PROJECT,
};
use super::foundry::foundry_destination;
use super::{display_endpoint, google::vertex_region, non_empty, switched_on, value};
use crate::settings::{GatewaySettings, enabled_switch};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::providers) enum CloudProvider {
    Bedrock,
    Mantle,
    Vertex,
    Foundry,
    ClaudeAws,
    ClaudeGoogleCloud,
}

impl CloudProvider {
    pub(super) const ALL: [Self; 6] = [
        Self::Bedrock,
        Self::Foundry,
        Self::ClaudeAws,
        Self::ClaudeGoogleCloud,
        Self::Mantle,
        Self::Vertex,
    ];

    pub(in crate::providers) fn environment(self) -> [&'static str; 3] {
        match self {
            Self::Bedrock => BEDROCK,
            Self::Mantle => MANTLE,
            Self::Vertex => VERTEX,
            Self::Foundry => FOUNDRY,
            Self::ClaudeAws => CLAUDE_AWS,
            Self::ClaudeGoogleCloud => CLAUDE_GOOGLE_CLOUD,
        }
    }

    pub(in crate::providers) fn selected(
        mut value: impl FnMut(&str) -> Option<String>,
    ) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| {
            value(provider.environment()[0])
                .as_deref()
                .is_some_and(enabled_switch)
        })
    }

    pub(in crate::providers) fn configured(config: &GatewaySettings) -> Option<Self> {
        Self::selected(|key| value(config, key))
    }

    pub(in crate::providers) fn from_process_environment() -> Option<Self> {
        Self::selected(|key| std::env::var(key).ok())
    }

    pub(in crate::providers) fn base(self) -> &'static str {
        self.environment()[1]
    }

    pub(in crate::providers) fn auth_id(self) -> &'static str {
        match self {
            Self::Bedrock => "bedrock",
            Self::Mantle => "mantle",
            Self::Vertex => "vertex",
            Self::Foundry => "foundry",
            Self::ClaudeAws => "anthropicAws",
            Self::ClaudeGoogleCloud => "anthropicGoogleCloud",
        }
    }

    pub(in crate::providers) fn authentication_fields(
        self,
        config: &GatewaySettings,
    ) -> Vec<(&'static str, String)> {
        let (provider, base_label, skip_label) = match self {
            Self::Bedrock => (
                if bedrock_also_uses_mantle(config) {
                    "Amazon Bedrock + Amazon Bedrock (Mantle)"
                } else {
                    "Amazon Bedrock"
                },
                "Bedrock base URL",
                "AWS auth skipped",
            ),
            Self::Mantle => (
                "Amazon Bedrock (Mantle)",
                "Amazon Bedrock (Mantle) base URL",
                "Amazon Bedrock (Mantle) auth skipped",
            ),
            Self::Vertex => ("Google Vertex AI", "Vertex base URL", "GCP auth skipped"),
            Self::Foundry => (
                "Microsoft Foundry",
                "Microsoft Foundry base URL",
                "Microsoft Foundry auth skipped",
            ),
            Self::ClaudeAws => (
                "Claude Platform on AWS",
                "Claude Platform on AWS base URL",
                "Claude Platform on AWS auth skipped",
            ),
            Self::ClaudeGoogleCloud => (
                "Claude Platform on Google Cloud",
                "Claude Platform on Google Cloud base URL",
                "Claude Platform on Google Cloud auth skipped",
            ),
        };
        let [_, endpoint, bypass] = self.environment();
        let mut fields = vec![("API provider", provider.into())];
        if let Some(base) = non_empty(config, endpoint).and_then(|base| display_endpoint(&base)) {
            fields.push((base_label, base));
        }
        match self {
            Self::Bedrock | Self::Mantle => {
                let region = bedrock_region(config);
                let suffix = region_source_label(region.source);
                fields.push(("AWS region", format!("{}{suffix}", region.name)));
            }
            Self::Vertex => {
                if let Some(project) = non_empty(config, VERTEX_PROJECT) {
                    fields.push(("GCP project", project));
                }
                fields.push(("Default region", vertex_region(config)));
            }
            Self::Foundry => {
                if let Some(resource) = non_empty(config, FOUNDRY_RESOURCE) {
                    fields.push(("Microsoft Foundry resource", resource));
                }
            }
            Self::ClaudeAws => {
                if let Some(workspace) = non_empty(config, CLAUDE_AWS_WORKSPACE) {
                    fields.push(("Workspace ID", workspace));
                }
                fields.push(("AWS region", bedrock_region(config).name));
            }
            Self::ClaudeGoogleCloud => {
                if let Some(workspace) = non_empty(config, CLAUDE_GOOGLE_CLOUD_WORKSPACE) {
                    fields.push(("Workspace ID", workspace));
                }
                if let Some(project) = claude_google_cloud_project(config) {
                    fields.push(("GCP project", project));
                }
                fields.push(("GCP location", claude_google_cloud_location(config)));
            }
        }
        if switched_on(config, bypass) {
            fields.push((skip_label, String::new()));
        }
        fields
    }

    pub(in crate::providers) fn destination(self, config: &GatewaySettings) -> Option<String> {
        match self {
            Self::Foundry => foundry_destination(config).ok().map(|(base, _)| base),
            Self::ClaudeGoogleCloud => claude_google_cloud_destination(config)
                .ok()
                .map(|(base, _)| base),
            _ => non_empty(config, self.base()),
        }
    }
}
