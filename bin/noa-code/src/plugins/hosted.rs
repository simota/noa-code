use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use noa_code_tools::{ChildGroup, PermissionRules, tempdir_in};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{command, git};

const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
const HELPER_MAX_OUTPUT: u64 = 65_536;

pub(super) struct HelperContext<'a> {
    pub(super) marketplace: Option<&'a str>,
    pub(super) config_dir: Option<&'a Path>,
    pub(super) blocked: bool,
}

pub(super) fn parse(url: &str) -> Result<Value, String> {
    let url = endpoint(url, "marketplace")?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Marketplace URLs must not contain a query or fragment".into());
    }
    Ok(json!({"source":"url","url":url.as_str()}))
}

pub(super) fn endpoint(value: &str, resource: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| format!("Invalid {resource} URL"))?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(format!(
            "The {resource} URL must use HTTP or HTTPS without embedded credentials"
        ));
    }
    Ok(url)
}

pub(super) struct Download(Vec<u8>);

impl Download {
    pub(super) async fn fetch(
        source: &Value,
        helper: HelperContext<'_>,
    ) -> Result<(Self, Value), String> {
        let url = endpoint(
            source["url"].as_str().ok_or("Missing marketplace URL")?,
            "marketplace",
        )?;
        let headers = resolve_headers(source, &url, helper).await?;
        let bytes = tokio::time::timeout(Duration::from_secs(10), async {
            let response = download_response(url, headers, "marketplace").await?;
            read_body(response).await
        })
        .await
        .map_err(|_| "Marketplace download timed out")??;
        let document = parse_document(&bytes)?;
        Ok((Self(bytes), document))
    }

    pub(super) fn publish(&self, root: &Path, name: &str) -> io::Result<PathBuf> {
        let base = git::directory(root, &["marketplaces"])?;
        let destination = base.join(format!("{name}.json"));
        match destination.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::other(
                    "Marketplace cache path must be a regular file",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let staging = tempdir_in(&base)?;
        let file = staging.path().join("marketplace.json");
        let mut staged = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&file)?;
        staged.write_all(&self.0)?;
        staged.sync_all()?;
        fs::rename(file, &destination)?;
        Ok(destination)
    }
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) -> Result<(), String> {
    let name =
        HeaderName::from_bytes(name.as_bytes()).map_err(|_| "Invalid marketplace header name")?;
    if matches!(
        name.as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection" | "proxy-authorization"
    ) {
        return Err("Marketplace headers cannot override HTTP routing or framing".into());
    }
    let mut value = HeaderValue::from_str(value).map_err(|_| "Invalid marketplace header value")?;
    value.set_sensitive(true);
    headers.insert(name, value);
    Ok(())
}

async fn resolve_headers(
    source: &Value,
    url: &Url,
    helper: HelperContext<'_>,
) -> Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    if let Some(custom) = source.get("headers") {
        let fields = custom
            .as_object()
            .ok_or("Expected marketplace headers to be an object")?;
        for (name, value) in fields {
            let value = value
                .as_str()
                .ok_or("Expected marketplace header value to be a string")?;
            insert_header(&mut headers, name, value)?;
        }
    }
    if url.scheme() == "https" && !source["headersHelper"].is_null() {
        if helper.blocked {
            return Err(
                "Marketplace headersHelper is disabled by your organization's managed settings"
                    .into(),
            );
        }
        let raw_command = source["headersHelper"]
            .as_str()
            .ok_or("Marketplace headersHelper must be a nonempty command string")?;
        command::validate_command_text(raw_command)?;
        let dynamic = run_headers_helper(raw_command, url, helper).await?;
        for (name, value) in dynamic {
            insert_header(&mut headers, &name, &value)?;
        }
    }
    Ok(headers)
}

