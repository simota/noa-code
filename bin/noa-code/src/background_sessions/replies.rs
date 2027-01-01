use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};

use noa_code_agent::SessionSource;
use serde_json::{Map, Value, json};

use super::{
    Job, encode_frame, managed_sessions, open_private_job_file, prompt_frame, run_name, settings,
};

const PENDING_REPLIES: &str = "pending-replies.json";
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_BYTES: usize = MAX_TEXT_BYTES + crate::print_input::MAX_FRAME_BYTES;

struct Pending {
    identity: String,
    delivered_to: Option<String>,
    replies: Vec<Reply>,
}

struct Reply {
    id: String,
    text: String,
    image_frame: Option<Value>,
}

impl Reply {
    fn frame(&self) -> Value {
        let mut frame = self
            .image_frame
            .clone()
            .unwrap_or_else(|| prompt_frame(&self.text, None));
        frame["uuid"] = json!(self.id);
        frame
    }
}

impl Pending {
    fn load(job: &Job) -> io::Result<Option<Self>> {
        let path = job.directory.join(PENDING_REPLIES);
        match path.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut bytes = Vec::new();
        open_private_job_file(&path, &job.directory)?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(too_large());
        }
        let mut record: Map<String, Value> = serde_json::from_slice(&bytes)?;
        let replies = serde_json::from_value::<Vec<Map<String, Value>>>(
            record.remove("replies").unwrap_or(Value::Null),
        )?
        .into_iter()
        .map(|mut reply| -> io::Result<Reply> {
            Ok(Reply {
                id: serde_json::from_value(reply.remove("id").unwrap_or(Value::Null))?,
                text: serde_json::from_value(reply.remove("text").unwrap_or(Value::Null))?,
                image_frame: reply
                    .remove("image_frame")
                    .map(serde_json::from_value::<Map<String, Value>>)
                    .transpose()?
                    .map(Value::Object),
            })
        })
        .collect::<io::Result<_>>()?;
        Ok(Some(Self {
            identity: serde_json::from_value(record.remove("identity").unwrap_or(Value::Null))?,
            delivered_to: serde_json::from_value(
                record.remove("delivered_to").unwrap_or(Value::Null),
            )?,
            replies,
        }))
    }

    fn save(&self, job: &Job) -> io::Result<()> {
        let replies: Vec<_> = self
            .replies
            .iter()
            .map(|reply| {
                let mut value = json!({"id":reply.id,"text":reply.text});
                if let Some(frame) = &reply.image_frame {
                    value["image_frame"] = frame.clone();
                }
                value
            })
            .collect();
        let value = json!({
            "identity":self.identity,
            "delivered_to":self.delivered_to,
            "replies":replies,
        });
        let mut text = serde_json::to_string(&value)?;
        text.push('\n');
        let limit = if self.replies.iter().any(|reply| reply.image_frame.is_some()) {
            MAX_BYTES
        } else {
            MAX_TEXT_BYTES
        };
        if text.len() > limit {
            return Err(too_large());
        }
        settings::replace_file_contents(&job.directory.join(PENDING_REPLIES), &text)
    }
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        "Saved replies exceed the pending input limit.",
    )
}

pub(super) fn waiting(job: &Job) -> io::Result<bool> {
    Ok(Pending::load(job)?.is_some())
}

pub(super) fn defer(
    job: &Job,
    source: &SessionSource,
    text: &str,
    image_frame: Option<Value>,
) -> io::Result<()> {
    let identity = source.storage_identity()?;
    let mut pending = Pending::load(job)?.unwrap_or_else(|| Pending {
        identity: identity.clone(),
        delivered_to: None,
        replies: Vec::new(),
    });
    if pending.identity != identity {
        return Err(io::Error::other(
            "Previously saved replies belong to a different transcript.",
        ));
    }
    remove_delivered(job, source, &mut pending)?;
    let reply = Reply {
        id: managed_sessions::random_session_id()?,
        text: text.to_owned(),
        image_frame,
    };
    if reply.image_frame.is_some() {
        encode_frame(&reply.frame())?;
    }
    pending.replies.push(reply);
    pending.save(job)
}

