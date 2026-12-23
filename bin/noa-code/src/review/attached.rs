use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::PermissionRules;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe::OpenOptions;
use tokio::task::JoinHandle;

use super::comparison::{HEAD_TITLE, Snapshot, View, Workspace};
use crate::background_sessions::create_private_fifo;
use crate::managed_sessions::{parse_session_id, random_session_id};

pub(crate) const REQUEST_PIPE: &str = "workspace-diff-sources";
const COMPARISON_PIPE: &str = "workspace-diff-comparisons";
const LEGACY_PIPE: &str = "workspace-diff-requests";
const EDIT_MARKER: &str = "workspace-edited";
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: u64 = super::DIFF_LIMIT * 6 + 4096;
type WireSnapshot = Result<Option<(String, String, String)>, String>;

pub(crate) fn workspace_edited(requests: &Path) -> bool {
    requests.with_file_name(EDIT_MARKER).is_file()
}

pub(crate) fn set_workspace_edited(input: &Path, edited: bool) -> io::Result<()> {
    let path = input.with_file_name(EDIT_MARKER);
    if edited {
        fs::write(path, "")
    } else {
        match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

struct Pipe(PathBuf);

impl Pipe {
    fn create(path: PathBuf) -> io::Result<Self> {
        create_private_fifo(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) struct Worker {
    task: JoinHandle<()>,
    _requests: Pipe,
}

impl Worker {
    pub(crate) fn start(
        input: &Path,
        workspace: Arc<Workspace>,
        rules: Arc<PermissionRules>,
    ) -> io::Result<Self> {
        let requests = Pipe::create(input.with_file_name(REQUEST_PIPE))?;
        let mut reader = OpenOptions::new().open_receiver(&requests.0)?;
        let keep_open = OpenOptions::new().open_sender(&requests.0)?;
        let request_path = requests.0.clone();
        let task = tokio::spawn(async move {
            let _keep_open = keep_open;
            let mut request = [0; 45];
            while reader.read_exact(&mut request).await.is_ok() {
                let advance = request[0];
                if advance > 2 {
                    continue;
                }
                let turn = u64::from_be_bytes(request[1..9].try_into().expect("turn source"));
                let Ok(request_id) = std::str::from_utf8(&request[9..]) else {
                    continue;
                };
                let Ok(request_id) = parse_session_id(request_id) else {
                    continue;
                };
                let response = reply_path(&request_path, &request_id);
                let Ok(mut client) = OpenOptions::new().open_sender(response) else {
                    continue;
                };
                let workspace = workspace.clone();
                let read_rules = rules.clone();
                let mut diff = tokio::task::spawn_blocking(move || {
                    workspace.view(Some(&read_rules), advance, true, turn)
                })
                .await
                .unwrap_or_else(|_| failed("Could not collect changes.".to_owned()));
                if rules.has_read_restrictions() {
                    diff = failed(super::RESTRICTED.to_owned());
                }
                let snapshot = diff.snapshot.map(|snapshot| {
                    snapshot.map(|snapshot| (snapshot.title, snapshot.patch, snapshot.earlier))
                });
                let wire = (diff.turns, snapshot);
                let mut response = serde_json::to_vec(&wire).expect("serializable diff");
                response.push(b'\n');
                let _ = tokio::time::timeout(EXCHANGE_TIMEOUT, client.write_all(&response)).await;
            }
        });
        Ok(Self {
            task,
            _requests: requests,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn reply_path(requests: &Path, id: &str) -> PathBuf {
    requests.with_file_name(format!("workspace-diff-{id}"))
}

fn failed(message: String) -> View {
    View {
        turns: Vec::new(),
        snapshot: Err(message),
    }
}

pub(crate) async fn view(requests: &Path, advance: u8, turn: u64) -> View {
    match tokio::time::timeout(EXCHANGE_TIMEOUT, read_view(requests, advance, turn)).await {
        Ok(Ok(view)) => view,
        Ok(Err(error)) => failed(format!(
            "Cannot read the background worker's changes: {error}"
        )),
        Err(_) => failed("The background worker did not return its diff.".to_owned()),
    }
}

async fn read_view(requests: &Path, advance: u8, turn: u64) -> io::Result<View> {
    match OpenOptions::new().open_sender(requests) {
        Ok(sender) => {
            let mut header = [advance; 9];
            header[1..].copy_from_slice(&turn.to_be_bytes());
            let response = read_reply(requests, sender, &header).await?;
            let (turns, snapshot): (Vec<u64>, WireSnapshot) = serde_json::from_slice(&response)?;
            Ok(View {
                turns,
                snapshot: from_wire(snapshot),
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if turn != 0 {
                return Ok(failed(
                    "Restart the background worker to show turn edits.".into(),
                ));
            }
            let snapshot = read_previous(requests, advance).await?;
            Ok(View {
                turns: Vec::new(),
                snapshot,
            })
        }
        Err(error) => Err(error),
    }
}

fn from_wire(snapshot: WireSnapshot) -> Result<Option<Snapshot>, String> {
    snapshot.map(|snapshot| {
        snapshot.map(|(title, patch, earlier)| Snapshot {
            title,
            patch,
            earlier,
        })
    })
}

async fn read_previous(
    requests: &Path,
    advance: u8,
) -> io::Result<Result<Option<Snapshot>, String>> {
    let comparison = requests.with_file_name(COMPARISON_PIPE);
    match OpenOptions::new().open_sender(&comparison) {
        Ok(sender) => {
            let response = read_reply(&comparison, sender, &[advance]).await?;
            Ok(from_wire(serde_json::from_slice(&response)?))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let legacy = requests.with_file_name(LEGACY_PIPE);
            let sender = OpenOptions::new().open_sender(&legacy)?;
            if advance != 0 {
                return Ok(Err(
                    "Restart the background worker to change the diff base.".into(),
                ));
            }
            let response = read_reply(&legacy, sender, &[]).await?;
            let snapshot: Result<Option<String>, String> = serde_json::from_slice(&response)?;
            Ok(snapshot.map(|snapshot| {
                snapshot.map(|patch| Snapshot {
                    title: HEAD_TITLE.into(),
                    patch,
                    earlier: String::new(),
                })
            }))
        }
        Err(error) => Err(error),
    }
}

async fn read_reply(
    requests: &Path,
    mut sender: tokio::net::unix::pipe::Sender,
    header: &[u8],
) -> io::Result<Vec<u8>> {
    let id = random_session_id()?;
    let reply = Pipe::create(reply_path(requests, &id))?;
    let reader = OpenOptions::new().open_receiver(&reply.0)?;
    let _keep_open = OpenOptions::new().open_sender(&reply.0)?;
    let mut request = Vec::with_capacity(header.len() + id.len());
    request.extend_from_slice(header);
    request.extend_from_slice(id.as_bytes());
    sender.write_all(&request).await?;
    let mut response = Vec::new();
    BufReader::new(reader.take(MAX_RESPONSE_BYTES + 1))
        .read_until(b'\n', &mut response)
        .await?;
    if response.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(io::Error::other("Diff response exceeds the size limit"));
    }
    Ok(response)
}
