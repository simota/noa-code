use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::model_diagnostics::ModelDiagnostics;

use super::super::cases::Case;
use super::super::{Ablation, Arguments, PLUGIN, read_manifest};
use super::staging::{EvalInputs, Plugin, stage_plugin};
use super::tools::{
    DEFAULT_TOOLS, EXPLICIT_TOOLS, grant_tool, mcp_tool_rule, tool_granted,
    warn_ungranted_file_graders,
};

pub(super) fn check_options(options: &Arguments) -> Result<(), String> {
    if !(0.0..=1.0).contains(&options.threshold) {
        return Err("--threshold must be between 0 and 1".into());
    }
    if options
        .max_cost_usd
        .is_some_and(|limit| !limit.is_finite() || limit <= 0.0)
    {
        return Err("--max-cost-usd must be positive".into());
    }
    if let Some(Some(path)) = &options.json
        && path.extension().is_none_or(|ext| ext != "json")
    {
        return Err("--json output path must end in .json".into());
    }
    for grant in &options.allow_tools {
        let tool = grant_tool(grant);
        if !DEFAULT_TOOLS
            .iter()
            .chain(EXPLICIT_TOOLS)
            .any(|allowed| allowed.eq_ignore_ascii_case(tool))
            && !(grant.starts_with("mcp__plugin_") && mcp_tool_rule(grant))
        {
            return Err(format!(
                "Unsupported eval tool grant {grant:?}. Grant a built-in eval tool or a named plugin MCP tool."
            ));
        }
    }
    Ok(())
}

pub(super) fn confirm_trust(options: &Arguments, root: &Path) -> Result<(), String> {
    if options.json.is_some() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("This run cannot ask whether the plugin directory is trusted. Pass --trust-plugin to confirm.".into());
    }
    print!(
        "Trust this plugin directory? {} [y/N] ",
        crate::tui::safe_text(&root.to_string_lossy())
    );
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|error| error.to_string())?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err("The plugin directory was not trusted".into());
    }
    Ok(())
}

pub(super) fn report_load_errors(
    errors: &[String],
    cases: &[Case],
    options: &Arguments,
    root: &Path,
) {
    if !errors.is_empty() {
        for error in errors {
            eprintln!("{}", crate::tui::safe_text(error));
        }
        eprintln!("Could not load {} eval case(s)", errors.len());
    } else if cases.is_empty() {
        let mut message = String::from("No eval cases found");
        if let Some(filter) = &options.case {
            message.push_str(&format!(" matching --case {filter:?}"));
        }
        if !options.tag.is_empty() {
            message.push_str(&format!(" with --tag {:?}", options.tag.join(", ")));
        }
        eprintln!(
            "{message} under {}.",
            crate::tui::safe_text(&root.to_string_lossy())
        );
    }
}

pub(super) fn stage_case_plugins(
    cases: &mut [Case],
    root: &Path,
    inputs: &EvalInputs<'_>,
    snapshot: &Path,
    options: &Arguments,
    real_servers: bool,
) -> BTreeMap<PathBuf, Result<Plugin, String>> {
    let mocked_plugins: BTreeSet<_> = cases
        .iter()
        .filter(|case| {
            case.error().is_none() && case.mocks.as_ref().is_ok_and(|mocks| !mocks.is_empty())
        })
        .flat_map(|case| case.plugins.as_ref().expect("resolved plugins"))
        .cloned()
        .collect();
    let mut plugins = BTreeMap::new();
    for case in cases.iter_mut() {
        if case.error().is_some() {
            continue;
        }
        let paths = case.plugins.as_ref().expect("resolved plugins");
        let case_dir = root.join(&case.directory);
        if let Some(path) = paths
            .iter()
            .find(|path| inputs.overlaps_plugin(path, &case_dir))
        {
            case.plugins = Err(format!(
                "Plugin {} overlaps case files, graders, or mocks",
                path.display()
            ));
            continue;
        }
        if paths.is_empty() && options.ablation == Some(Ablation::WithWithout) {
            case.plugins = Err("Ablation requested but no plugin resolved".into());
            continue;
        }
        if let Some(error) = paths.iter().find_map(|path| {
            let directory = snapshot.join(plugins.len().to_string());
            plugins
                .entry(path.clone())
                .or_insert_with(|| {
                    let document = read_manifest(path, PLUGIN)?;
                    stage_plugin(
                        path,
                        inputs,
                        &directory,
                        document.as_ref(),
                        real_servers || mocked_plugins.contains(path),
                    )
                })
                .as_ref()
                .err()
                .cloned()
        }) {
            case.plugins = Err(error);
        }
    }
    plugins
}

pub(super) fn warn_case_setup(options: &Arguments, run_cases: &[Case], named: bool) {
    for case in run_cases.iter().filter(|case| case.error().is_none()) {
        warn_ungranted_file_graders(options, case);
    }
    if options.json.is_none() {
        for case in run_cases {
            for tool in &case.allow_tools {
                if !DEFAULT_TOOLS
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(tool))
                    && !tool_granted(options, tool)
                {
                    eprintln!(
                        "{}: {} not granted",
                        crate::tui::safe_text(&case.name),
                        crate::tui::safe_text(tool)
                    );
                }
            }
        }
    }
    if options.ablation.is_none() && !named {
        for case in run_cases.iter().filter(|case| {
            case.error().is_none()
                && case.resumes_history()
                && case.plugins.as_ref().is_ok_and(|paths| !paths.is_empty())
        }) {
            eprintln!(
                "{}: single-arm (no Δ), resuming history",
                crate::tui::safe_text(&case.name)
            );
        }
    }
}

pub(super) fn eval_diagnostics(
    options: &Arguments,
    run_cases: &[Case],
    (debug, debug_file): (Option<&str>, Option<PathBuf>),
    config: Option<&Path>,
) -> Option<ModelDiagnostics> {
    if options.verbose && !run_cases.is_empty() {
        let diagnostics = ModelDiagnostics::for_run(
            (None, false),
            Some(debug.unwrap_or_default()),
            debug_file,
            config,
            None,
        )
        .map(ModelDiagnostics::with_debug_environment);
        if let Some(log) = &diagnostics
            && let Err(error) = log.enable_debug()
        {
            eprintln!("Cannot open eval debug log: {error}");
            None
        } else {
            diagnostics
        }
    } else {
        None
    }
}
