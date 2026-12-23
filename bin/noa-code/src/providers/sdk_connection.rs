use super::{ANTHROPIC_API_KEY, uses_cloud_provider};

#[derive(Clone, Copy, Default)]
pub(crate) enum SdkKeySource {
    Key,
    Helper,
    #[default]
    None,
}

impl SdkKeySource {
    pub(super) fn configured(key: bool, helper: bool) -> Self {
        match (key, helper) {
            (true, _) => Self::Key,
            (false, true) => Self::Helper,
            (false, false) => Self::None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Key => ANTHROPIC_API_KEY,
            Self::Helper => "apiKeyHelper",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SdkConnectionInfo {
    pub(crate) key_source: SdkKeySource,
    pub(crate) served_by_anthropic: bool,
}

impl SdkConnectionInfo {
    pub(super) fn anthropic(key_source: SdkKeySource, base: &str) -> Self {
        Self {
            key_source,
            served_by_anthropic: !uses_cloud_provider()
                && reqwest::Url::parse(base).is_ok_and(|url| {
                    matches!(url.scheme(), "https" | "http")
                        && url.host_str() == Some("api.anthropic.com")
                        && url.port().is_none()
                }),
        }
    }
}
