use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use noa_code_tools::{PermissionRules, TempDir, tempdir_in};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub(super) const DIRECT_MARKETPLACE: &str = "noaDirectMarketplace";

pub(super) fn parse_direct(value: &str) -> Result<Option<Value>, String> {
    if value.starts_with("http://") {
        return Err("Use an HTTPS or SSH address to install a Git plugin".into());
    }
    if value.starts_with("https://") {
        let (remote, reference) = value
            .split_once('#')
            .map_or((value, None), |(url, reference)| (url, Some(reference)));
        let url = checked_url(remote)?;
        if url.path().trim_matches('/').is_empty() || url.path().ends_with(".json") {
            return Err("Expected a Git clone URL".into());
        }
        let mut source = json!({"source":"git","url":url.as_str()});
        if let Some(reference) = reference {
            valid_ref(reference)?;
            source["ref"] = json!(reference);
        }
        return Ok(Some(source));
    }
    parse(value).map(|source| {
        source.filter(|source| matches!(source["source"].as_str(), Some("git" | "github")))
    })
}

pub(super) async fn direct_marketplace_name(source: &Value) -> Result<String, String> {
    let origin = github_source(source)
        .map(|repo| format!("github:{repo}"))
        .unwrap_or_else(|| source["url"].as_str().unwrap_or_default().to_owned());
    let reference = source["ref"].as_str().unwrap_or_default();
    let digest = subdirectory_hash(&format!("{origin}\n{reference}")).await?;
    Ok(format!("git-{digest}"))
}

pub(super) fn parse(value: &str) -> Result<Option<Value>, String> {
    let (remote, reference) = value
        .split_once('#')
        .map_or((value, None), |(remote, reference)| {
            (remote, Some(reference))
        });
    let (remote, reference) = if reference.is_none() && !remote.contains(':') {
        remote
            .split_once('@')
            .map_or((remote, None), |(remote, reference)| {
                (remote, Some(reference))
            })
    } else {
        (remote, reference)
    };
    let mut source = if remote.starts_with("https://") || remote.starts_with("http://") {
        let mut url = Url::parse(remote).map_err(|_| "Invalid marketplace URL")?;
        let git_host = match url.host_str() {
            Some("github.com") => true,
            Some("gitlab.com") => !url.path().contains("/-/"),
            _ => false,
        };
        let git_path =
            url.path().trim_end_matches('/').ends_with(".git") || url.path().contains("/_git/");
        if !git_path && !git_host {
            return super::hosted::parse(value).map(Some);
        }
        checked_url(remote)?;
        if !git_path {
            let path = format!("{}.git", url.path().trim_end_matches('/'));
            url.set_path(&path);
        }
        json!({"source":"git","url":url.as_str()})
    } else if is_ssh(remote) {
        json!({"source":"git","url":remote})
    } else if github_repository(remote) {
        json!({"source":"github","repo":remote})
    } else {
        return Ok(None);
    };
    if let Some(reference) = reference {
        valid_ref(reference)?;
        source["ref"] = json!(reference);
    }
    Ok(Some(source))
}

fn github_repository(remote: &str) -> bool {
    remote.split_once('/').is_some_and(|(owner, repo)| {
        !owner.is_empty()
            && owner
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !repo.is_empty()
            && !matches!(repo, "." | "..")
            && repo
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    })
}

pub(super) fn same_source(left: &Value, right: &Value) -> bool {
    if left["ref"] != right["ref"] {
        return false;
    }
    if (left["source"] == "url" && right["source"] == "url"
        || left["source"] == "git" && right["source"] == "git")
        && left["url"].is_string()
        && left["url"] == right["url"]
    {
        return true;
    }
    github_source(left).is_some_and(|repo| github_source(right) == Some(repo))
}

