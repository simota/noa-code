use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::settings::{DirectorySettings, InstructionSettings};

use super::{
    MENU_DETAIL, location, open_in_editor, result_location, safe_text, select_menu_item_at,
};

pub(crate) const HEADLESS: &str = "/memory isn't available in this environment.";

pub(crate) fn command(input: &str) -> bool {
    super::split_command(input).0 == "/memory"
}

pub(crate) fn run(directories: &DirectorySettings, roots: &[PathBuf], rich: bool) {
    let Some(instructions) = directories.instructions() else {
        println!("{HEADLESS}");
        return;
    };
    if let Err(error) = open(instructions, roots, rich) {
        eprintln!("Cannot open memory: {}", safe_text(&error.to_string()));
    }
    directories.refresh_auto_memory();
}

fn open(instructions: &InstructionSettings, roots: &[PathBuf], rich: bool) -> io::Result<()> {
    let mut initial = true;
    let mut selected_enabled = None;
    loop {
        let enabled = selected_enabled.unwrap_or_else(|| instructions.auto_memory_enabled());
        let state = if enabled { "on" } else { "off" };
        let can_toggle = instructions.can_toggle_auto_memory(enabled);
        let toggle = if can_toggle { "" } else { " · settings" };
        let mut labels = vec![format!("Auto memory {state}{toggle}")];
        let files = instructions.memory_files(roots).map_err(io::Error::other)?;
        let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
        labels.extend(files.iter().map(|path| {
            if interactive {
                file_label(path, instructions)
            } else {
                safe_text(&path.to_string_lossy())
            }
        }));
        let folder = instructions.auto_memory_directory().filter(|_| enabled);
        if folder.is_some() {
            labels.push("Open auto memory folder".into());
        }
        if !interactive {
            for label in labels {
                println!("{label}");
            }
            if let Some(folder) = folder {
                println!("{}", safe_text(&folder.to_string_lossy()));
            }
            return Ok(());
        }
        let options: Vec<_> = labels.iter().map(|label| (label.as_str(), false)).collect();
        let selected = usize::from(initial && !files.is_empty());
        let Some((index, _)) = select_menu_item_at(
            "Memory\nEnter selects · Esc closes",
            &options,
            false,
            selected,
        )?
        else {
            return Ok(());
        };
        if index == 0 {
            initial = false;
            if can_toggle {
                instructions.set_auto_memory_enabled(!enabled)?;
                selected_enabled = Some(!enabled);
            }
            continue;
        }
        if let Some(path) = files.get(index - 1) {
            return edit(path, instructions.workspace(), rich);
        }
        return open_folder(
            folder
                .as_deref()
                .expect("the folder action is only shown for a configured path"),
        );
    }
}

fn file_label(path: &Path, instructions: &InstructionSettings) -> String {
    let mut label = location(path, instructions.workspace());
    if !path.exists() {
        label.push(MENU_DETAIL);
        label.push_str("not created yet");
    }
    if let Some(scope) = instructions.memory_file_scope(path) {
        label.push(MENU_DETAIL);
        label.push_str(scope);
    }
    label
}

fn edit(path: &Path, workspace: &Path, rich: bool) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(io::Error::other("Expected a regular Markdown file.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path.parent().expect("instruction file directory"))?;
            crate::sessions::write_private(path, "")?;
        }
        Err(error) => return Err(error),
    }
    let location = result_location(path, workspace);
    match open_in_editor(path, rich, "noa-code-memory")? {
        Some(status) if status.success() => println!("Memory file: {location}"),
        Some(status) => {
            return Err(io::Error::other(format!(
                "The editor exited with {status}."
            )));
        }
        None => println!("Memory file: {location}\nSet VISUAL or EDITOR to open the file."),
    }
    Ok(())
}

fn open_folder(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let absolute = folder.canonicalize()?;
    let status = Command::new(program)
        .arg(&absolute)
        .stdin(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}.")))
    }
}
