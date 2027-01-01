use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use futures_util::{StreamExt, stream};
use noa_code_agent::Interrupt;
use serde_json::json;

use crate::model_diagnostics::ModelDiagnostics;
use crate::plugins::validate::resolve;

use super::cases::{self, Case, EnclosingPlugin};
use super::{Ablation, Arguments, MockMode, checked_subdirectory, eval_directory, git, mocks};

mod accounting;
mod child;
mod grading;
mod outcome;
pub(super) mod report;
mod setup;
mod staging;
mod target;
#[cfg(test)]
mod tests;
mod tools;
mod workspace;

use accounting::{Budget, RunLabel};
use outcome::{Arms, PartialReason, Run, RunError};
use report::{
    describe_suite, emit_document, report, report_api_errors, results_directory, write_html_report,
    write_report,
};
use setup::{
    check_options, confirm_trust, eval_diagnostics, report_load_errors, stage_case_plugins,
    warn_case_setup,
};
use staging::{EvalInputs, Plugin};
use target::{Location, target_directory};

pub(super) async fn run(
    options: Arguments,
    cwd: &Path,
    managed_dir: &Path,
    debug: Option<&str>,
    debug_file: Option<PathBuf>,
) -> Result<ExitCode, String> {
    check_options(&options)?;
    let Location {
        root,
        plugin_id,
        case,
    } = target_directory(cwd, options.target.as_deref(), managed_dir)?;
    let named = plugin_id.is_some();
    if !root.is_dir() {
        return Err("The eval target must be a directory".into());
    }
    let config = crate::claude_config_dir();
    if !options.trust_plugin
        && !named
        && !crate::settings::workspace_trusted(&root, config.as_deref())
    {
        confirm_trust(&options, &root)?;
    }
    let mut signals = crate::shutdown::EvalSignals::listen()
        .map_err(|error| format!("Cannot listen for eval interruption: {error}"))?;
    let interrupt = Interrupt::default();
    let manifest_root = if case
        .as_ref()
        .is_some_and(|case| !matches!(case.enclosing, EnclosingPlugin::Resolved))
    {
        None
    } else {
        Some(root.as_path())
    };
    let relative = eval_directory(manifest_root, options.eval_dir.as_deref())?;
    let eval_dir = root.join(&relative);
    let suite_exists = match checked_subdirectory(&root, &relative, false) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    let cases::LoadedCases { mut cases, errors } = if suite_exists || case.is_some() {
        cases::load(
            &root,
            &eval_dir,
            case.as_ref(),
            options.case.as_deref(),
            &options.tag,
            options.mocks == MockMode::Record,
        )?
    } else {
        cases::LoadedCases::default()
    };
    report_load_errors(&errors, &cases, &options, &root);
    let started = Instant::now();
    let started_at = crate::wall_clock::utc_timestamp(SystemTime::now());
    let snapshot = noa_code_tools::tempdir().map_err(|error| error.to_string())?;
    let direct_directory = case.as_ref().map(|case| case.directory.as_path());
    let mut inputs = EvalInputs {
        directories: [
            Some(&eval_dir),
            direct_directory.filter(|dir| *dir != root && !dir.starts_with(&eval_dir)),
        ],
        files: Vec::new(),
    };
    if direct_directory == Some(&root) {
        inputs
            .files
            .extend(cases::case_entries().map(|name| root.join(name)));
        if let Some(context) = cases.first().and_then(|case| case.context.as_ref().ok()) {
            inputs.files.extend(context.input_paths());
        }
    }
    let real_servers = options.allow_real_servers || options.mocks == MockMode::Off;
    let plugins = stage_case_plugins(
        &mut cases,
        &root,
        &inputs,
        snapshot.path(),
        &options,
        real_servers,
    );
    let run_cases: &[Case] = if !cases.is_empty()
        && let Err(error) = git::check_version(cwd).await
    {
        eprintln!(
            "{}: {error}",
            crate::tui::safe_text(&root.to_string_lossy())
        );
        &[]
    } else {
        &cases
    };
    warn_case_setup(&options, run_cases, named);
    let ablation = |case: &Case| match options.ablation {
        Some(Ablation::WithWithout) => true,
        Some(Ablation::None) => false,
        None => {
            case.plugins.as_ref().is_ok_and(|paths| !paths.is_empty())
                && (named || !case.resumes_history())
        }
    };
    let budget = Budget {
        spent: Mutex::new(0.0),
        limit: options.max_cost_usd,
    };
    let binary = std::env::current_exe().map_err(|error| error.to_string())?;
    let diagnostics = eval_diagnostics(&options, run_cases, (debug, debug_file), config.as_deref());
    let runner = Runner {
        options: &options,
        budget: &budget,
        binary: &binary,
        plugins: &plugins,
        real_servers,
        interrupt: &interrupt,
        diagnostics: diagnostics.as_ref(),
    };
    let jobs = run_cases
        .iter()
        .enumerate()
        .filter(|(_, case)| case.error().is_none())
        .flat_map(|(index, case)| {
            let ablation = ablation(case);
            [true, false]
                .into_iter()
                .filter(move |with| *with || ablation)
                .flat_map(move |with| {
                    let total = options.runs.map_or(case.runs, usize::from);
                    (1..=total).map(move |number| {
                        let label = RunLabel {
                            case: &case.name,
                            with,
                            number,
                            total,
                        };
                        (index, case, label, ablation)
                    })
                })
        });
    let mut jobs = stream::iter(jobs)
        .enumerate()
        .map(|(ordinal, (index, case, label, ablation))| {
            let runner = &runner;
            async move {
                (
                    ordinal,
                    index,
                    label.with,
                    runner.execute(case, label, ablation).await,
                )
            }
        })
        .buffer_unordered(usize::from(options.concurrency));
    let mut completed = Vec::new();
    let mut partial = None;
    loop {
        let next = tokio::select! {
            biased;
            signal = signals.terminated(), if !interrupt.requested() => {
                let terminated = signal.map_err(|error| format!("Cannot receive eval signal: {error}"))?;
                interrupt.request();
                partial = Some(if terminated {
                    PartialReason::Terminated
                } else {
                    PartialReason::Interrupted
                });
                continue;
            }
            next = jobs.next() => next,
        };
        let Some((ordinal, index, with, result)) = next else {
            break;
        };
        if let Some(result) = result {
            if ordinal == 0
                && !interrupt.requested()
                && matches!(result.error, Some(RunError::Authentication))
            {
                partial = Some(PartialReason::AuthFailed);
                interrupt.request();
            }
            if result.skipped_paid || matches!(result.error, Some(RunError::CostCeiling)) {
                partial.get_or_insert(PartialReason::CostCeiling);
            }
            completed.push((ordinal, index, with, result));
        } else {
            partial.get_or_insert(PartialReason::CostCeiling);
        }
    }
    completed.sort_unstable_by_key(|(ordinal, ..)| *ordinal);
    let mut results: Vec<_> = run_cases
        .iter()
        .map(|case| {
            let mut arms = Arms::default();
            if let Some(error) = case.error() {
                arms.with.push(Run::failed(error.clone().into()));
            }
            arms
        })
        .collect();
    for (_, index, with, result) in completed {
        let arms = &mut results[index];
        let arm = if with {
            &mut arms.with
        } else {
            &mut arms.without
        };
        arm.push(result);
    }
    let mut document = report(
        run_cases,
        &results,
        &options,
        budget.spent(),
        started.elapsed(),
        partial,
    );
    document["startedAt"] = json!(started_at);
    let suite_ablation = cases
        .iter()
        .any(|case| case.error().is_none() && ablation(case));
    describe_suite(
        &mut document,
        (&root, plugin_id),
        &cases,
        &plugins,
        &options,
        suite_ablation,
    );
    let encoded = serde_json::to_string_pretty(&document).map_err(|error| error.to_string())?;
    let mut html_path = options.report.as_ref().map(|path| resolve(cwd, path));
    if !run_cases.is_empty() {
        let results_root = if named { cwd } else { &root };
        let results_relative = if named && options.eval_dir.is_none() {
            Path::new("evals")
        } else {
            &relative
        };
        let saved = options
            .output_dir
            .clone()
            .map_or_else(|| results_directory(results_root, results_relative), Ok)
            .and_then(|directory| {
                html_path.get_or_insert_with(|| directory.join("report.html"));
                let directory = resolve(cwd, &directory);
                write_report(&directory.join("aggregate-result.json"), &encoded)?;
                mocks::Recording::save(
                    &directory,
                    results
                        .iter_mut()
                        .flat_map(|arms| arms.with.iter_mut().chain(&mut arms.without))
                        .flat_map(|run| run.recordings.drain(..)),
                )
            });
        if let Err(error) = saved {
            eprintln!(
                "Warning: could not write results: {}",
                crate::tui::safe_text(&error)
            );
        }
    }
    report_api_errors(&results);
    let json_failed = emit_document(&options, cwd, &encoded, &document, partial);
    if let Some(path) = &html_path {
        write_html_report(cwd, path, &document);
    }
    Ok(if let Some(partial) = partial {
        partial.exit_code()
    } else if json_failed
        || run_cases.is_empty()
        || !errors.is_empty()
        || document["aggregates"]["casesPassed"] != document["aggregates"]["casesTotal"]
        || results
            .iter()
            .flat_map(Arms::runs)
            .any(|run| run.error.as_ref().is_some_and(RunError::is_fatal))
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

struct Runner<'a> {
    options: &'a Arguments,
    budget: &'a Budget,
    binary: &'a Path,
    plugins: &'a BTreeMap<PathBuf, Result<Plugin, String>>,
    real_servers: bool,
    interrupt: &'a Interrupt,
    diagnostics: Option<&'a ModelDiagnostics>,
}
