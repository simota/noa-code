use std::sync::atomic::{AtomicUsize, Ordering};

use super::ini::ini_section;
use super::timestamp::parse_timestamp;
use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "noa-code-aws-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join(".aws")).unwrap();
        Self(path)
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn runs(&self, name: &str) -> usize {
        std::fs::read_to_string(self.0.join(name))
            .unwrap_or_default()
            .len()
    }

    fn provider(&self, environment: &[(&str, &str)]) -> AwsCredentialProvider {
        self.provider_with(environment, None, None)
    }

    fn provider_with(
        &self,
        environment: &[(&str, &str)],
        export: Option<&str>,
        refresh: Option<&str>,
    ) -> AwsCredentialProvider {
        let mut map: BTreeMap<String, String> = environment
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        map.insert("HOME".into(), self.0.display().to_string());
        AwsCredentialProvider::new(
            AwsAuthConfig {
                environment: map,
                cwd: self.0.clone(),
                region: "us-east-1".into(),
                credential_export: export.map(str::to_owned),
                auth_refresh: refresh.map(str::to_owned),
            },
            Arc::new(Stdio::null),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PROCESS_OUTPUT: &str = r#"{"Version":1,"AccessKeyId":"AKIDPROCESS","SecretAccessKey":"process-secret","SessionToken":"process-token"}"#;

fn process_profile(fixture: &Fixture, command: &str) {
    fixture.write(
        ".aws/config",
        &format!("[profile dev]\nregion = us-west-2\ncredential_process = {command}\n"),
    );
}

#[tokio::test]
async fn environment_keys_come_before_profile_files() {
    let fixture = Fixture::new();
    fixture.write(
        ".aws/credentials",
        "[default]\naws_access_key_id = AKIDFILE\naws_secret_access_key = file-secret\n",
    );
    let from_environment = fixture
        .provider(&[
            ("AWS_ACCESS_KEY_ID", "AKIDENV"),
            ("AWS_SECRET_ACCESS_KEY", "env-secret"),
            ("AWS_SESSION_TOKEN", "env-token"),
        ])
        .credentials()
        .await
        .unwrap();
    assert_eq!(from_environment.access_key_id, "AKIDENV");
    assert_eq!(from_environment.session_token.as_deref(), Some("env-token"));
    let from_file = fixture.provider(&[]).credentials().await.unwrap();
    assert_eq!(from_file.access_key_id, "AKIDFILE");
    assert_eq!(from_file.secret_access_key, "file-secret");
    assert_eq!(from_file.session_token, None);
    assert!(!format!("{from_file:?}").contains("file-secret"));
}

#[tokio::test]
async fn a_named_profile_reads_static_keys_from_the_config_file_and_credential_process() {
    let fixture = Fixture::new();
    fixture.write(
        ".aws/config",
        "[profile keys]\naws_access_key_id = AKIDCONFIG\naws_secret_access_key = config-secret\n",
    );
    let keys = fixture
        .provider(&[("AWS_PROFILE", "keys")])
        .credentials()
        .await
        .unwrap();
    assert_eq!(keys.access_key_id, "AKIDCONFIG");
    process_profile(&fixture, &format!("printf '%s' '{PROCESS_OUTPUT}'"));
    let process = fixture
        .provider(&[("AWS_PROFILE", "dev")])
        .credentials()
        .await
        .unwrap();
    assert_eq!(process.access_key_id, "AKIDPROCESS");
    assert_eq!(process.session_token.as_deref(), Some("process-token"));
    let missing = fixture
        .provider(&[("AWS_PROFILE", "absent")])
        .credentials()
        .await
        .unwrap_err()
        .to_string();
    assert!(missing.contains("absent"), "{missing}");
}

#[tokio::test]
async fn resolved_credentials_are_cached_until_cleared_by_a_rejection() {
    let fixture = Fixture::new();
    process_profile(
        &fixture,
        &format!("printf x >> runs; printf '%s' '{PROCESS_OUTPUT}'"),
    );
    let provider = fixture.provider(&[("AWS_PROFILE", "dev")]);
    provider.credentials().await.unwrap();
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("runs"), 1);
    provider.reject().await.unwrap();
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("runs"), 2);
}

