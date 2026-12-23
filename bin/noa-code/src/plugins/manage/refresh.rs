use std::time::SystemTime;

use serde_json::Value;

use super::{Failure, Store, SyncMode, plugin_id};
use crate::settings::Settings;

const LAST_REFRESH: &str = "noaLastRefreshedUnixMs";

pub(super) fn remote_marketplace(source: &Value) -> bool {
    matches!(source["source"].as_str(), Some("git" | "github" | "url"))
}

pub(super) fn install_refresh_disabled(settings: &Settings) -> bool {
    settings
        .model_environment("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .as_deref()
        == Some("1")
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

pub(super) fn mark_refreshed(record: &mut Value) {
    if remote_marketplace(&record["source"])
        && let Some(now) = now_ms()
    {
        record[LAST_REFRESH] = Value::from(now);
    }
}

fn recently_refreshed(registration: &Value) -> bool {
    registration[LAST_REFRESH]
        .as_u64()
        .zip(now_ms())
        .and_then(|(then, now)| now.checked_sub(then))
        .is_some_and(|elapsed| elapsed < 30_000)
}

fn refresh_warning(market: &str, error: String) -> String {
    format!("Warning: marketplace not refreshed ({market}). {error}")
}

impl Store<'_> {
    pub(super) async fn refresh_qualified_install(
        self,
        plugin: &str,
        settings: &Settings,
        in_session: bool,
    ) -> Result<Option<String>, Failure> {
        let Some((_, market)) = plugin_id(plugin) else {
            return Ok(None);
        };
        self.check_plugin_installable(plugin)?;
        self.refresh_install_marketplace(market, settings, in_session)
            .await
    }

    pub(super) async fn refresh_install_marketplace(
        self,
        market: &str,
        settings: &Settings,
        in_session: bool,
    ) -> Result<Option<String>, Failure> {
        let policy = self.marketplace_policy()?;
        let declared = policy.declared_marketplaces().get(market);
        let markets = self.catalog()?;
        let registration = markets.get(market);
        let source = match (registration, declared) {
            (Some(record), _) => {
                self.check_registered_marketplace(market, Some(record))?;
                &record["source"]
            }
            (None, Some(declaration)) => {
                self.check_marketplace_source(&declaration.source)?;
                &declaration.source
            }
            (None, None) => {
                self.check_registered_marketplace(market, None)?;
                return Ok(None);
            }
        };
        if !remote_marketplace(source)
            || registration.is_some_and(recently_refreshed)
            || install_refresh_disabled(settings)
        {
            return Ok(None);
        }
        let _mutation = if in_session {
            match self.lock_mutations() {
                Ok(lock) => Some(lock),
                Err(error) => return Ok(Some(refresh_warning(market, error))),
            }
        } else {
            None
        };
        let markets = if in_session { self.catalog()? } else { markets };
        let registration = markets.get(market);
        if registration.is_some_and(recently_refreshed) {
            return Ok(None);
        }
        let result = if let Some(record) = registration {
            self.check_registered_marketplace(market, Some(record))?;
            if !remote_marketplace(&record["source"]) {
                return Ok(None);
            }
            self.update_marketplace(market, record).await
        } else if let Some(declaration) = declared {
            self.sync_declared_marketplace(market, declaration, SyncMode::Refresh)
                .await
                .map(|_| ())
        } else {
            return Ok(None);
        };
        Ok(result.err().map(|error| refresh_warning(market, error)))
    }
}
