use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use clap::Args;
use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::{git, marketplace_plugin_path, validate};

#[derive(Args)]
pub struct Arguments {
    /// Plugin directory (defaults to the current directory)
    path: Option<PathBuf>,
    /// Show the planned tag without making changes
    #[arg(long)]
    dry_run: bool,
    /// Allow pending release changes and replace an existing tag
    #[arg(short, long)]
    force: bool,
    /// Push the created tag to the remote
    #[arg(long)]
    push: bool,
    /// Tag annotation, with %s replaced by the version
    #[arg(short, long)]
    message: Option<String>,
    /// Git remote for the tag
    #[arg(long, default_value = "origin")]
    remote: String,
}

pub(super) const SESSION_USAGE: &str = "/plugin tag [path] [--push] [--dry-run] [--force]";

impl Arguments {
    pub(super) fn session(input: &str) -> Option<Self> {
        let mut options = Self {
            path: None,
            dry_run: false,
            force: false,
            push: false,
            message: None,
            remote: "origin".into(),
        };
        for word in input.split_whitespace() {
            match word {
                "--dry-run" => options.dry_run = true,
                "-f" | "--force" => options.force = true,
                "--push" => options.push = true,
                path if !path.starts_with('-') && options.path.is_none() => {
                    options.path = Some(PathBuf::from(path));
                }
                _ => return None,
            }
        }
        Some(options)
    }

    pub(super) fn preview_only(&self) -> bool {
        self.dry_run
    }

    pub(super) async fn run(
        &self,
        cwd: &Path,
        rules: &PermissionRules,
    ) -> (String, Result<(), String>) {
        let mut report = String::new();
        let result = self.release(cwd, rules, &mut report).await;
        (report, result)
    }

    async fn release(
        &self,
        cwd: &Path,
        rules: &PermissionRules,
        report: &mut String,
    ) -> Result<(), String> {
        let input = cwd.join(self.path.as_deref().unwrap_or(Path::new(".")));
        let path = input.canonicalize().map_err(|error| match error.kind() {
            ErrorKind::NotFound => format!("Path not found: {}", input.display()),
            _ => format!("Cannot open {}: {error}", input.display()),
        })?;
        let manifest = if path.is_dir() {
            path.join(if path.ends_with(".claude-plugin") {
                "plugin.json"
            } else {
                validate::PLUGIN
            })
        } else {
            path
        };
        let parent = manifest.parent().expect("absolute manifest path");
        let root = if parent.ends_with(".claude-plugin") {
            parent.parent().expect("manifest directory")
        } else {
            parent
        };
        self.tag_from_manifest(root, &manifest, rules, report).await
    }

    async fn tag_from_manifest(
        &self,
        root: &Path,
        manifest: &Path,
        rules: &PermissionRules,
        report: &mut String,
    ) -> Result<(), String> {
        let plugin = validate::release_manifest(root, manifest, rules, report)?;
        let name = plugin["name"].as_str().expect("validated plugin name");
        let repo = git::git(root, &["rev-parse", "--show-toplevel"], "repository lookup")
            .await
            .map_err(|_| format!("{} is not in a Git working tree", root.display()))?;
        let repo = Path::new(OsStr::from_bytes(repo.strip_suffix(b"\n").unwrap_or(&repo)));
        let marketplace = find_marketplace(root, repo, name, rules)?;
        let declared = version_field(&plugin);
        let entry_version = marketplace
            .as_ref()
            .and_then(|entry| entry.version.as_deref());
        if let (Some(version), Some(entry_version), Some(entry)) =
            (declared, entry_version, &marketplace)
            && version != entry_version
        {
            return Err(format!(
                "Version mismatch: plugin.json says {version:?} but {} plugins[{}].version says {entry_version:?}. Update the marketplace entry before tagging.",
                entry.manifest.display(),
                entry.index
            ));
        }
        let version = declared
            .or(entry_version)
            .ok_or("No version specified in plugin.json or the marketplace entry.")?;
        if !valid_version(version) {
            return Err(format!("Version {version:?} is not valid semver."));
        }
        let tag = format!("{name}--v{version}");
        let reference = format!("refs/tags/{tag}");
        git::git(
            repo,
            &["check-ref-format", &reference],
            "tag name validation",
        )
        .await
        .map_err(|_| format!("Computed tag name {tag:?} is not a valid Git ref."))?;
        let head = git::revision(repo).await?;
        if !self.force {
            let exists = git::git(repo, &["tag", "--list", "--", &tag], "tag lookup").await?;
            if !exists.is_empty() {
                return Err(format!(
                    "Tag {tag:?} already exists locally. Bump the version in plugin.json, or re-run with --force to move the tag."
                ));
            }
            let mut paths = vec![
                OsStr::new("status"),
                OsStr::new("--porcelain=v1"),
                OsStr::new("--untracked-files=all"),
                OsStr::new("--"),
                root.as_os_str(),
            ];
            if let Some(entry) = &marketplace {
                paths.push(entry.manifest.as_os_str());
            }
            let changes = git::invoke(repo, &paths, "release status lookup").await?;
            if !changes.is_empty() {
                return Err(format!(
                    "Uncommitted changes affecting this release. Commit them first or use --force.\n{}",
                    String::from_utf8_lossy(&changes).trim_end()
                ));
            }
            if git::revision(repo).await? != head {
                return Err(
                    "HEAD changed while checking the release. Run the command again.".into(),
                );
            }
        }
        self.create(
            Release {
                repo,
                tag,
                reference,
                head,
                name,
                version,
                from_plugin: declared.is_some(),
                marketplace: marketplace.as_ref(),
            },
            report,
        )
        .await
    }

