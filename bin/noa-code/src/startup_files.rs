use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use reqwest::{Client, RequestBuilder, Url, redirect};
use tokio::io::AsyncWriteExt;

const TOKEN_ENV: &str = "CLAUDE_CODE_SESSION_ACCESS_TOKEN";
const MAX_FILE_BYTES: usize = 500_000_000;

#[derive(Clone)]
pub(crate) struct Spec {
    id: String,
    path: PathBuf,
}

impl FromStr for Spec {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (id, destination) = value
            .split_once(':')
            .ok_or("expected file_id:relative_path")?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err("invalid file ID");
        }
        let mut path = PathBuf::new();
        for part in Path::new(destination).components() {
            match part {
                Component::CurDir => {}
                Component::Normal(name)
                    if !name.as_encoded_bytes().iter().any(u8::is_ascii_control) =>
                {
                    path.push(name);
                }
                _ => return Err("expected a relative path inside the working directory"),
            }
        }
        if path.as_os_str().is_empty() || destination.ends_with('/') {
            return Err("expected a relative path to a file");
        }
        Ok(Self {
            id: id.to_owned(),
            path,
        })
    }
}

pub(crate) async fn download(
    specs: &[Spec],
    cwd: &Path,
    permits_write: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    if specs.is_empty() {
        return Ok(());
    }
    let token = std::env::var(TOKEN_ENV)
        .ok()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| format!("{TOKEN_ENV} must be set for --file downloads"))?;
    let base = std::env::var(crate::providers::ANTHROPIC_BASE_URL)
        .unwrap_or_else(|_| noa_code_anthropic::DEFAULT_BASE_URL.into());
    let base = Url::parse(&base)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or("invalid ANTHROPIC_BASE_URL for --file downloads")?;
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "cannot create the HTTP client for --file downloads")?;
    for spec in specs {
        let destination = cwd.join(&spec.path);
        if !permits_write(&destination) {
            return Err(format!(
                "--file {}: destination is denied by active settings",
                spec.path.display()
            ));
        }
        download_one(&client, &base, &token, spec, cwd)
            .await
            .map_err(|error| format!("--file {}: {error}", spec.path.display()))?;
    }
    Ok(())
}

async fn download_one(
    client: &Client,
    base: &Url,
    token: &str,
    spec: &Spec,
    cwd: &Path,
) -> io::Result<()> {
    let destination = cwd.join(&spec.path);
    let parent = spec.path.parent().expect("relative file has a parent");
    check_directories(cwd, parent, false)?;
    match destination.symlink_metadata() {
        Ok(_) => {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "destination already exists",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut response = download_request(client, base, &spec.id, token)
        .send()
        .await
        .map_err(|_| io::Error::other("download request failed"))?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "download failed with HTTP {}",
            response.status().as_u16()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_FILE_BYTES as u64)
    {
        return Err(io::Error::other("download exceeds the maximum file size"));
    }
    let staging = noa_code_tools::tempdir_in(cwd)?;
    let staged = staging.path().join("download");
    let mut file = tokio::fs::File::from_std(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)?,
    );
    let mut downloaded = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| io::Error::other("download response was interrupted"))?
    {
        downloaded += chunk.len();
        if downloaded > MAX_FILE_BYTES {
            return Err(io::Error::other("download exceeds the maximum file size"));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    check_directories(cwd, parent, true)?;
    fs::hard_link(staged, destination)
}

fn download_request(client: &Client, base: &Url, id: &str, token: &str) -> RequestBuilder {
    let mut endpoint = base.clone();
    endpoint
        .path_segments_mut()
        .expect("HTTP URL")
        .pop_if_empty()
        .extend(["v1", "files", id, "content"]);
    client
        .get(endpoint)
        .bearer_auth(token)
        .header("anthropic-version", "2023-06-01")
}

fn check_directories(cwd: &Path, parent: &Path, create_missing: bool) -> io::Result<()> {
    let mut path = cwd.to_owned();
    for part in parent {
        path.push(part);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::NotADirectory,
                    "destination parent is not a directory",
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !create_missing {
                    return Ok(());
                }
                match fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(error)
                        if error.kind() == ErrorKind::AlreadyExists
                            && path.symlink_metadata()?.is_dir() => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_request_uses_the_files_endpoint_and_session_bearer() {
        let base = Url::parse("https://api.example.test/gateway/").unwrap();
        let request = download_request(&Client::new(), &base, "file_fixture", "fixture-token")
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(
            request.url().path(),
            "/gateway/v1/files/file_fixture/content"
        );
        assert_eq!(request.headers()["anthropic-version"], "2023-06-01");
        assert!(!request.headers().contains_key("anthropic-beta"));
        let bearer = &request.headers()[reqwest::header::AUTHORIZATION];
        assert_eq!(bearer, "Bearer fixture-token");
        assert!(bearer.is_sensitive());
    }
}
