use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::super::cases::Case;
use super::super::{Arguments, checked_subdirectory};
use super::outcome::{Arms, PartialReason, Run, RunError};
use super::staging::Plugin;

pub(super) fn report(
    cases: &[Case],
    results: &[Arms],
    options: &Arguments,
    cost: f64,
    duration: Duration,
    partial: Option<PartialReason>,
) -> Value {
    let mean =
        |runs: &[Run]| runs.iter().map(|run| run.score).sum::<f64>() / runs.len().max(1) as f64;
    let pass_rate = |runs: &[Run]| {
        runs.iter()
            .filter(|run| run.passed(options.threshold))
            .count() as f64
            / runs.len().max(1) as f64
    };
    let runs = |runs: &[Run]| {
        runs.iter()
            .map(|run| {
                let metrics = &run.metrics;
                let mut value = json!({
                    "score": run.score,
                    "passed": run.passed(options.threshold),
                    "turns": metrics.candidate.turns,
                    "costUsd": metrics.candidate.cost,
                    "judgeCostUsd": metrics.judge_cost,
                    "durationSeconds": metrics.duration.as_secs_f64(),
                    "startedAt": metrics.started_at,
                    "tracePath": metrics.candidate.trace_path.as_deref()
                        .map(Path::to_string_lossy).unwrap_or_default(),
                    "error": run.error.as_ref().map(RunError::message),
                    "graders": run.graders,
                    "skippedPaidGraders": run.skipped_paid,
                });
                if let Some(abort) = &run.aborted {
                    value["aborted"] = abort.json();
                }
                value
            })
            .collect::<Vec<_>>()
    };
    let mut passed = 0;
    let mut sum = 0.0;
    let mut sum_pass_rates = 0.0;
    let mut deltas = Vec::new();
    let rows: Vec<_> = cases
        .iter()
        .zip(results)
        .map(|(case, arms)| {
            let score = mean(&arms.with);
            let rate = pass_rate(&arms.with);
            sum += score;
            sum_pass_rates += rate;
            if case.error().is_none() && !arms.with.is_empty() && score >= options.threshold {
                passed += 1;
            }
            let mut row = json!({
                "name": case.name,
                "dir": if case.directory.as_os_str().is_empty() { Path::new(".") } else { &case.directory }.to_string_lossy(),
                "source": case.source,
                "prompt": case.prompt,
                "promptMarkdown": case.prompt,
                "runsPerCase": options.runs.map_or(case.runs, usize::from),
                "timeoutSeconds": case.timeout,
                "maxTurns": case.max_turns,
                "graders": case.graders.iter().map(|grader| &grader.definition).collect::<Vec<_>>(),
                "aggregates":{"score":score,"passRate":rate},
                "arms":{"with":runs(&arms.with)},
            });
            if !arms.without.is_empty() {
                row["arms"]["without"] = json!(runs(&arms.without));
            }
            if !arms.without.is_empty() && !arms.runs().any(Run::api_error) {
                let baseline = mean(&arms.without);
                row["aggregates"]["baselineScore"] = json!(baseline);
                row["aggregates"]["scoreWithout"] = json!(baseline);
                row["aggregates"]["passRateWithout"] = json!(pass_rate(&arms.without));
                if !arms.with.is_empty() {
                    let delta = score - baseline;
                    deltas.push(delta);
                    row["aggregates"]["delta"] = json!(delta);
                }
            }
            row
        })
        .collect();
    let mut document = json!({
        "schemaVersion": 1,
        "partial": partial.is_some(),
        "costUsd": cost,
        "durationSeconds": duration.as_secs_f64(),
        "claudeVersion": env!("CARGO_PKG_VERSION"),
        "aggregates": {
            "overallScore": sum / cases.len().max(1) as f64,
            "overallPassRate": sum_pass_rates / cases.len().max(1) as f64,
            "casesPassed": passed,
            "casesTotal": cases.len(),
        },
        "cases": rows,
    });
    if let Some(reason) = partial {
        document["partialReason"] = json!(reason.label());
    }
    if !deltas.is_empty() {
        document["aggregates"]["meanDelta"] =
            json!(deltas.iter().sum::<f64>() / deltas.len() as f64);
    }
    document
}

