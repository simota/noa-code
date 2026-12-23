use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noa_code_core::ModelError;
use serde_json::Value;

use super::ini::ini_section;
use super::timestamp::parse_timestamp;
use super::{AwsCredentialProvider, AwsCredentials, aws_domain, http_client};
use crate::sigv4;

impl AwsCredentialProvider {
    pub(super) async fn sso_credentials(
        &self,
        profile: &BTreeMap<String, String>,
        config: &str,
    ) -> Result<AwsCredentials, ModelError> {
        let error = |detail: &str| ModelError::Protocol(format!("AWS SSO: {detail}"));
        let (Some(account), Some(role)) =
            (profile.get("sso_account_id"), profile.get("sso_role_name"))
        else {
            return Err(error("the profile needs sso_account_id and sso_role_name"));
        };
        let (cache_key, region) = match profile.get("sso_session") {
            Some(session) => {
                let section =
                    ini_section(config, &format!("sso-session {session}")).ok_or_else(|| {
                        error("the profile names an sso-session that is not configured")
                    })?;
                (session.clone(), section.get("sso_region").cloned())
            }
            None => (
                profile.get("sso_start_url").cloned().unwrap_or_default(),
                profile.get("sso_region").cloned(),
            ),
        };
        let region = region.ok_or_else(|| error("no sso_region is configured"))?;
        let cache = self
            .home()
            .ok_or_else(|| error("no home directory for the SSO cache"))?
            .join(".aws/sso/cache")
            .join(format!("{}.json", sigv4::sha1_hex(cache_key.as_bytes())));
        let expired =
            || error("the SSO session has expired or is missing; sign in again with aws sso login");
        let token: Value = std::fs::read_to_string(cache)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .ok_or_else(expired)?;
        let access_token = token["accessToken"].as_str().ok_or_else(expired)?;
        if token["expiresAt"]
            .as_str()
            .and_then(parse_timestamp)
            .is_none_or(|expires| expires <= SystemTime::now())
        {
            return Err(expired());
        }
        let endpoint = self
            .var("AWS_ENDPOINT_URL_SSO")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("https://portal.sso.{region}.{}", aws_domain(&region)));
        let mut url = reqwest::Url::parse(&endpoint).map_err(|_| error("invalid SSO endpoint"))?;
        url.path_segments_mut()
            .map_err(|_| error("invalid SSO endpoint"))?
            .pop_if_empty()
            .extend(["federation", "credentials"]);
        url.query_pairs_mut()
            .append_pair("role_name", role)
            .append_pair("account_id", account);
        let response = http_client()?
            .get(url)
            .header("x-amz-sso_bearer_token", access_token)
            .send()
            .await
            .map_err(|_| error("cannot reach the IAM Identity Center portal"))?;
        if !response.status().is_success() {
            return Err(error(&format!(
                "the IAM Identity Center portal returned {}",
                response.status().as_u16()
            )));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| error("invalid role credentials response"))?;
        let role = &body["roleCredentials"];
        let field = |name: &str| role[name].as_str().filter(|value| !value.is_empty());
        let (Some(access_key_id), Some(secret_access_key)) =
            (field("accessKeyId"), field("secretAccessKey"))
        else {
            return Err(error("invalid role credentials response"));
        };
        Ok(AwsCredentials {
            access_key_id: access_key_id.to_owned(),
            secret_access_key: secret_access_key.to_owned(),
            session_token: field("sessionToken").map(str::to_owned),
            expiration: role["expiration"]
                .as_u64()
                .map(|milliseconds| UNIX_EPOCH + Duration::from_millis(milliseconds)),
        })
    }
}
