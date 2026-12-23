use crate::timeouts::TimeoutSettings;

pub const DISABLE_STREAM_DAMAGE_CHECK: &str = "CLAUDE_CODE_DISABLE_STREAM_DAMAGE_CHECK";
pub const DISABLE_NONSTREAMING_FALLBACK: &str = "CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK";
pub const NONSTREAMING_TIMEOUT_RETRIES: &str = "CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES";
pub const GATEWAY_HINT_HEADERS: &str = "CLAUDE_CODE_GATEWAY_HINT_HEADERS";
pub const ALWAYS_ENABLE_EFFORT: &str = "CLAUDE_CODE_ALWAYS_ENABLE_EFFORT";
pub const DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT: &str =
    "CLAUDE_CODE_DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT";
pub const DISABLE_BEDROCK_CONTENT_TYPE_GUARD: &str =
    "CLAUDE_CODE_DISABLE_BEDROCK_CONTENT_TYPE_GUARD";
pub const DISABLE_REPLAYED_THINKING_PROBE: &str = "CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE";
pub const FINE_GRAINED_TOOL_STREAMING: &str = "CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING";
pub const DISABLE_INTERLEAVED_THINKING: &str = "DISABLE_INTERLEAVED_THINKING";
pub const CERT_STORE: &str = "CLAUDE_CODE_CERT_STORE";
pub const DISABLE_RESPONSE_COMPRESSION: &str = "CLAUDE_CODE_DISABLE_RESPONSE_COMPRESSION";
pub const GZIP_REQUEST_BODIES: &str = "CLAUDE_CODE_GZIP_REQUEST_BODIES";
pub const NODE_EXTRA_CA_CERTS: &str = "NODE_EXTRA_CA_CERTS";
pub const PROXY_VARIABLES: [&str; 4] = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];
pub(crate) const GZIP_MINIMUM_BODY_BYTES: usize = 64 * 1024;
pub(crate) const REQUEST_CLASS_HEADER: &str = "x-claude-code-request-class";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestClass {
    #[default]
    Main,
    Subagent,
    Compaction,
    Auxiliary,
}

impl RequestClass {
    pub fn name(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Subagent => "subagent",
            Self::Compaction => "compaction",
            Self::Auxiliary => "auxiliary",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Main,
            Self::Subagent,
            Self::Compaction,
            Self::Auxiliary,
        ]
        .into_iter()
        .find(|class| class.name() == name)
    }
}

