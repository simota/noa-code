use std::path::{Path, PathBuf};
use std::time::Duration;

use noa_code_anthropic::{GatewayModel, parse_gateway_models};
use serde_json::{Value, json};

use crate::providers::{Backend, uses_cloud_provider};
use crate::settings::{self, Settings};

pub(crate) const DISCOVERY_ENABLED: &str = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY";
pub(crate) const DISCOVERY_TIMEOUT: &str = "CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS";
const CACHE_FILE: &str = "gateway-models.json";
const DEFAULT_TIMEOUT_MS: u64 = 3000;

pub(crate) async fn load(settings: &Settings, profile: Option<&Path>) -> Vec<GatewayModel> {
    if settings.model_environment(DISCOVERY_ENABLED).as_deref() != Some("1")
        || uses_cloud_provider()
    {
        return Vec::new();
    }
    let Ok(api) = Backend::Anthropic.api_for(Some(settings)) else {
        return Vec::new();
    };
    let client = api.anthropic_client();
    let Ok(Some(catalog)) = client.gateway_model_catalog() else {
        return Vec::new();
    };
    let timeout_ms = settings
        .model_environment(DISCOVERY_TIMEOUT)
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|timeout| *timeout > 0)
        .unwrap_or(DEFAULT_TIMEOUT_MS);
    let cache = profile.map(cache_directory);
    let endpoint = catalog.endpoint().as_str();
    match catalog.list(Duration::from_millis(timeout_ms)).await {
        Ok(models) => {
            if let Some(cache) = &cache {
                save_cache(cache, endpoint, &models);
            }
            models
        }
        Err(_) => cache
            .and_then(|cache| read_cache(&cache, endpoint))
            .unwrap_or_default(),
    }
}

fn cache_directory(profile: &Path) -> PathBuf {
    profile.join("cache").join("noa-code")
}

fn read_cache(directory: &Path, endpoint: &str) -> Option<Vec<GatewayModel>> {
    let directory = directory.canonicalize().ok()?;
    let bytes = settings::read_file(&directory.join(CACHE_FILE), Some(&directory)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    if value["endpoint"].as_str()? != endpoint {
        return None;
    }
    parse_gateway_models(&value)
}

fn save_cache(directory: &Path, endpoint: &str, models: &[GatewayModel]) {
    let data = json!(
        models
            .iter()
            .map(|model| json!({
                "id": model.id,
                "display_name": model.display_name,
                "description": model.description
            }))
            .collect::<Vec<_>>()
    );
    let value = json!({"endpoint": endpoint, "data": data});
    if value.to_string().len() > settings::MAX_BYTES {
        return;
    }
    let _ = settings::update_settings_file(directory, CACHE_FILE, |cache| {
        *cache = value.as_object().expect("gateway cache object").clone();
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_cache_is_scoped_to_the_gateway_endpoint() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let directory = cache_directory(workspace.path());
        let first_endpoint = "https://first.example.test/v1/models";
        let second_endpoint = "https://second.example.test/v1/models";
        let models = vec![GatewayModel {
            id: "gateway/claude-fixture".into(),
            display_name: Some("Fixture".into()),
            description: None,
        }];
        save_cache(&directory, first_endpoint, &models);
        assert_eq!(read_cache(&directory, first_endpoint), Some(models));
        assert_eq!(read_cache(&directory, second_endpoint), None);
        save_cache(&directory, first_endpoint, &[]);
        assert_eq!(read_cache(&directory, first_endpoint), Some(Vec::new()));
    }
}