pub(super) fn output_path(cwd: &Path, path: &Path) -> PathBuf {
    let mut destination = PathBuf::new();
    for part in cwd.join(path).components() {
        if part == Component::ParentDir {
            destination.pop();
        } else {
            destination.push(part);
        }
    }
    destination
}

pub(super) fn results_directory(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    let relative = relative.join("results");
    let base = loop {
        match checked_subdirectory(root, &relative, true) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            result => break result.map_err(|error| error.to_string())?,
        }
    };
    let stamp = crate::wall_clock::utc_timestamp(SystemTime::now())
        .ok_or("Cannot format the eval result timestamp")?
        .replace([':', '.'], "-");
    let mut directory = base.join(&stamp);
    let mut sequence = 1;
    loop {
        match fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                directory = base.join(format!("{stamp}-{sequence}"));
                sequence += 1;
            }
            Err(error) => return Err(format!("Cannot create {}: {error}", directory.display())),
        }
    }
}

pub(super) fn write_report(path: &Path, text: &str) -> Result<(), String> {
    let describing = || format!("Cannot write {}", path.display());
    let parent = path
        .parent()
        .ok_or_else(|| format!("{}: expected a file path", describing()))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", describing()))?;
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(format!("{}: destination is a symlink", describing()));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!(
                "{}: destination is not a regular file",
                describing()
            ));
        }
        Ok(metadata) if metadata.nlink() > 1 => {
            return Err(format!("{}: destination is hard-linked", describing()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", describing())),
    }
    crate::settings::replace_file_contents(path, text)
        .map_err(|error| format!("{}: {error}", describing()))
}

pub(super) fn html(document: &Value) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let scores = |score: &Value| {
        score
            .as_f64()
            .map_or_else(|| "–".into(), |value| format!("{:.1}%", 100.0 * value))
    };
    let mut cases = String::new();
    for case in document["cases"].as_array().expect("case reports") {
        let name = escape(case["name"].as_str().unwrap_or_default());
        let aggregates = &case["aggregates"];
        let detail = serde_json::to_string_pretty(&case["arms"]).expect("serializable case runs");
        cases.push_str(&format!(
            "<tr><th scope=\"row\"><details><summary>{name}</summary><p>{}</p><pre>{}</pre></details></th><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(case["prompt"].as_str().unwrap_or_default()), escape(&detail), scores(&aggregates["score"]), scores(&aggregates["baselineScore"]), scores(&aggregates["delta"]),
        ));
    }
    let aggregates = &document["aggregates"];
    let partial = if document["partial"] == true {
        "<p>Results are partial.</p>"
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Plugin evaluation</title><style>body{{font:1rem system-ui;background:#f8fafc;color:#172033;margin:3rem auto;padding:0 1rem;max-width:65rem}}table{{width:100%;border-collapse:collapse;text-align:left}}th,td{{padding:.8rem;border-bottom:1px solid #c3ccd9;vertical-align:top}}th[scope=row]{{width:55%;font-weight:500}}td{{font-variant-numeric:tabular-nums}}summary{{cursor:pointer}}pre{{white-space:pre-wrap;overflow-wrap:anywhere;background:#edf2f7;padding:1rem}}@media(max-width:40rem){{th,td{{padding:.5rem}}body{{margin:1.5rem auto}}}}</style><main><h1>Plugin evaluation</h1><p>Overall score {} · {} of {} cases passed</p>{partial}<table><thead><tr><th scope=\"col\">Case</th><th scope=\"col\">With plugin</th><th scope=\"col\">Baseline</th><th scope=\"col\">Difference</th></tr></thead><tbody>{cases}</tbody></table></main></html>\n",
        scores(&aggregates["overallScore"]),
        aggregates["casesPassed"],
        aggregates["casesTotal"],
    )
}

pub(super) fn describe_suite(
    document: &mut Value,
    (root, plugin_id): (&Path, Option<String>),
    cases: &[Case],
    plugins: &BTreeMap<PathBuf, Result<Plugin, String>>,
    options: &Arguments,
    ablation: bool,
) {
    let mut reported_plugins = BTreeSet::new();
    document["suite"] = json!({
        "root": root.to_string_lossy(),
        "ablation": if ablation { "with-without" } else { "none" },
        "threshold": options.threshold,
        "concurrency": options.concurrency,
        "plugins": cases.iter()
            .filter(|case| case.error().is_none())
            .flat_map(|case| case.plugins.as_ref().expect("resolved plugins"))
            .filter(|path| reported_plugins.insert(*path))
            .map(|path| json!({"name": plugins[path].as_ref().expect("staged plugin").name, "path": path.to_string_lossy()}))
            .collect::<Vec<_>>(),
    });
    if let Some(id) = plugin_id {
        document["suite"]["pluginId"] = json!(id);
    }
    if let Some(model) = &options.model {
        document["suite"]["modelOverride"] = json!(model);
    }
    if let Some(model) = &options.judge_model {
        document["suite"]["judgeModel"] = json!(model);
    }
    if let Some(filter) = &options.case {
        document["suite"]["caseFilter"] = json!(filter);
    }
    if !options.tag.is_empty() {
        document["suite"]["tagFilters"] = json!(options.tag);
    }
}

pub(super) fn report_api_errors(results: &[Arms]) {
    let api_errors = results
        .iter()
        .flat_map(Arms::runs)
        .filter(|run| run.api_error())
        .count();
    match api_errors {
        0 => {}
        1 => eprintln!("1 run ended on an API error and scored 0 without grading."),
        count => eprintln!("{count} runs ended on an API error and scored 0 without grading."),
    }
}

pub(super) fn emit_document(
    options: &Arguments,
    cwd: &Path,
    encoded: &str,
    document: &Value,
    partial: Option<PartialReason>,
) -> bool {
    match &options.json {
        Some(None) => {
            println!("{encoded}");
            false
        }
        Some(Some(path)) => match write_report(&output_path(cwd, path), encoded) {
            Ok(()) => {
                println!("Wrote {}", crate::tui::safe_text(&path.to_string_lossy()));
                false
            }
            Err(error) => {
                eprintln!(
                    "Warning: could not write --json result: {}",
                    crate::tui::safe_text(&error)
                );
                true
            }
        },
        None => {
            match partial {
                Some(PartialReason::Interrupted | PartialReason::Terminated) => {
                    println!("Evaluation interrupted. Results are partial.");
                }
                Some(PartialReason::AuthFailed) => {
                    println!(
                        "Evaluation stopped after an authentication failure. Results are partial."
                    );
                }
                _ => {}
            }
            for case in document["cases"].as_array().expect("case reports") {
                let name = crate::tui::safe_text(case["name"].as_str().unwrap_or_default());
                let aggregates = &case["aggregates"];
                let score = aggregates["score"].as_f64().unwrap_or_default() * 100.0;
                if case["arms"].get("without").is_some() {
                    let baseline = aggregates["scoreWithout"]
                        .as_f64()
                        .map_or_else(|| "—".into(), |value| format!("{:.1}%", value * 100.0));
                    let delta = aggregates["delta"]
                        .as_f64()
                        .map_or_else(|| "—".into(), |value| format!("{:+.1} pts", value * 100.0));
                    println!("{name}  {score:.1}%  Baseline {baseline}  Δ {delta}");
                } else {
                    println!("{name}  {score:.1}%");
                }
                if let Some(error) = case["arms"]["with"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|run| run["error"].as_str())
                {
                    println!("  {}", crate::tui::safe_text(error));
                }
            }
            false
        }
    }
}

pub(super) fn write_html_report(cwd: &Path, path: &Path, document: &Value) {
    match write_report(&output_path(cwd, path), &html(document)) {
        Ok(()) => eprintln!("Report: {}", crate::tui::safe_text(&path.to_string_lossy())),
        Err(error) => eprintln!(
            "Couldn't write the report to {}: {}",
            crate::tui::safe_text(&path.to_string_lossy()),
            crate::tui::safe_text(&error),
        ),
    }
}
