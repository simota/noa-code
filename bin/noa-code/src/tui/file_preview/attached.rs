use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::PermissionRules;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

use super::{Location, MAX_BYTES, Preview, PreviewAccess};
use crate::background_sessions::create_private_fifo;
use crate::managed_sessions::{parse_session_id, random_session_id};

pub(crate) const REQUEST_PIPE: &str = "file-preview-requests";
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const RECHECK_INTERVAL: Duration = Duration::from_millis(200);
const MAX_REQUEST_BYTES: u64 = 32 * 1024;
const MAX_RESPONSE_BYTES: u64 = MAX_BYTES * 6 + MAX_REQUEST_BYTES;
type Response = Result<(String, Vec<String>, usize), String>;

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
        cwd: PathBuf,
        rules: Arc<PermissionRules>,
    ) -> io::Result<Self> {
        let requests = Pipe::create(input.with_file_name(REQUEST_PIPE))?;
        let mut receiver = OpenOptions::new().open_receiver(&requests.0)?;
        let keep_open = OpenOptions::new().open_sender(&requests.0)?;
        let queue = requests.0.clone();
        let cwd = Arc::new(cwd);
        let task = tokio::spawn(async move {
            let _keep_open = keep_open;
            let mut clients = JoinSet::new();
            let mut id = [0; 36];
            while receiver.read_exact(&mut id).await.is_ok() {
                while clients.try_join_next().is_some() {}
                let Ok(id) = std::str::from_utf8(&id) else {
                    continue;
                };
                let Ok(id) = parse_session_id(id) else {
                    continue;
                };
                let (input, output) = reply_paths(&queue, &id);
                let Ok(input) = OpenOptions::new().open_receiver(input) else {
                    continue;
                };
                let Ok(output) = OpenOptions::new().open_sender(output) else {
                    continue;
                };
                clients.spawn(serve(input, output, cwd.clone(), rules.clone()));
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

async fn serve(
    mut request: Receiver,
    mut response: Sender,
    cwd: Arc<PathBuf>,
    rules: Arc<PermissionRules>,
) -> io::Result<()> {
    let access = tokio::time::timeout(
        EXCHANGE_TIMEOUT,
        send_preview(&mut request, &mut response, cwd, rules),
    )
    .await??;
    if let Some(access) = access {
        let mut checks = tokio::time::interval(RECHECK_INTERVAL);
        loop {
            tokio::select! {
                _ = request.read_u8() => break,
                _ = checks.tick() => {
                    if !access.permitted() {
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

async fn send_preview(
    request: &mut Receiver,
    response: &mut Sender,
    cwd: Arc<PathBuf>,
    rules: Arc<PermissionRules>,
) -> io::Result<Option<PreviewAccess>> {
    let (path, line) = serde_json::from_slice(&read_frame(request, MAX_REQUEST_BYTES).await?)?;
    let preview =
        tokio::task::spawn_blocking(move || Preview::open(&cwd, &rules, &Location { path, line }))
            .await
            .map_err(io::Error::other)?;
    let (payload, access) = match preview {
        Ok(view) if view.permitted() => (Ok((view.name, view.lines, view.top)), Some(view.access)),
        Ok(_) => (
            Err(io::Error::from(io::ErrorKind::PermissionDenied).to_string()),
            None,
        ),
        Err(error) => (Err(error.to_string()), None),
    };
    let mut frame = serde_json::to_vec(&payload)?;
    frame.push(b'\n');
    response.write_all(&frame).await?;
    Ok(access)
}

pub(in crate::tui) fn request(
    queue: PathBuf,
    location: &Location,
) -> oneshot::Receiver<io::Result<Preview>> {
    let mut frame = serde_json::to_vec(&(&location.path, location.line)).expect("UTF-8 link path");
    frame.push(b'\n');
    let (mut send, receive) = oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = send.closed() => {}
            result = tokio::time::timeout(EXCHANGE_TIMEOUT, open(queue, frame)) => {
                let _ = send.send(result.map_err(io::Error::from).and_then(|result| result));
            }
        }
    });
    receive
}

fn reply_paths(queue: &Path, id: &str) -> (PathBuf, PathBuf) {
    (
        queue.with_file_name(format!("file-preview-input-{id}")),
        queue.with_file_name(format!("file-preview-output-{id}")),
    )
}

async fn open(queue: PathBuf, frame: Vec<u8>) -> io::Result<Preview> {
    let id = random_session_id()?;
    let mut queue_sender = OpenOptions::new().open_sender(&queue)?;
    let (input, output) = reply_paths(&queue, &id);
    let input = Pipe::create(input)?;
    let output = Pipe::create(output)?;
    let _input_reader = OpenOptions::new().open_receiver(&input.0)?;
    let mut request = OpenOptions::new().open_sender(&input.0)?;
    let mut reply = OpenOptions::new().open_receiver(&output.0)?;
    let _reply_writer = OpenOptions::new().open_sender(&output.0)?;
    queue_sender.write_all(id.as_bytes()).await?;
    request.write_all(&frame).await?;
    let response: Response =
        serde_json::from_slice(&read_frame(&mut reply, MAX_RESPONSE_BYTES).await?)?;
    let (name, lines, top) = response.map_err(io::Error::other)?;
    Ok(Preview {
        name,
        lines,
        top,
        access: PreviewAccess::Worker {
            _request: request,
            response: File::from(reply.into_nonblocking_fd()?),
        },
    })
}

async fn read_frame(stream: &mut Receiver, limit: u64) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    BufReader::new(stream.take(limit + 1))
        .read_until(b'\n', &mut frame)
        .await?;
    if frame.len() as u64 > limit || frame.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid file preview frame.",
        ));
    }
    Ok(frame)
}