fn switch(lookup: impl Fn(&str) -> Option<String>, name: &str) -> bool {
    lookup(name)
        .as_deref()
        .and_then(noa_code_core::env::switch)
        .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CertStore {
    pub bundled: bool,
    pub system: bool,
}

impl Default for CertStore {
    fn default() -> Self {
        Self {
            bundled: true,
            system: true,
        }
    }
}

impl CertStore {
    pub fn parse(value: &str) -> Self {
        let sources = value
            .split(',')
            .map(str::trim)
            .filter(|source| !source.is_empty());
        let mut store = Self {
            bundled: false,
            system: false,
        };
        for source in sources {
            if source.eq_ignore_ascii_case("bundled") {
                store.bundled = true;
            } else if source.eq_ignore_ascii_case("system") {
                store.system = true;
            }
        }
        if store.bundled || store.system {
            store
        } else {
            Self::default()
        }
    }

    pub(crate) fn bundled_roots(self) -> Vec<reqwest::Certificate> {
        if !self.bundled {
            return Vec::new();
        }
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|der| reqwest::Certificate::from_der(der).expect("bundled root certificate"))
            .collect()
    }

    pub(crate) fn apply(self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let roots = self.bundled_roots();
        if self.system {
            builder.tls_certs_merge(roots)
        } else {
            builder.tls_certs_only(roots)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestFeatures {
    pub always_effort: bool,
    pub header_less_bedrock_as_sse: bool,
    pub skip_bedrock_content_type_guard: bool,
    pub skip_replayed_thinking_probe: bool,
    pub fine_grained_tool_streaming: Option<bool>,
    pub skip_interleaved_thinking: bool,
}

impl RequestFeatures {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            always_effort: switch(&lookup, ALWAYS_ENABLE_EFFORT),
            header_less_bedrock_as_sse: switch(&lookup, DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT),
            skip_bedrock_content_type_guard: switch(&lookup, DISABLE_BEDROCK_CONTENT_TYPE_GUARD),
            skip_replayed_thinking_probe: switch(&lookup, DISABLE_REPLAYED_THINKING_PROBE),
            fine_grained_tool_streaming: lookup(FINE_GRAINED_TOOL_STREAMING)
                .as_deref()
                .and_then(noa_code_core::env::switch),
            skip_interleaved_thinking: switch(&lookup, DISABLE_INTERLEAVED_THINKING),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkOptions {
    pub timeouts: TimeoutSettings,
    pub skip_stream_damage_check: bool,
    pub gateway_hints: Option<bool>,
    pub client_certificate: Option<crate::mtls::ClientCertificate>,
    pub skip_nonstreaming_fallback: bool,
    pub nonstreaming_timeout_retries: Option<u32>,
    pub features: RequestFeatures,
    pub cert_store: CertStore,
    pub uncompressed_responses: bool,
    pub gzip_request_bodies: bool,
}

impl Default for NetworkOptions {
    fn default() -> Self {
        Self {
            timeouts: TimeoutSettings::default(),
            skip_stream_damage_check: false,
            gateway_hints: None,
            client_certificate: None,
            skip_nonstreaming_fallback: false,
            nonstreaming_timeout_retries: None,
            features: RequestFeatures::default(),
            cert_store: CertStore::default(),
            uncompressed_responses: false,
            gzip_request_bodies: true,
        }
    }
}

impl NetworkOptions {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            timeouts: TimeoutSettings::from_lookup(&lookup),
            skip_stream_damage_check: switch(&lookup, DISABLE_STREAM_DAMAGE_CHECK),
            gateway_hints: lookup(GATEWAY_HINT_HEADERS)
                .as_deref()
                .and_then(noa_code_core::env::switch),
            client_certificate: crate::mtls::ClientCertificate::from_lookup(&lookup),
            skip_nonstreaming_fallback: switch(&lookup, DISABLE_NONSTREAMING_FALLBACK),
            nonstreaming_timeout_retries: lookup(NONSTREAMING_TIMEOUT_RETRIES)
                .as_deref()
                .and_then(noa_code_core::env::number)
                .map(|retries| u32::try_from(retries).unwrap_or(u32::MAX)),
            features: RequestFeatures::from_lookup(&lookup),
            cert_store: lookup(CERT_STORE)
                .as_deref()
                .map(CertStore::parse)
                .unwrap_or_default(),
            uncompressed_responses: switch(&lookup, DISABLE_RESPONSE_COMPRESSION),
            gzip_request_bodies: lookup(GZIP_REQUEST_BODIES)
                .as_deref()
                .and_then(noa_code_core::env::switch)
                .unwrap_or(true)
                && lookup(NODE_EXTRA_CA_CERTS).is_none_or(|value| value.trim().is_empty())
                && PROXY_VARIABLES
                    .iter()
                    .all(|name| lookup(name).is_none_or(|value| value.trim().is_empty())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_damage_check_switch_reads_any_casing() {
        let read = |value: &'static str| {
            NetworkOptions::from_lookup(|name| {
                (name == DISABLE_STREAM_DAMAGE_CHECK).then(|| value.to_owned())
            })
        };
        assert!(read("TRUE").skip_stream_damage_check);
        assert!(!read("0").skip_stream_damage_check);
    }

    #[test]
    fn request_feature_switches_read_their_variables() {
        let read = |name: &'static str, value: &'static str| {
            NetworkOptions::from_lookup(|key| (key == name).then(|| value.to_owned())).features
        };
        assert!(read(ALWAYS_ENABLE_EFFORT, "1").always_effort);
        assert!(read(DISABLE_BEDROCK_CONTENT_TYPE_DEFAULT, "1").header_less_bedrock_as_sse);
        assert!(read(DISABLE_BEDROCK_CONTENT_TYPE_GUARD, "true").skip_bedrock_content_type_guard);
        assert!(read(DISABLE_REPLAYED_THINKING_PROBE, "1").skip_replayed_thinking_probe);
        assert!(read(DISABLE_INTERLEAVED_THINKING, "1").skip_interleaved_thinking);
        assert_eq!(
            read(FINE_GRAINED_TOOL_STREAMING, "0").fine_grained_tool_streaming,
            Some(false)
        );
        assert_eq!(
            read(ALWAYS_ENABLE_EFFORT, "1").fine_grained_tool_streaming,
            None
        );
        assert_eq!(read(ALWAYS_ENABLE_EFFORT, "0"), RequestFeatures::default());
    }

    #[test]
    fn the_cert_store_reads_its_sources_and_defaults_to_both() {
        let both = CertStore {
            bundled: true,
            system: true,
        };
        assert_eq!(NetworkOptions::from_lookup(|_| None).cert_store, both);
        assert_eq!(
            CertStore::parse("bundled"),
            CertStore {
                bundled: true,
                system: false,
            }
        );
        assert_eq!(
            CertStore::parse(" System "),
            CertStore {
                bundled: false,
                system: true,
            }
        );
        assert_eq!(CertStore::parse("system,bundled"), both);
        assert_eq!(CertStore::parse("nss"), both);
        assert_eq!(CertStore::parse(""), both);
        let read = |value: &'static str| {
            NetworkOptions::from_lookup(|name| (name == CERT_STORE).then(|| value.to_owned()))
                .cert_store
        };
        assert_eq!(read("bundled"), CertStore::parse("bundled"));
    }

    #[test]
    fn only_the_bundled_source_carries_the_mozilla_roots_and_every_store_builds() {
        assert!(CertStore::parse("bundled").bundled_roots().len() > 100);
        assert!(CertStore::parse("system").bundled_roots().is_empty());
        for sources in ["bundled", "system", "bundled,system"] {
            CertStore::parse(sources)
                .apply(reqwest::Client::builder())
                .build()
                .unwrap();
        }
    }

    #[test]
    fn compression_switches_follow_their_variables_proxies_and_extra_ca_certs() {
        let read = |pairs: &'static [(&'static str, &'static str)]| {
            NetworkOptions::from_lookup(|name| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            })
        };
        let default = read(&[]);
        assert!(default.gzip_request_bodies);
        assert!(!default.uncompressed_responses);
        assert!(read(&[(DISABLE_RESPONSE_COMPRESSION, "1")]).uncompressed_responses);
        assert!(!read(&[(GZIP_REQUEST_BODIES, "0")]).gzip_request_bodies);
        assert!(read(&[(GZIP_REQUEST_BODIES, "1")]).gzip_request_bodies);
        assert!(!read(&[("https_proxy", "http://proxy.test:8080")]).gzip_request_bodies);
        assert!(!read(&[("ALL_PROXY", "http://proxy.test:8080")]).gzip_request_bodies);
        assert!(!read(&[(NODE_EXTRA_CA_CERTS, "/fixture/ca.pem")]).gzip_request_bodies);
        assert!(read(&[("HTTPS_PROXY", " ")]).gzip_request_bodies);
    }
}