pub(super) fn github_source(source: &Value) -> Option<String> {
    let repo = match source["source"].as_str()? {
        "github" => source["repo"].as_str()?.to_owned(),
        "git" => {
            let remote = source["url"].as_str()?;
            if let Some(path) = remote.strip_prefix("git@github.com:") {
                path.to_owned()
            } else {
                let url = checked_url(remote).ok()?;
                if url.host_str() != Some("github.com") || url.port().is_some() {
                    return None;
                }
                url.path().trim_matches('/').to_owned()
            }
        }
        _ => return None,
    };
    github_repository(&repo).then(|| repo.trim_end_matches(".git").to_ascii_lowercase())
}

fn checked_url(remote: &str) -> Result<Url, String> {
    let url = Url::parse(remote).map_err(|_| "Invalid Git URL")?;
    if !matches!(url.scheme(), "https" | "http" | "ssh")
        || url.host_str().is_none()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || matches!(url.scheme(), "https" | "http") && !url.username().is_empty()
    {
        return Err(
            "Git URL must use HTTP, HTTPS, or SSH with authentication configured in Git".into(),
        );
    }
    Ok(url)
}

fn is_ssh(remote: &str) -> bool {
    remote.starts_with("ssh://") && checked_url(remote).is_ok()
        || remote.split_once(':').is_some_and(|(authority, path)| {
            !path.is_empty()
                && !path.contains(|ch: char| ch.is_control() || ch.is_whitespace())
                && authority.split_once('@').is_some_and(|(user, host)| {
                    !user.is_empty()
                        && !host.is_empty()
                        && user
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                        && host
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
                        && !user.starts_with('-')
                        && !host.starts_with('-')
                })
        })
}

fn valid_ref(reference: &str) -> Result<(), String> {
    if reference.is_empty()
        || reference.starts_with('-')
        || reference
            .contains(|ch: char| ch.is_control() || ch.is_whitespace() || "*:?[]\\^".contains(ch))
        || reference.contains("..")
    {
        return Err("Invalid Git ref".into());
    }
    Ok(())
}

pub(super) fn source_url(source: &Value) -> Result<String, String> {
    match source["source"].as_str() {
        Some("github") => github_url(source["repo"].as_str().ok_or("Missing GitHub repository")?),
        Some("git") => {
            let url = source["url"].as_str().ok_or("Missing Git URL")?;
            if !is_ssh(url) {
                checked_url(url)?;
            }
            Ok(url.to_owned())
        }
        _ => Err("Unsupported marketplace source".into()),
    }
}

fn github_url(repo: &str) -> Result<String, String> {
    if !github_repository(repo) {
        return Err("Invalid GitHub repository".into());
    }
    let repo = repo.trim_end_matches(".git");
    let url = if std::env::var("CLAUDE_CODE_PLUGIN_PREFER_HTTPS").as_deref() == Ok("1") {
        format!("https://github.com/{repo}.git")
    } else {
        format!("git@github.com:{repo}.git")
    };
    Ok(url)
}

fn plugin_url(source: &Value, rules: &PermissionRules) -> Result<String, String> {
    let kind = source["source"].as_str();
    if kind == Some("github") {
        return source_url(source);
    }
    let remote = source["url"].as_str().ok_or("Missing plugin Git URL")?;
    if kind == Some("git-subdir") && github_repository(remote) {
        return github_url(remote);
    }
    if let Ok(url) = Url::parse(remote)
        && url.scheme() == "file"
    {
        if url.query().is_some() || url.fragment().is_some() {
            return Err("Invalid plugin Git file URL".into());
        }
        let requested = url
            .to_file_path()
            .map_err(|_| "Invalid plugin Git file URL")?;
        if !rules.permits_context_file(&requested) {
            return Err("Cannot read the local plugin repository".into());
        }
        let path = requested
            .canonicalize()
            .map_err(|error| format!("Cannot open the local plugin repository: {error}"))?;
        if !path.is_dir() || !rules.permits_context_file(&path) {
            return Err("Cannot read the local plugin repository".into());
        }
        return Url::from_directory_path(path)
            .map(Into::into)
            .map_err(|()| "Invalid plugin Git file URL".into());
    }
    if !is_ssh(remote) {
        checked_url(remote)?;
    }
    Ok(remote.to_owned())
}

