use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use super::{eval_directory, has_eval_plugin, subdirectory};

#[derive(Args)]
pub(super) struct Arguments {
    name: Option<String>,
    #[arg(long)]
    bare: bool,
    #[arg(short, long)]
    interactive: bool,
    #[arg(long)]
    eval_dir: Option<PathBuf>,
}

impl Arguments {
    pub(super) async fn run(self, cwd: &Path) -> Result<ExitCode, String> {
        let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
        if self.interactive && !self.bare && !terminal {
            return Err("The authoring interview needs an interactive terminal. Drop --interactive to write a blank template.".into());
        }
        let bare = self.bare || !terminal;
        if bare && self.name.is_none() {
            return Err(
                "A case name is required for --bare. Run without --bare for the interview.".into(),
            );
        }
        if let Some(name) = self.name.as_deref() {
            validate_name(name)?;
        }
        let relative = eval_directory(Some(cwd), self.eval_dir.as_deref())?;
        if self.eval_dir.is_none() && !has_eval_plugin(cwd) {
            return Err(format!(
                "{} is not a plugin or skill folder. Run from its root, or pass --eval-dir to scaffold here on purpose.",
                cwd.display()
            ));
        }
        if !bare {
            return interview(cwd, &relative, self.name.as_deref()).await;
        }
        let name = self
            .name
            .as_deref()
            .expect("bare mode requires a case name");
        let directory = subdirectory(cwd, &relative, true)?.join(name);
        fs::create_dir(&directory)
            .map_err(|error| format!("Cannot create {}: {error}", directory.display()))?;
        let graders = directory.join("graders");
        let prompt = directory.join("prompt.md");
        let criteria = graders.join("criteria.md");
        let result = (|| {
            fs::create_dir(&graders)?;
            write_new(
                &prompt,
                "---\nmax_turns: 10\nallowed_tools: [Read, Glob, Grep, Skill]\n---\n\nTODO: describe what the agent should do\n",
            )?;
            write_new(
                &criteria,
                "---\ntype: llm\nweight: 1\n---\n\nTODO: describe what a successful response looks like\n",
            )
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&prompt);
            let _ = fs::remove_file(&criteria);
            let _ = fs::remove_dir(&graders);
            let _ = fs::remove_dir(&directory);
            return Err(format!("Cannot create the eval case: {error}"));
        }
        let case = relative.join(name);
        println!(
            "Created {} and {}",
            crate::tui::safe_text(&case.join("prompt.md").to_string_lossy()),
            crate::tui::safe_text(&case.join("graders/criteria.md").to_string_lossy())
        );
        Ok(ExitCode::SUCCESS)
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    if !name
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || name.contains("..")
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(format!(
            "Invalid case name {name:?}. Start with a letter or digit and use letters, digits, '.', '_' or '-'."
        ));
    }
    let stem = name
        .split('.')
        .next()
        .expect("case name")
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|suffix| matches!(suffix.as_bytes(), [b'1'..=b'9']))
        })
    {
        return Err(format!(
            "Invalid case name {name:?}: it is a reserved device name on Windows."
        ));
    }
    Ok(())
}

fn write_new(path: &Path, contents: &str) -> io::Result<()> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?
        .write_all(contents.as_bytes())
}

fn interview_guidance(relative: &Path, name: Option<&str>) -> String {
    let requested = name.map_or_else(String::new, |name| format!(" Include a case named {name}."));
    format!(
        "Interview me about the behavior this plugin should support. Read the plugin, ask for realistic inputs and success criteria, and propose eval cases. After I approve the proposal, put each case in its own directory under {} with prompt.md and graders/*.md, then run the selected cases and review their results with me.{requested}",
        serde_json::json!(relative.to_string_lossy())
    )
}

async fn interview(cwd: &Path, relative: &Path, name: Option<&str>) -> Result<ExitCode, String> {
    let guidance = interview_guidance(relative, name);
    if std::env::var_os("CLAUDECODE").as_deref() == Some(OsStr::new("1")) {
        println!("{guidance}");
        return Ok(ExitCode::SUCCESS);
    }
    let binary = std::env::current_exe().map_err(|error| error.to_string())?;
    let status = tokio::process::Command::new(binary)
        .current_dir(cwd)
        .kill_on_drop(true)
        .arg("--")
        .arg(guidance)
        .status()
        .await
        .map_err(|error| format!("Cannot open the authoring interview: {error}"))?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interview_names_the_requested_case() {
        let guidance = |name| interview_guidance(Path::new("evals"), name);
        assert!(guidance(Some("refund-flow")).ends_with(" Include a case named refund-flow."));
        assert!(guidance(None).ends_with("review their results with me."));
    }
}
