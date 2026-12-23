use super::*;

pub(super) fn resumable_here(
    cwd: &Path,
    repository: Option<&Repository>,
    saved: &noa_code_agent::SavedSession,
) -> bool {
    let includes =
        |path: &Path| cwd == path || repository.is_some_and(|repo| repo.contains_directory(path));
    (includes(&saved.config.cwd)
        || saved
            .context
            .worktree
            .as_ref()
            .is_some_and(|worktree| includes(&worktree.origin)))
        && !saved
            .stop
            .as_ref()
            .is_some_and(noa_code_agent::is_conversation_ended)
}

pub(super) fn pick_saved_session(
    cwd: &Path,
    repository: Option<&Repository>,
    rows: &[Row],
) -> io::Result<Option<PathBuf>> {
    let mut ids: HashSet<String> = rows.iter().map(|row| row.id().to_owned()).collect();
    let listed: HashSet<_> = rows
        .iter()
        .filter_map(|row| row.data["transcript"].as_str().map(Path::new))
        .collect();
    let store = managed_sessions::Store::from_environment()?;
    let now = SystemTime::now();
    let mut candidates = Vec::new();
    for path in store.paths(true)? {
        let Some(id) = managed_sessions::id_from_transcript(&path) else {
            continue;
        };
        if ids.contains(&id) || listed.contains(path.as_path()) {
            continue;
        }
        let Some(entry) = sessions::Entry::read(path) else {
            continue;
        };
        if !resumable_here(cwd, repository, &entry.saved) {
            continue;
        }
        let name = entry
            .saved
            .name
            .clone()
            .or_else(|| {
                sessions::user_tasks(&entry.saved.messages, &entry.saved.task_inputs)
                    .into_iter()
                    .next()
            })
            .unwrap_or_else(|| id[..8].to_owned());
        let name = clip_with_ellipsis(&name.split_whitespace().collect::<Vec<_>>().join(" "), 60);
        let label = format!("{name}  ·  {}", sessions::age(entry.modified, now));
        ids.insert(id);
        candidates.push((entry.path, label));
    }
    if candidates.is_empty() {
        return Err(io::Error::other(
            "No unlisted saved sessions in this project.",
        ));
    }
    let options: Vec<_> = candidates
        .iter()
        .map(|(_, label)| (label.as_str(), false))
        .collect();
    let selected = read_menu_on(
        (|| io::stderr().lock(), None),
        ("Resume a saved session", None),
        &options,
        false,
        0,
        false,
        MenuBindings::Select,
    )?;
    Ok(selected.map(|action| match action {
        MenuAction::Select(index, _) => candidates.swap_remove(index).0,
        MenuAction::Stop(_) => unreachable!("no team actions in a session picker"),
    }))
}

pub(super) fn resume_past_session(
    cwd: &Path,
    repository: Option<&Repository>,
    path: &Path,
    trust: bool,
) -> io::Result<String> {
    let source = noa_code_agent::SessionResume::open(&path.canonicalize()?).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            io::Error::other("This conversation is already open.")
        } else {
            error
        }
    })?;
    let saved = source.snapshot();
    if !resumable_here(cwd, repository, saved) {
        return Err(io::Error::other(
            "This session cannot be resumed from this project.",
        ));
    }
    let target = crate::working_directory(Some(&saved.config.cwd))?;
    crate::trust_background_workspace(&target, trust && target == cwd)?;
    jobs::resume_saved(source)
}
