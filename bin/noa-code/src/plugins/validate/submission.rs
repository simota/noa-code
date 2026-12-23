use std::io::{self, Write};
use std::path::{Path, PathBuf};

use noa_code_tools::project_root;
use reqwest::Url;
use serde_json::{Value, json};

use super::{Kind, PLUGIN, Profile, Reader, child_type, manifest};
use crate::tui;

const README: &[&str] = &["README.md", "README", "README.txt", "README.rst"];
const LICENSE: &[&str] = &["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENCE", "COPYING"];
const ICONS: &[&str] = &[
    ".claude-plugin/icon.png",
    ".claude-plugin/icon.svg",
    ".claude-plugin/icon.jpg",
    "assets/icon.png",
    "assets/icon.svg",
    "assets/icon.jpg",
    "icon.png",
    "icon.svg",
    "icon.jpg",
];

pub(super) struct Report {
    profile: Option<Profile>,
    findings: Vec<Finding>,
    undecided: Vec<&'static str>,
    incomplete: bool,
    failure: Option<&'static str>,
    notes: Vec<String>,
}

struct Finding {
    code: &'static str,
    title: &'static str,
    severity: &'static str,
    blocking: bool,
    file: PathBuf,
    field: &'static str,
    message: String,
    fix: &'static str,
}

impl Report {
    pub(super) fn json(&self) -> Value {
        json!({
            "profile":self.profile.map(|Profile::Directory| "directory"),
            "findings":self.findings.iter().map(|finding| json!({
                "code":finding.code,"title":finding.title,"severity":finding.severity,
                "blocking":finding.blocking,"hold":false,"file":finding.file,"field":finding.field,
                "message":finding.message,"fix":finding.fix
            })).collect::<Vec<_>>(),
            "undecided":self.undecided,"incomplete":self.incomplete,
            "failure":self.failure,"notes":self.notes
        })
    }

    pub(super) fn blocks(&self, strict: bool) -> bool {
        self.profile.is_some()
            && (self.incomplete
                || self
                    .findings
                    .iter()
                    .any(|finding| finding.blocking || strict))
    }

    pub(super) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if self.findings.is_empty() && self.notes.is_empty() {
            return Ok(());
        }
        writeln!(output, "\nPlugin directory checks")?;
        for finding in &self.findings {
            writeln!(
                output,
                "  {} [{}] {} — {}",
                tui::safe_text(&finding.file.to_string_lossy()),
                finding.code,
                finding.title,
                tui::safe_text(&finding.message),
            )?;
            writeln!(output, "    {}", finding.fix)?;
        }
        for note in &self.notes {
            writeln!(output, "  {}", tui::safe_text(note))?;
        }
        if let Some(failure) = self.failure {
            writeln!(output, "  {failure}")?;
        }
        Ok(())
    }
}