async fn run_headers_helper(
    raw_command: &str,
    url: &Url,
    helper: HelperContext<'_>,
) -> Result<BTreeMap<String, String>, String> {
    let directory = helper
        .config_dir
        .map(Path::to_owned)
        .or_else(crate::claude_config_dir)
        .ok_or("Cannot locate the configuration directory for marketplace headersHelper")?;
    let run = async {
        let mut cmd = Command::new("/bin/sh");
        noa_code_core::withhold_provider_credentials(cmd.as_std_mut());
        cmd.args(["-c", raw_command])
            .current_dir(&directory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .env("CLAUDE_CODE_MARKETPLACE_URL", url.as_str());
        if let Some(name) = helper.marketplace {
            cmd.env("CLAUDE_CODE_MARKETPLACE_NAME", name);
        } else {
            cmd.env_remove("CLAUDE_CODE_MARKETPLACE_NAME");
        }
        let mut child = cmd
            .spawn()
            .map_err(|_| "Cannot start the marketplace headersHelper command".to_owned())?;
        let _group = ChildGroup::for_child(&child);
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .expect("piped marketplace headersHelper stdout")
            .take(HELPER_MAX_OUTPUT + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| "Cannot read the marketplace headersHelper output".to_owned())?;
        if output.len() as u64 > HELPER_MAX_OUTPUT {
            return Err("Marketplace headersHelper output exceeded the size limit".into());
        }
        let status = child
            .wait()
            .await
            .map_err(|_| "Cannot wait for the marketplace headersHelper command".to_owned())?;
        if !status.success() {
            return Err("Marketplace headersHelper command failed".into());
        }
        serde_json::from_slice(&output).map_err(|_| {
            "Marketplace headersHelper must output a JSON object of string headers".into()
        })
    };
    tokio::time::timeout(HELPER_TIMEOUT, run)
        .await
        .map_err(|_| "Marketplace headersHelper timed out".to_owned())?
}

pub(super) async fn download_response(
    mut url: Url,
    mut headers: HeaderMap,
    resource: &str,
) -> Result<reqwest::Response, String> {
    let mut client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| format!("Cannot initialize the {resource} HTTP client"))?;
    for hop in 0..=MAX_REDIRECTS {
        let response = client
            .get(url.clone())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|error| format!("The {resource} request failed: {}", error.without_url()))?;
        if !response.status().is_redirection() {
            if !response.status().is_success() {
                return Err(format!(
                    "The {resource} server returned {}",
                    response.status().as_u16()
                ));
            }
            return Ok(response);
        }
        if hop == MAX_REDIRECTS {
            break;
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| format!("The {resource} redirect has no valid Location"))?;
        let (next, different_origin) = redirect(&url, location, resource)?;
        if different_origin {
            headers.clear();
            client = redirect_client(&next, resource).await?;
        }
        url = next;
    }
    Err(format!("The {resource} exceeded its redirect limit"))
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > MAX_BYTES as u64)
    {
        return Err("Hosted marketplace exceeds 5 MiB".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Cannot read the marketplace response")?
    {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("Hosted marketplace exceeds 5 MiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn redirect(current: &Url, location: &str, resource: &str) -> Result<(Url, bool), String> {
    let joined = current
        .join(location)
        .map_err(|_| format!("Invalid {resource} redirect"))?;
    let next = endpoint(joined.as_str(), resource)?;
    let different = current.origin() != next.origin();
    if different && (next.scheme() != "https" || restricted_host(&next)) {
        return Err(format!(
            "Cross-origin {resource} redirects require HTTPS and a public destination"
        ));
    }
    Ok((next, different))
}

fn restricted_host(url: &Url) -> bool {
    let host = url.host_str().expect("validated HTTP host");
    let host = host.trim_end_matches('.');
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "metadata.google.internal"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(restricted_ip)
}

fn restricted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast()
        }
        IpAddr::V6(ip) => {
            ip.to_ipv4_mapped()
                .is_some_and(|ipv4| restricted_ip(ipv4.into()))
                || ip.is_loopback()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.segments() == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254]
        }
    }
}

async fn redirect_client(url: &Url, resource: &str) -> Result<Client, String> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if let Some(domain) = url.domain() {
        let addresses: Vec<_> = tokio::net::lookup_host((domain, 0))
            .await
            .map_err(|_| format!("Cannot resolve the {resource} redirect destination"))?
            .collect();
        if addresses.iter().any(|address| restricted_ip(address.ip())) {
            return Err(format!(
                "The {resource} redirect resolved to a restricted address"
            ));
        }
        builder = builder.resolve_to_addrs(domain, &addresses);
    }
    builder
        .build()
        .map_err(|_| format!("Cannot initialize the {resource} redirect client"))
}

pub(super) fn cached_document(
    root: &Path,
    registration: &Value,
    rules: &PermissionRules,
) -> Result<Value, String> {
    let base = root
        .canonicalize()
        .map_err(|_| "Cannot open the marketplace cache")?
        .join("marketplaces");
    let path = registration["installLocation"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute() && rules.permits_context_file(path))
        .ok_or("Cannot read the recorded hosted marketplace cache")?;
    let path = if path.is_dir() {
        path.join(".claude-plugin/marketplace.json")
    } else {
        path.to_owned()
    };
    let actual = path
        .canonicalize()
        .map_err(|_| "Cannot open the hosted marketplace catalog")?;
    if !actual.starts_with(base)
        || !rules.permits_context_file(&path)
        || !rules.permits_context_file(&actual)
        || !actual.is_file()
    {
        return Err(
            "Hosted marketplace catalog must be a regular file inside the marketplace cache".into(),
        );
    }
    let mut bytes = Vec::new();
    fs::File::open(actual)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("Cannot read the cached hosted marketplace: {error}"))?;
    parse_document(&bytes)
}

