use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::is_model_access_refusal;
use serde_json::{Map, Value};

use super::{Changes, Checks};
use crate::model_access;
use crate::providers;
use crate::settings::{self, GatewaySettings, Settings};

pub(super) fn save(user: &Path, changes: &Changes) -> io::Result<PathBuf> {
    settings::update_settings_file(user, "settings.json", |object| {
        let env = object
            .entry("env")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| io::Error::other("the env setting is not an object"))?;
        for (key, value) in changes {
            match value {
                Some(value) => env.insert((*key).to_owned(), value.clone().into()),
                None => env.remove(*key),
            };
        }
        Ok(())
    })?;
    Ok(user.join("settings.json"))
}

pub(super) struct Live<'a> {
    pub(super) settings: &'a Settings,
}

impl Checks for Live<'_> {
    async fn credentials(&self, config: &GatewaySettings) -> Result<(), String> {
        providers::aws_credential_provider(providers::aws_verification(config)?)
            .verify()
            .await
            .map_err(|error| error.to_string())
    }

    async fn models(
        &self,
        config: &GatewaySettings,
        models: &[String],
    ) -> Result<Vec<bool>, String> {
        let api = providers::cloud_setup_api(self.settings, config)?;
        let mut invocable = Vec::with_capacity(models.len());
        for model in models {
            invocable.push(match model_access::invoke(&api, model).await {
                Ok(()) => true,
                Err(error) if is_model_access_refusal(&error) => false,
                Err(error) => return Err(format!("Cannot check {model}: {error}")),
            });
        }
        Ok(invocable)
    }
}