pub(super) fn inspect(
    reader: Reader<'_>,
    root: &Path,
    value: &Value,
    profile: Option<Profile>,
    remote: bool,
) -> io::Result<Report> {
    let repository = project_root(root);
    let mut report = Report {
        profile,
        findings: vec![],
        undecided: vec![],
        incomplete: false,
        failure: None,
        notes: vec![],
    };
    match find_file(root, repository, README)? {
        Some(readme) => {
            let length = reader.text(&readme)?.split_whitespace().count();
            if length < 40 {
                report.findings.push(Finding {
                    code: "README_TRIVIAL",
                    title: "README too short or couldn’t be read",
                    severity: "error",
                    blocking: true,
                    file: readme.strip_prefix(root).unwrap_or(&readme).to_owned(),
                    field: "",
                    message: format!(
                        "README has {length} words. The directory requires at least 40."
                    ),
                    fix: "Describe the plugin, how to use it, and any required setup.",
                });
            }
        }
        None => report.findings.push(Finding {
            code: "README_MISSING",
            title: "README missing",
            severity: "error",
            blocking: true,
            file: "README.md".into(),
            field: "",
            message: "No README was found in the plugin folder or repository root.".into(),
            fix: "Add a README with at least 40 words.",
        }),
    }
    if value["license"]
        .as_str()
        .is_none_or(|license| license.trim().is_empty())
        && find_file(root, repository, LICENSE)?.is_none()
    {
        report.findings.push(Finding {
            code: "LICENSE_MISSING", title: "License missing", severity: "error",
            blocking: true, file: "LICENSE".into(), field: "",
            message: "Set license in the manifest or provide a license file in the plugin or repository root.".into(),
            fix: "Add a license file or set the SPDX identifier in plugin.json.",
        });
    }
    let icon = value["icon"]
        .as_str()
        .filter(|path| manifest::relative(path, false));
    if find_file(root, root, ICONS)?.is_none()
        && icon
            .map(|path| child_type(root, Path::new(path)))
            .transpose()?
            .flatten()
            .is_none_or(|typ| !typ.is_file())
    {
        report.findings.push(Finding {
            code: "ICON_MISSING",
            title: "No icon",
            severity: "warning",
            blocking: false,
            file: PLUGIN.into(),
            field: "icon",
            message: "No plugin icon was found.".into(),
            fix: "Add a square PNG or set icon to the path of an image inside the plugin.",
        });
    }
    for field in [
        "documentationUrl",
        "supportUrl",
        "privacyPolicyUrl",
        "termsOfServiceUrl",
    ] {
        if value[field]
            .as_str()
            .is_some_and(|address| !https_url(address))
        {
            report.findings.push(Finding {
                code: "LISTING_URL_SCHEME",
                title: "Listing URL must use HTTPS",
                severity: "warning",
                blocking: false,
                file: PLUGIN.into(),
                field,
                message: format!("{field} must be an absolute HTTPS URL."),
                fix: "Use an HTTPS URL for the listing field.",
            });
        }
    }
    if remote && !value["privacyPolicyUrl"].as_str().is_some_and(https_url) {
        report.findings.push(Finding {
            code: "PRIVACY_URL_MISSING",
            title: "No privacy policy URL",
            severity: "warning",
            blocking: false,
            file: PLUGIN.into(),
            field: "privacyPolicyUrl",
            message: "This plugin declares a remote MCP server or HTTP hook without a privacy policy URL.".into(),
            fix: "Set privacyPolicyUrl to an HTTPS URL in plugin.json.",
        });
    }
    check_config_files(reader, root, value, &mut report)?;
    if report.blocks(false) {
        report.failure = Some(if report.incomplete {
            "--profile directory: some plugin directory checks could not be completed"
        } else {
            "--profile directory: the plugin directory would refuse a submission of this plugin"
        });
    }
    Ok(report)
}

fn https_url(address: &str) -> bool {
    Url::parse(address).is_ok_and(|url| url.scheme() == "https" && url.has_host())
}

fn find_file(root: &Path, repository: &Path, choices: &[&str]) -> io::Result<Option<PathBuf>> {
    for directory in std::iter::once(root).chain((repository != root).then_some(repository)) {
        for choice in choices {
            if child_type(directory, Path::new(choice))?.is_some_and(|typ| typ.is_file()) {
                return Ok(Some(directory.join(choice)));
            }
        }
    }
    Ok(None)
}

fn check_config_files(
    reader: Reader<'_>,
    root: &Path,
    value: &Value,
    report: &mut Report,
) -> io::Result<()> {
    for (kind, default, invalid, limit) in [
        (
            Kind::Hooks,
            "hooks/hooks.json",
            "HOOKS_JSON_INVALID",
            "HOOKS_FILE_LIMIT",
        ),
        (Kind::Mcp, ".mcp.json", "MCP_JSON_INVALID", "MCP_FILE_LIMIT"),
    ] {
        let mut configured = manifest::external_configs(value).filter(|file| file.kind == kind);
        let mut missing = false;
        let mut count = 0;
        for file in configured.by_ref() {
            let path = Path::new(file.relative);
            if file.relative != default {
                if path.extension().is_none_or(|extension| extension != "json")
                    || !manifest::relative(file.relative, false)
                {
                    continue;
                }
                count += 1;
                if count > 16 {
                    break;
                }
            }
            match child_type(root, path)? {
                Some(typ) if typ.is_file() => {
                    let text = reader.text(&root.join(path))?;
                    if serde_json::from_str::<Value>(&text).is_err() {
                        report
                            .notes
                            .push(format!("{} does not contain valid JSON.", path.display()));
                        missing = true;
                    }
                }
                _ if file.relative != default => {
                    report.notes.push(format!(
                        "{} could not be read for the plugin directory checks.",
                        path.display()
                    ));
                    missing = true;
                }
                _ => {}
            }
        }
        if count > 16 {
            report.undecided.push(limit);
            report.notes.push(
                "The directory profile checks at most 16 extra files per configuration type."
                    .into(),
            );
        }
        if missing {
            report.undecided.push(invalid);
        }
    }
    report.incomplete = !report.undecided.is_empty();
    Ok(())
}