fn plugin_subdirectory(source: &Value) -> Result<Option<&str>, String> {
    if source["source"] != "git-subdir" {
        return Ok(None);
    }
    let path = source["path"]
        .as_str()
        .ok_or("Missing Git plugin subdirectory")?;
    checked_subdirectory(path)
        .map(Some)
        .ok_or("Invalid Git plugin subdirectory".into())
}

fn checked_subdirectory(path: &str) -> Option<&str> {
    let path = path
        .strip_prefix("./")
        .unwrap_or(path)
        .trim_end_matches('/');
    let components = Path::new(path).components();
    if path.is_empty()
        || path.contains(|ch: char| ch.is_control() || ch == '\\')
        || components
            .clone()
            .any(|part| !matches!(part, Component::CurDir | Component::Normal(_)))
        || !components
            .clone()
            .any(|part| matches!(part, Component::Normal(_)))
        || components
            .clone()
            .any(|part| matches!(part, Component::Normal(name) if name == ".git"))
    {
        return None;
    }
    Some(path)
}

fn source_field<'a>(source: &'a Value, field: &str) -> Result<Option<&'a str>, String> {
    source
        .get(field)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("Git source {field} must be a string"))
        })
        .transpose()
}

pub(super) async fn invoke(cwd: &Path, args: &[&OsStr], action: &str) -> Result<Vec<u8>, String> {
    let limit = std::env::var("CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(120_000);
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args([
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.ext.allow=never",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for name in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(name);
    }
    let outcome = tokio::time::timeout(Duration::from_millis(limit), command.output())
        .await
        .map_err(|_| format!("Git {action} timed out"))?
        .map_err(|error| format!("Cannot run Git {action}: {error}"))?;
    if !outcome.status.success() {
        return Err(format!("Git {action} failed ({})", outcome.status));
    }
    Ok(outcome.stdout)
}

pub(super) async fn git(cwd: &Path, args: &[&str], action: &str) -> Result<Vec<u8>, String> {
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    invoke(cwd, &args, action).await
}

pub(super) async fn revision(checkout: &Path) -> Result<String, String> {
    let bytes = git(
        checkout,
        &["rev-parse", "--verify", "HEAD"],
        "revision lookup",
    )
    .await?;
    let hash = String::from_utf8(bytes).map_err(|_| "Invalid Git revision")?;
    let hash = hash.trim();
    if !matches!(hash.len(), 40 | 64) || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid Git revision".into());
    }
    Ok(hash.to_owned())
}

pub(super) async fn marketplace_matches(
    root: &Path,
    checkout: &Path,
    source: &Value,
) -> Result<bool, String> {
    let url = source_url(source)?;
    let reference = source_field(source, "ref")?.unwrap_or("HEAD");
    remote_matches(root, &url, reference, &revision(checkout).await?).await
}

async fn remote_matches(
    root: &Path,
    url: &str,
    reference: &str,
    revision: &str,
) -> Result<bool, String> {
    valid_ref(reference)?;
    let peeled = format!("{reference}^{{}}");
    let bytes = git(
        root,
        &["ls-remote", "--exit-code", "--", url, reference, &peeled],
        "marketplace revision lookup",
    )
    .await?;
    let output = String::from_utf8(bytes).map_err(|_| "Invalid remote marketplace references")?;
    let mut references = BTreeMap::new();
    for line in output.lines() {
        let (hash, name) = line
            .split_once('\t')
            .ok_or("Invalid remote marketplace reference")?;
        if let Some(name) = name.strip_suffix("^{}") {
            references.insert(name, hash);
        } else {
            references.entry(name).or_insert(hash);
        }
    }
    Ok(!references.is_empty() && references.into_values().all(|hash| hash == revision))
}

pub(super) struct Checkout {
    _temp: TempDir,
    pub(super) path: PathBuf,
    revision: String,
    sparse_key: Option<String>,
}

impl Checkout {
    pub(super) async fn fetch(root: &Path, source: &Value) -> Result<Self, String> {
        let url = source_url(source)?;
        let sparse = match source.get("sparsePaths") {
            Some(value) => value
                .as_array()
                .ok_or("Git marketplace sparsePaths must be an array")?
                .iter()
                .map(|path| {
                    path.as_str()
                        .and_then(checked_subdirectory)
                        .ok_or("Invalid Git marketplace sparse path")
                })
                .collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };
        let mut checkout =
            Self::fetch_at(root, &url, source_field(source, "ref")?, None, &sparse).await?;
        if !sparse.is_empty() {
            checkout.sparse_key = Some(subdirectory_hash(&sparse.join("\n")).await?);
        }
        Ok(checkout)
    }

    pub(super) async fn fetch_plugin(
        root: &Path,
        source: &Value,
        rules: &PermissionRules,
    ) -> Result<(Self, PathBuf), String> {
        let url = plugin_url(source, rules)?;
        let subdirectory = plugin_subdirectory(source)?;
        let reference = source_field(source, "ref")?;
        let pin = source_field(source, "sha")?;
        if pin.is_some_and(|sha| {
            sha.len() != 40
                || !sha
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) {
            return Err("Git plugin sha must be a full lowercase commit SHA".into());
        }
        let sparse: Vec<_> = subdirectory.into_iter().collect();
        let checkout = Self::fetch_at(root, &url, reference, pin, &sparse).await?;
        let path = checkout.path.join(subdirectory.unwrap_or_default());
        if !rules.permits_context_file(&path) {
            return Err("Cannot read the Git plugin subdirectory".into());
        }
        let path = path
            .canonicalize()
            .map_err(|error| format!("Cannot open the Git plugin subdirectory: {error}"))?;
        if !path.starts_with(&checkout.path)
            || path.starts_with(checkout.path.join(".git"))
            || !path.is_dir()
            || !rules.permits_context_file(&path)
        {
            return Err("Git plugin subdirectory must stay inside the checkout".into());
        }
        Ok((checkout, path))
    }

    pub(super) async fn plugin_version(&self, source: &Value) -> Result<String, String> {
        let mut version = self.revision[..12].to_owned();
        if let Some(path) = plugin_subdirectory(source)? {
            version.push('-');
            version.push_str(&subdirectory_hash(path).await?);
        }
        Ok(version)
    }

    async fn fetch_at(
        root: &Path,
        url: &str,
        reference: Option<&str>,
        pin: Option<&str>,
        sparse: &[&str],
    ) -> Result<Self, String> {
        let reference = reference.unwrap_or("HEAD");
        valid_ref(reference)?;
        fs::create_dir_all(root)
            .map_err(|error| format!("Cannot create plugin registry: {error}"))?;
        let root = root
            .canonicalize()
            .map_err(|error| format!("Cannot resolve plugin registry: {error}"))?;
        let temp =
            tempdir_in(&root).map_err(|error| format!("Cannot prepare Git checkout: {error}"))?;
        let path = temp.path().join("checkout");
        fs::create_dir(&path).map_err(|error| format!("Cannot create Git checkout: {error}"))?;
        git(&path, &["init", "-q", "--template="], "initialization").await?;
        git(&path, &["remote", "add", "origin", url], "remote setup").await?;
        let mut fetch = vec!["fetch", "-q", "--no-tags"];
        if !sparse.is_empty() {
            fetch.push("--filter=blob:none");
        }
        let shallow = [
            &fetch[..],
            &["--depth=1", "--", "origin", pin.unwrap_or(reference)],
        ]
        .concat();
        if let Err(error) = git(&path, &shallow, "fetch").await {
            let Some(pin) = pin.filter(|pin| *pin != reference) else {
                return Err(error);
            };
            fetch.extend(["--", "origin", reference]);
            git(&path, &fetch, "ref fetch for pinned commit").await?;
            git(
                &path,
                &["merge-base", "--is-ancestor", pin, "FETCH_HEAD"],
                "pinned commit lookup",
            )
            .await?;
        }
        if !sparse.is_empty() {
            let normalized: Vec<PathBuf> = sparse
                .iter()
                .map(|directory| Path::new(directory).components().collect())
                .collect();
            let mut args = vec!["sparse-checkout", "set", "--cone", "--skip-checks", "--"];
            args.extend(
                normalized
                    .iter()
                    .map(|path| path.to_str().expect("UTF-8 Git directory")),
            );
            git(&path, &args, "sparse checkout setup").await?;
        }
        git(
            &path,
            &["checkout", "-q", "--detach", pin.unwrap_or("FETCH_HEAD")],
            "checkout",
        )
        .await?;
        let revision = revision(&path).await?;
        if pin.is_some_and(|pin| pin != revision) {
            return Err("Git checkout does not match the pinned plugin commit".into());
        }
        Ok(Self {
            _temp: temp,
            path,
            revision,
            sparse_key: None,
        })
    }

    pub(super) fn publish(&self, root: &Path, name: &str) -> io::Result<PathBuf> {
        let base = directory(root, &["marketplaces", ".noa-code", name])?;
        let snapshot = self.sparse_key.as_ref().map_or_else(
            || self.revision.clone(),
            |key| format!("{}-{key}", self.revision),
        );
        let destination = base.join(snapshot);
        publish_dir(&self.path, &destination)?;
        Ok(destination)
    }
}

async fn subdirectory_hash(path: &str) -> Result<String, String> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("shasum");
        command.args(["-a", "256"]);
        command
    } else {
        Command::new("sha256sum")
    };
    let result = async {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped hash input");
        stdin.write_all(path.as_bytes()).await?;
        drop(stdin);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(Duration::from_secs(5), result)
        .await
        .map_err(|_| "Git plugin subdirectory hash timed out")?
        .map_err(|error| format!("Cannot compute Git plugin subdirectory hash: {error}"))?;
    let digest = output
        .stdout
        .split(|byte| *byte == b' ')
        .next()
        .unwrap_or_default();
    if !output.status.success() || digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
        return Err("Cannot compute Git plugin subdirectory hash".into());
    }
    Ok(String::from_utf8(digest[..8].to_vec()).expect("hash is ASCII"))
}