#[tokio::test]
async fn credentials_near_expiry_are_resolved_again() {
    let fixture = Fixture::new();
    process_profile(
        &fixture,
        r#"printf x >> runs; printf '{"AccessKeyId":"A","SecretAccessKey":"S","Expiration":"2999-01-01T00:00:00Z"}'"#,
    );
    let provider = fixture.provider(&[("AWS_PROFILE", "dev")]);
    let credentials = provider.credentials().await.unwrap();
    assert_eq!(
        credentials.expiration,
        parse_timestamp("2999-01-01T00:00:00Z")
    );
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("runs"), 1);
    process_profile(
        &fixture,
        r#"printf x >> runs; printf '{"AccessKeyId":"A","SecretAccessKey":"S","Expiration":"2000-01-01T00:04:00Z"}'"#,
    );
    let provider = fixture.provider(&[("AWS_PROFILE", "dev")]);
    provider.credentials().await.unwrap();
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("runs"), 3);
}

#[tokio::test]
async fn skip_cache_resolves_on_every_request() {
    let fixture = Fixture::new();
    process_profile(
        &fixture,
        &format!("printf x >> runs; printf '%s' '{PROCESS_OUTPUT}'"),
    );
    let provider = fixture.provider(&[("AWS_PROFILE", "dev"), (SKIP_AWS_CRED_CACHE, "1")]);
    for _ in 0..3 {
        provider.credentials().await.unwrap();
    }
    assert_eq!(fixture.runs("runs"), 3);
}

#[tokio::test]
async fn a_slow_chain_resolve_times_out_unless_the_cache_is_skipped() {
    let fixture = Fixture::new();
    process_profile(
        &fixture,
        &format!("sleep 1; printf '%s' '{PROCESS_OUTPUT}'"),
    );
    let timed = fixture.provider(&[
        ("AWS_PROFILE", "dev"),
        (AWS_CHAIN_RESOLVE_TIMEOUT_MS, "100"),
    ]);
    assert_eq!(
        timed.credentials().await.unwrap_err().to_string(),
        format!("protocol: {RESOLVE_TIMED_OUT}")
    );
    let untimed = fixture.provider(&[
        ("AWS_PROFILE", "dev"),
        (AWS_CHAIN_RESOLVE_TIMEOUT_MS, "100"),
        (SKIP_AWS_CRED_CACHE, "1"),
    ]);
    assert_eq!(
        untimed.credentials().await.unwrap().access_key_id,
        "AKIDPROCESS"
    );
    assert_eq!(timed.resolve_limit(), Some(Duration::from_millis(100)));
    assert_eq!(
        fixture.provider(&[]).resolve_limit(),
        Some(DEFAULT_RESOLVE_TIMEOUT)
    );
}

#[tokio::test]
async fn credential_export_replaces_the_chain_and_accepts_nested_or_flat_json() {
    let fixture = Fixture::new();
    let nested = r#"printf x >> exports; printf '{"Credentials":{"AccessKeyId":"AKIDEXPORT","SecretAccessKey":"export-secret","SessionToken":"export-token","Expiration":"2999-01-01T00:00:00Z"}}'"#;
    let provider = fixture.provider_with(&[(SKIP_AWS_CRED_CACHE, "1")], Some(nested), None);
    let credentials = provider.credentials().await.unwrap();
    assert_eq!(credentials.access_key_id, "AKIDEXPORT");
    assert_eq!(credentials.session_token.as_deref(), Some("export-token"));
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("exports"), 1);
    let flat = r#"printf '{"AccessKeyId":"AKIDFLAT","SecretAccessKey":"flat-secret"}'"#;
    let provider = fixture.provider_with(&[], Some(flat), None);
    assert_eq!(
        provider.credentials().await.unwrap().access_key_id,
        "AKIDFLAT"
    );
    let invalid = fixture.provider_with(&[], Some("printf 'secret-text'"), None);
    let error = invalid.credentials().await.unwrap_err().to_string();
    assert!(
        error.starts_with("protocol: awsCredentialExport:"),
        "{error}"
    );
    assert!(!error.contains("secret-text"));
}