fn parse_document(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Hosted marketplace exceeds 5 MiB".into());
    }
    serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid hosted marketplace JSON at line {}", error.line()))
}

pub(super) fn discard(root: &Path, name: &str) -> io::Result<()> {
    let directory = root.canonicalize()?.join("marketplaces");
    match directory.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {
            match fs::remove_file(directory.join(format!("{name}.json"))) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        }
        Ok(_) => Err(io::Error::other(
            "Marketplace cache must be a directory without symlinks",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_marketplace_cache_atomically_replaces_an_existing_catalog() {
        let registry = noa_code_tools::tempdir().unwrap();
        let first = br#"{"name":"fixture","plugins":[]}"#;
        let second = br#"{"name":"fixture","plugins":[{"name":"demo"}]}"#;
        let first_path = Download(first.to_vec())
            .publish(registry.path(), "fixture")
            .unwrap();
        assert_eq!(fs::read(&first_path).unwrap(), first);
        let second_path = Download(second.to_vec())
            .publish(registry.path(), "fixture")
            .unwrap();
        assert_eq!(second_path, first_path);
        assert_eq!(fs::read(&second_path).unwrap(), second);
        assert!(
            parse_document(&vec![b' '; MAX_BYTES + 1])
                .unwrap_err()
                .contains("5 MiB")
        );
    }

    #[test]
    fn hosted_marketplace_redirects_keep_same_origin_and_filter_cross_origin() {
        let origin = Url::parse("http://127.0.0.1:1234/catalog.json").unwrap();
        let redirect = |location| super::redirect(&origin, location, "marketplace");
        assert_eq!(
            redirect("/next.json").unwrap(),
            (origin.join("next.json").unwrap(), false)
        );
        assert!(redirect("http://catalog.example/next.json").is_err());
        assert!(redirect("https://localhost./next.json").is_err());
        assert!(redirect("https://[::ffff:127.0.0.1]/next.json").is_err());
        assert!(redirect("https://169.254.169.254/next.json").is_err());
        assert!(redirect("https://name:secret@catalog.example/next.json").is_err());
        assert!(redirect("https://catalog.example/next.json").unwrap().1);
    }

    #[tokio::test]
    async fn marketplace_headers_helper_runs_on_https_and_honors_managed_policy_block() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let config = fixture.path();
        let sentinel = config.join("ran");
        let https_url = Url::parse("https://catalog.example/marketplace.json").unwrap();
        let http_url = Url::parse("http://catalog.example/marketplace.json").unwrap();
        let source = json!({
            "source": "url",
            "url": https_url.as_str(),
            "headers": {
                "Authorization": "Bearer static",
                "X-Static": "kept"
            },
            "headersHelper": format!(
                r#"printf x > '{}'; printf '{{"Authorization":"Bearer %s","X-Url":"%s"}}' "$CLAUDE_CODE_MARKETPLACE_NAME" "$CLAUDE_CODE_MARKETPLACE_URL""#,
                sentinel.display()
            )
        });

        let blocked = resolve_headers(
            &source,
            &https_url,
            HelperContext {
                marketplace: Some("team"),
                config_dir: Some(config),
                blocked: true,
            },
        )
        .await
        .unwrap_err();
        assert!(blocked.contains("managed settings"), "{blocked}");
        assert!(!sentinel.exists());

        let http_headers = resolve_headers(
            &source,
            &http_url,
            HelperContext {
                marketplace: Some("team"),
                config_dir: Some(config),
                blocked: false,
            },
        )
        .await
        .unwrap();
        assert!(!sentinel.exists());
        assert_eq!(http_headers["authorization"], "Bearer static");
        assert_eq!(http_headers["x-static"], "kept");

        let allowed = resolve_headers(
            &source,
            &https_url,
            HelperContext {
                marketplace: Some("team"),
                config_dir: Some(config),
                blocked: false,
            },
        )
        .await
        .unwrap();
        assert!(sentinel.exists());
        assert_eq!(allowed["authorization"], "Bearer team");
        assert_eq!(allowed["x-static"], "kept");
        assert_eq!(allowed["x-url"], https_url.as_str());

        let bad_header = json!({
            "source": "url",
            "url": https_url.as_str(),
            "headersHelper": r#"printf '{"Host":"evil.example"}'"#
        });
        assert!(
            resolve_headers(
                &bad_header,
                &https_url,
                HelperContext {
                    marketplace: None,
                    config_dir: Some(config),
                    blocked: false,
                },
            )
            .await
            .is_err()
        );
    }
}