    async fn create(&self, release: Release<'_>, report: &mut String) -> Result<(), String> {
        let Release {
            repo,
            tag,
            reference,
            head,
            name,
            version,
            from_plugin,
            marketplace,
        } = release;
        let version_source = if from_plugin {
            "plugin.json"
        } else {
            "marketplace entry"
        };
        report.push_str(&format!(
            "Plugin:  {name}\nVersion: {version} (from {version_source})\n"
        ));
        if let Some(entry) = marketplace {
            let version = entry
                .version
                .as_ref()
                .map_or_else(String::new, |version| format!(" (version: {version})"));
            report.push_str(&format!(
                "Marketplace entry: plugins[{}] in {}{version}\n",
                entry.index,
                entry.manifest.display()
            ));
        }
        report.push_str(&format!("Tag:     {tag}\n\n"));

        let message = self.message.as_deref().map_or_else(
            || format!("{name} {version}"),
            |message| message.replace("%s", version),
        );
        let mut tag_args = vec!["tag"];
        let mut push_args = vec!["push"];
        if self.force {
            tag_args.push("-f");
            push_args.push("--force");
        }
        tag_args.extend(["-a", "-m", &message, "--", &tag, &head]);
        push_args.extend(["--", &self.remote, &reference]);
        let command = |arguments: &[&str]| {
            let mut words = vec!["git".into(), "-C".into(), quote(&repo.to_string_lossy())];
            words.extend(arguments.iter().map(|argument| quote(argument)));
            words.join(" ")
        };
        if self.dry_run {
            report.push_str(&format!(
                "✔ Dry run — would create tag {tag} at HEAD in {}\n  {}\n  {}\n",
                repo.display(),
                command(&tag_args),
                command(&push_args)
            ));
            return Ok(());
        }
        git::git(repo, &tag_args, "tag creation").await?;
        report.push_str(&format!("✔ Created tag {tag}\n"));
        if self.push {
            git::git(repo, &push_args, "tag push").await?;
            report.push_str(&format!("  Pushed to {}\n", self.remote));
        } else {
            report.push_str(&format!("  Push with: {}\n", command(&push_args)));
        }
        Ok(())
    }
}

struct Release<'a> {
    repo: &'a Path,
    tag: String,
    reference: String,
    head: String,
    name: &'a str,
    version: &'a str,
    from_plugin: bool,
    marketplace: Option<&'a MarketplaceEntry>,
}

struct MarketplaceEntry {
    manifest: PathBuf,
    index: usize,
    version: Option<String>,
}

fn find_marketplace(
    root: &Path,
    repo: &Path,
    name: &str,
    rules: &PermissionRules,
) -> Result<Option<MarketplaceEntry>, String> {
    for directory in root.ancestors().take_while(|path| path.starts_with(repo)) {
        let manifest = directory.join(validate::MARKETPLACE);
        if !rules.permits_context_file(&manifest) {
            continue;
        }
        let bytes = match crate::settings::read_file(&manifest, Some(directory)) {
            Ok(bytes) => bytes,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                continue;
            }
            Err(error) => {
                return Err(format!(
                    "Cannot read marketplace manifest {}: {error}",
                    manifest.display()
                ));
            }
        };
        let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(entries) = document["plugins"].as_array() else {
            continue;
        };
        if let Some((index, entry)) =
            entries
                .iter()
                .enumerate()
                .find(|(_, entry)| match &entry["source"] {
                    Value::String(source) => {
                        marketplace_plugin_path(source, document["metadata"]["pluginRoot"].as_str())
                            .ok()
                            .is_some_and(|source| {
                                directory
                                    .join(source.as_ref())
                                    .canonicalize()
                                    .is_ok_and(|source| source == root)
                            })
                    }
                    Value::Object(_) => entry["name"] == name,
                    _ => false,
                })
        {
            return Ok(Some(MarketplaceEntry {
                manifest,
                index,
                version: version_field(entry).map(str::to_owned),
            }));
        }
    }
    Ok(None)
}

fn version_field(value: &Value) -> Option<&str> {
    value["version"]
        .as_str()
        .filter(|version| !version.is_empty())
}

fn valid_version(version: &str) -> bool {
    if version.len() > 256 {
        return false;
    }
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    let (version, build) = version
        .split_once('+')
        .map_or((version, None), |(core, build)| (core, Some(build)));
    let (version, prerelease) = version
        .split_once('-')
        .map_or((version, None), |(core, pre)| (core, Some(pre)));
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let no_leading_zero = |part: &str| part.len() == 1 || !part.starts_with('0');
    let identifier = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let mut core = version.split('.');
    (0..3).all(|_| {
        core.next().is_some_and(|part| {
            numeric(part)
                && no_leading_zero(part)
                && part
                    .parse::<u64>()
                    .is_ok_and(|number| number <= 9_007_199_254_740_991)
        })
    }) && core.next().is_none()
        && prerelease.is_none_or(|pre| {
            pre.split('.')
                .all(|part| identifier(part) && (!numeric(part) || no_leading_zero(part)))
        })
        && build.is_none_or(|build| build.split('.').all(identifier))
}

fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_=./+:".contains(&byte))
    {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}
