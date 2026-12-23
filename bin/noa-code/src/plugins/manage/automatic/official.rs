use std::io;

use serde_json::{Value, json};

use super::super::{
    MARKETPLACES, Store, marketplace_name, refresh, update_settings_file, utf8_path,
};
use crate::plugins::{local_marketplace, read_registry};
use crate::settings::Settings;

const OFFICIAL_AUTOINSTALL_STATE: &str = "noa_official_marketplace_autoinstall.json";
const OFFICIAL_MARKETPLACE_NAME: &str = "claude-plugins-official";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OfficialMarketplaceAutoInstall {
    AlreadyRegistered,
    SkippedPermanently,
    PreviouslySkipped,
    PreviouslyAttempted,
    BlockedByPolicy,
    Registered,
    Failed(String),
}

impl<'a> Store<'a> {
    pub(crate) async fn reconcile_official_marketplace_autoinstall(
        self,
        settings: &'a Settings,
        source_override: Option<Value>,
    ) -> OfficialMarketplaceAutoInstall {
        let store = self.with_managed(&settings.managed_plugins);
        let Ok(root) = store.registry_root() else {
            return OfficialMarketplaceAutoInstall::Failed("Cannot locate plugin registry".into());
        };
        if let Ok(markets) = store.catalog()
            && markets.contains_key(OFFICIAL_MARKETPLACE_NAME)
        {
            return OfficialMarketplaceAutoInstall::AlreadyRegistered;
        }
        if let Ok(Some(state)) = read_registry(&root, OFFICIAL_AUTOINSTALL_STATE, self.rules) {
            if state["skipped"] == true {
                return OfficialMarketplaceAutoInstall::PreviouslySkipped;
            }
            if state["attempted"] == true {
                return OfficialMarketplaceAutoInstall::PreviouslyAttempted;
            }
        }
        if settings.official_marketplace_autoinstall_disabled() {
            let _ = update_settings_file(&root, OFFICIAL_AUTOINSTALL_STATE, |object| {
                object.insert("skipped".into(), json!(true));
                Ok(())
            });
            return OfficialMarketplaceAutoInstall::SkippedPermanently;
        }
        let source = source_override.unwrap_or_else(
            || json!({"source":"github","repo":"anthropics/claude-plugins-official"}),
        );
        let candidate = json!({"source": source});
        if store
            .check_registered_marketplace(OFFICIAL_MARKETPLACE_NAME, Some(&candidate))
            .is_err()
        {
            return OfficialMarketplaceAutoInstall::BlockedByPolicy;
        }
        let _ = update_settings_file(&root, OFFICIAL_AUTOINSTALL_STATE, |object| {
            object.insert("attempted".into(), json!(true));
            Ok(())
        });
        if matches!(source["source"].as_str(), Some("directory" | "file")) {
            let Some(path) = source["path"].as_str().map(std::path::Path::new) else {
                return OfficialMarketplaceAutoInstall::Failed(
                    "Missing local marketplace path".into(),
                );
            };
            if let Err(error) = local_marketplace(path, self.rules) {
                return OfficialMarketplaceAutoInstall::Failed(error);
            }
            let record = json!({"source": source, "autoUpdate": true});
            return match update_settings_file(&root, MARKETPLACES, |markets| {
                markets
                    .entry(OFFICIAL_MARKETPLACE_NAME.to_owned())
                    .or_insert(record);
                Ok(())
            }) {
                Ok(()) => OfficialMarketplaceAutoInstall::Registered,
                Err(error) => OfficialMarketplaceAutoInstall::Failed(error.to_string()),
            };
        }
        let Ok((location, document)) = store
            .fetch_marketplace(&root, Some(OFFICIAL_MARKETPLACE_NAME), &source)
            .await
        else {
            return OfficialMarketplaceAutoInstall::Failed(
                "Cannot fetch official plugin marketplace".into(),
            );
        };
        if marketplace_name(&document).ok() != Some(OFFICIAL_MARKETPLACE_NAME) {
            return OfficialMarketplaceAutoInstall::Failed(
                "Official marketplace manifest name mismatch".into(),
            );
        }
        match update_settings_file(&root, MARKETPLACES, |markets| {
            if markets.contains_key(OFFICIAL_MARKETPLACE_NAME) {
                return Ok(());
            }
            let path = location.publish(&root, OFFICIAL_MARKETPLACE_NAME)?;
            let mut record = json!({
                "source": source,
                "installLocation": utf8_path(&path).map_err(io::Error::other)?,
                "autoUpdate": true,
            });
            refresh::mark_refreshed(&mut record);
            markets.insert(OFFICIAL_MARKETPLACE_NAME.to_owned(), record);
            Ok(())
        }) {
            Ok(()) => OfficialMarketplaceAutoInstall::Registered,
            Err(error) => OfficialMarketplaceAutoInstall::Failed(error.to_string()),
        }
    }
}