pub(super) fn directory(root: &Path, components: &[&str]) -> io::Result<PathBuf> {
    let mut directory = root.canonicalize()?;
    for name in components {
        directory.push(name);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && directory.symlink_metadata()?.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(directory)
}

pub(super) fn publish_dir(staging: &Path, destination: &Path) -> io::Result<()> {
    match destination.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(io::Error::other("Plugin cache path is not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::rename(staging, destination) {
                Ok(()) => Ok(()),
                Err(_)
                    if destination
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_dir()) =>
                {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

pub(super) fn version_component(version: &str) -> bool {
    !version.is_empty()
        && version != "."
        && version != ".."
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.+".contains(&byte))
}

pub(super) async fn cache_plugin(
    root: &Path,
    (market, name, version): (&str, &str, &str),
    checkout: &Path,
    source: &Path,
    rules: &PermissionRules,
) -> Result<PathBuf, String> {
    if !version_component(version) {
        return Err("Plugin version is not a valid cache directory name".into());
    }
    let base = directory(root, &["cache", market, name])
        .map_err(|error| format!("Cannot prepare plugin cache: {error}"))?;
    let destination = base.join(version);
    if destination
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_dir())
    {
        return Ok(destination);
    }
    let relative = source
        .strip_prefix(checkout)
        .map_err(|_| "Plugin escapes its Git checkout")?;
    let mut args: Vec<OsString> = ["ls-tree", "-rz", "--name-only", "HEAD", "--"]
        .map(OsString::from)
        .into();
    if !relative.as_os_str().is_empty() {
        args.push(relative.as_os_str().to_owned());
    }
    let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
    let tracked = invoke(checkout, &args, "plugin file listing").await?;
    if tracked.is_empty() {
        return Err("Plugin directory has no Git-tracked files".into());
    }
    let staging =
        tempdir_in(&base).map_err(|error| format!("Cannot prepare plugin copy: {error}"))?;
    for bytes in tracked
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
    {
        let file = Path::new(OsStr::from_bytes(bytes));
        let relative = file
            .strip_prefix(relative)
            .map_err(|_| "Plugin file escapes its source")?;
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git"))
        {
            return Err("Invalid plugin file path".into());
        }
        let requested = checkout.join(file);
        if !rules.permits_context_file(&requested) {
            return Err("Plugin file is denied by the active settings".into());
        }
        let actual = requested
            .canonicalize()
            .map_err(|error| format!("Cannot resolve plugin file: {error}"))?;
        if !actual.starts_with(source)
            || actual.starts_with(checkout.join(".git"))
            || !rules.permits_context_file(&actual)
            || !actual.is_file()
        {
            return Err(
                "Plugin file must resolve to a regular file inside its source directory".into(),
            );
        }
        let output = staging.path().join(relative);
        fs::create_dir_all(output.parent().expect("plugin file directory"))
            .and_then(|()| fs::copy(actual, output))
            .map_err(|error| format!("Cannot copy plugin file: {error}"))?;
    }
    publish_dir(staging.path(), &destination)
        .map_err(|error| format!("Cannot publish plugin cache: {error}"))?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_sources_keep_the_repository_and_reference() {
        assert_eq!(
            parse("owner/repo@release").unwrap(),
            Some(json!({"source":"github","repo":"owner/repo","ref":"release"}))
        );
        assert_eq!(
            parse("git@example.test:team/catalog.git#v1").unwrap(),
            Some(json!({"source":"git","url":"git@example.test:team/catalog.git","ref":"v1"}))
        );
        assert_eq!(
            parse("https://gitlab.com/team/catalog#main").unwrap(),
            Some(json!({"source":"git","url":"https://gitlab.com/team/catalog.git","ref":"main"}))
        );
        assert!(parse("https://fixture@host.test/catalog.git").is_err());
        assert!(parse("https://host.test/catalog.git#--upload-pack").is_err());
        assert_eq!(
            parse("https://gitlab.com/group/repo/-/raw/main/catalog.json").unwrap(),
            Some(
                json!({"source":"url","url":"https://gitlab.com/group/repo/-/raw/main/catalog.json"})
            )
        );
        assert!(parse("./catalog").unwrap().is_none());
    }

    #[tokio::test]
    async fn remote_marketplace_check_uses_the_peeled_commit_of_an_annotated_tag() {
        let remote = noa_code_tools::tempdir().unwrap();
        let root = remote.path();
        git(
            root,
            &["init", "-q", "--initial-branch=main"],
            "fixture initialization",
        )
        .await
        .unwrap();
        let commit = |message| async move {
            git(
                root,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.test",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    message,
                ],
                "fixture commit",
            )
            .await
            .unwrap();
        };
        commit("first").await;
        git(
            root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "tag",
                "-a",
                "v1",
                "-m",
                "first",
            ],
            "fixture tag",
        )
        .await
        .unwrap();
        commit("second").await;
        let tagged = git(root, &["rev-parse", "v1^{}"], "tagged commit")
            .await
            .unwrap();
        let tagged = std::str::from_utf8(&tagged).unwrap().trim();
        let url = format!("file://{}", root.display());
        assert!(remote_matches(root, &url, "v1", tagged).await.unwrap());
        assert!(!remote_matches(root, &url, "HEAD", tagged).await.unwrap());
        assert!(remote_matches(root, &url, "missing", tagged).await.is_err());
    }
}