#[tokio::test]
async fn credential_export_runs_even_when_the_chain_credentials_are_valid() {
    let fixture = Fixture::new();
    process_profile(
        &fixture,
        &format!("printf x >> chain; printf '%s' '{PROCESS_OUTPUT}'"),
    );
    let provider = fixture.provider_with(
        &[("AWS_PROFILE", "dev")],
        Some(r#"printf '{"AccessKeyId":"AKIDEXPORT","SecretAccessKey":"S"}'"#),
        Some("printf x >> refreshes"),
    );
    assert_eq!(
        provider.credentials().await.unwrap().access_key_id,
        "AKIDEXPORT"
    );
    assert_eq!(fixture.runs("chain"), 1);
    assert_eq!(fixture.runs("refreshes"), 0);
}

#[tokio::test]
async fn auth_refresh_runs_when_the_chain_fails_and_the_chain_is_read_again() {
    let fixture = Fixture::new();
    let refresh = "printf x >> refreshes; printf '[dev]\\naws_access_key_id = AKIDNEW\\naws_secret_access_key = S\\n' > .aws/credentials";
    let provider = fixture.provider_with(&[("AWS_PROFILE", "dev")], None, Some(refresh));
    assert_eq!(
        provider.credentials().await.unwrap().access_key_id,
        "AKIDNEW"
    );
    provider.credentials().await.unwrap();
    assert_eq!(fixture.runs("refreshes"), 1);
    let failing = fixture.provider_with(&[("AWS_PROFILE", "absent")], None, Some("exit 3"));
    assert_eq!(
        failing.credentials().await.unwrap_err().to_string(),
        "protocol: awsAuthRefresh: command exited with exit status: 3"
    );
}

#[tokio::test]
async fn a_rejection_runs_auth_refresh_only_when_sts_cannot_confirm_the_credentials() {
    let fixture = Fixture::new();
    fixture.write(
        ".aws/credentials",
        "[default]\naws_access_key_id = AKIDFILE\naws_secret_access_key = file-secret\n",
    );
    let unreachable_sts = [("AWS_ENDPOINT_URL_STS", "http://127.0.0.1:1/")];
    let refreshing = fixture.provider_with(&unreachable_sts, None, Some("printf x >> refreshes"));
    refreshing.credentials().await.unwrap();
    assert_eq!(fixture.runs("refreshes"), 0);
    refreshing.reject().await.unwrap();
    assert_eq!(fixture.runs("refreshes"), 1);
    fixture.provider(&unreachable_sts).reject().await.unwrap();
    assert_eq!(fixture.runs("refreshes"), 1);
}

fn sts_fixture(status: Option<&'static str>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = [0u8; 4096];
        let _ = std::io::Read::read(&mut socket, &mut request);
        match status {
            Some(status) => {
                let _ = std::io::Write::write_all(
                    &mut socket,
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .as_bytes(),
                );
            }
            None => std::thread::sleep(Duration::from_secs(2)),
        }
    });
    endpoint
}