pub(super) fn stage(
    job: &Job,
    generation: &str,
    source_identity: &str,
    input: &mut File,
) -> io::Result<()> {
    let Some(mut pending) = Pending::load(job)? else {
        return Ok(());
    };
    let Some(path) = job.transcript()? else {
        return Ok(());
    };
    let source = SessionSource::open_live_fork(&path)?;
    let identity = source.storage_identity()?;
    if pending.identity != identity || source_identity != identity {
        return Ok(());
    }
    remove_delivered(job, &source, &mut pending)?;
    if pending.replies.is_empty() {
        return fs::remove_file(job.directory.join(PENDING_REPLIES));
    }
    for reply in &pending.replies {
        input.write_all(&encode_frame(&reply.frame())?)?;
    }
    pending.delivered_to = Some(generation.to_owned());
    pending.save(job)
}

fn remove_delivered(job: &Job, source: &SessionSource, pending: &mut Pending) -> io::Result<()> {
    let recorded: HashSet<&str> = source
        .snapshot()
        .task_inputs
        .iter()
        .flatten()
        .filter_map(|task| task.message_uuid.as_deref())
        .collect();
    let mut waiting: HashSet<String> = pending
        .replies
        .iter()
        .map(|reply| reply.id.clone())
        .collect();
    waiting.retain(|id| !recorded.contains(id.as_str()));
    if let Some(generation) = pending.delivered_to.as_deref()
        && !waiting.is_empty()
    {
        remove_finished_replies(job, generation, &mut waiting)?;
    }
    pending.replies.retain(|reply| waiting.contains(&reply.id));
    Ok(())
}

fn remove_finished_replies(
    job: &Job,
    generation: &str,
    waiting: &mut HashSet<String>,
) -> io::Result<()> {
    let generation = managed_sessions::parse_session_id(generation).map_err(io::Error::other)?;
    let run = job.directory.join(run_name(&generation));
    let Some(run) = settings::private_directory(&run)? else {
        return Ok(());
    };
    let output = match File::open(run.join("output")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for line in BufReader::new(output).lines() {
        if let Ok(frame) = serde_json::from_str::<Value>(&line?)
            && frame["type"] == "result"
            && let Some(uuid) = frame["user_message_uuid"].as_str()
        {
            waiting.remove(uuid);
            if waiting.is_empty() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::QueuedDraft;
    use noa_code_core::{Block, Image};

    #[test]
    fn pending_clipboard_reply_can_exceed_the_text_reply_limit() {
        let directory = noa_code_tools::tempdir().unwrap();
        let job = Job {
            directory: directory.path().to_owned(),
            run: directory.path().to_owned(),
        };
        let image = Image::from_base64("image/png", &"YWFh".repeat(600_000)).unwrap();
        let text = "[Image #1]";
        let draft = QueuedDraft::read_clipboard_layout(
            &json!({"text":text,"ranges":[[0,text.len()]]}),
            &[Block::Image(image.clone())],
        )
        .unwrap();
        let id = managed_sessions::random_session_id().unwrap();
        let pending = Pending {
            identity: "fixture".into(),
            delivered_to: None,
            replies: vec![Reply {
                id: id.clone(),
                text: text.into(),
                image_frame: Some(prompt_frame(text, Some(&draft))),
            }],
        };
        pending.save(&job).unwrap();
        assert!(
            directory
                .path()
                .join(PENDING_REPLIES)
                .metadata()
                .unwrap()
                .len()
                > MAX_TEXT_BYTES as u64
        );
        let delivered = Pending::load(&job).unwrap().unwrap().replies[0].frame();
        assert_eq!(delivered["uuid"], id);
        assert_eq!(
            delivered["message"]["content"][0]["source"]["data"],
            image.base64()
        );
        assert_eq!(delivered["noa_clipboard"]["text"], text);
    }
}
