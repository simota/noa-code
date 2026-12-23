use std::io;

pub(crate) fn checkpoint_head(history: &[noa_code_agent::FileCheckpointRef]) -> Option<String> {
    history.last().map(|entry| entry.backup.clone())
}

pub(crate) fn copy_with_checkpoints<T>(
    head: Option<&str>,
    copy: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let Some(head) = head else {
        return copy();
    };
    let directory = crate::managed_sessions::state_directory()?.join("file-checkpoints");
    noa_code_tools::checkpoints::FileCheckpoints::copy_window(&directory, head, copy)
}