#[tokio::test]
async fn verify_checks_the_credentials_with_sts_within_the_resolve_limit() {
    let fixture = Fixture::new();
    let keys = [
        ("AWS_ACCESS_KEY_ID", "AKIDENV"),
        ("AWS_SECRET_ACCESS_KEY", "env-secret"),
    ];
    let accepted = sts_fixture(Some("200 OK"));
    let mut environment = keys.to_vec();
    environment.push(("AWS_ENDPOINT_URL_STS", &accepted));
    fixture.provider(&environment).verify().await.unwrap();

    let rejected = sts_fixture(Some("403 Forbidden"));
    let mut environment = keys.to_vec();
    environment.push(("AWS_ENDPOINT_URL_STS", &rejected));
    assert_eq!(
        fixture
            .provider(&environment)
            .verify()
            .await
            .unwrap_err()
            .to_string(),
        "protocol: AWS STS GetCallerIdentity did not accept these credentials"
    );

    let silent = sts_fixture(None);
    let mut environment = keys.to_vec();
    environment.push(("AWS_ENDPOINT_URL_STS", &silent));
    environment.push((AWS_CHAIN_RESOLVE_TIMEOUT_MS, "100"));
    environment.push((SKIP_AWS_CRED_CACHE, "1"));
    assert_eq!(
        fixture
            .provider(&environment)
            .verify()
            .await
            .unwrap_err()
            .to_string(),
        "protocol: Timed out after 100ms waiting for AWS"
    );
    assert_eq!(
        fixture.provider(&[]).configured_limit(),
        DEFAULT_RESOLVE_TIMEOUT
    );
}

#[tokio::test]
async fn sso_profiles_need_a_live_cached_token() {
    let fixture = Fixture::new();
    fixture.write(
        ".aws/config",
        "[profile sso]\nsso_session = corp\nsso_account_id = 111122223333\nsso_role_name = Dev\n[sso-session corp]\nsso_region = us-east-1\nsso_start_url = https://example.awsapps.com/start\n",
    );
    let error = fixture
        .provider(&[("AWS_PROFILE", "sso")])
        .credentials()
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("aws sso login"), "{error}");
    fixture.write(
        &format!(".aws/sso/cache/{}.json", sigv4::sha1_hex(b"corp")),
        r#"{"accessToken":"sso-token","expiresAt":"2000-01-01T00:00:00Z"}"#,
    );
    let error = fixture
        .provider(&[("AWS_PROFILE", "sso")])
        .credentials()
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("expired"), "{error}");
    assert!(!error.contains("sso-token"));
}

#[test]
fn timestamps_parse_utc_offsets_and_fractions() {
    let epoch = |seconds| Some(UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!(
        parse_timestamp("2015-08-30T12:36:00Z"),
        epoch(1_440_938_160)
    );
    assert_eq!(
        parse_timestamp("2015-08-30T12:36:00.123Z"),
        epoch(1_440_938_160)
    );
    assert_eq!(
        parse_timestamp("2015-08-30T21:36:00+09:00"),
        epoch(1_440_938_160)
    );
    assert_eq!(
        parse_timestamp("2015-08-30T12:36:00UTC"),
        epoch(1_440_938_160)
    );
    assert_eq!(parse_timestamp("2015-08-30"), None);
    assert_eq!(parse_timestamp("2015-13-30T12:36:00Z"), None);
}

#[test]
fn ini_sections_skip_comments_and_nested_settings() {
    let contents = "# note\n[profile  dev]\ns3 =\n  region = eu-west-2\nregion = ap-northeast-1\n[default]\nregion = cn-north-1\n";
    let dev = ini_section(contents, "profile dev").unwrap();
    assert_eq!(
        dev.get("region").map(String::as_str),
        Some("ap-northeast-1")
    );
    assert!(!dev.contains_key("s3"));
    assert_eq!(ini_section(contents, "profile absent"), None);
}

#[test]
fn the_signing_region_comes_from_the_bedrock_host() {
    let region = |url: &str| signing_region(&reqwest::Url::parse(url).unwrap()).map(str::to_owned);
    assert_eq!(
        region("https://bedrock-runtime.eu-west-1.amazonaws.com/model/x/invoke").as_deref(),
        Some("eu-west-1")
    );
    assert_eq!(
        region("https://vpce-1.bedrock-runtime.ap-south-1.vpce.amazonaws.com/").as_deref(),
        Some("ap-south-1")
    );
    assert_eq!(region("https://gateway.example.test/"), None);
}
