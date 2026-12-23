use std::time::SystemTime;

use super::{AwsCredentialProvider, AwsCredentials, aws_domain, http_client};
use crate::sigv4::{self, Scope};

impl AwsCredentialProvider {
    pub(super) async fn caller_identity_valid(&self, credentials: &AwsCredentials) -> bool {
        let region = &self.config.region;
        let endpoint = self
            .var("AWS_ENDPOINT_URL_STS")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("https://sts.{region}.{}/", aws_domain(region)));
        let Ok(client) = http_client() else {
            return false;
        };
        let Ok(mut request) = client
            .post(endpoint)
            .header(
                "content-type",
                "application/x-www-form-urlencoded; charset=utf-8",
            )
            .body("Action=GetCallerIdentity&Version=2011-06-15")
            .build()
        else {
            return false;
        };
        let scope = Scope {
            region,
            service: "sts",
        };
        if sigv4::sign_request(&mut request, credentials, &scope, SystemTime::now()).is_err() {
            return false;
        }
        client
            .execute(request)
            .await
            .is_ok_and(|response| response.status().is_success())
    }
}
