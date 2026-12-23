use std::collections::HashSet;
use std::io;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::Job;
use super::attach::Frames;

pub(crate) struct FileLinkClient {
    pub(super) job: Job,
    pub(super) replies: Option<(Frames, HashSet<String>)>,
}

impl FileLinkClient {
    pub(crate) fn request(&mut self, path: &Path) -> io::Result<()> {
        let (_, pending) = if let Some(replies) = &mut self.replies {
            replies
        } else {
            let mut file = self.job.output()?.into_inner();
            file.seek(SeekFrom::End(0))?;
            self.replies.insert((Frames::new(file), HashSet::new()))
        };
        pending.insert(self.job.resolve_file_link(path)?);
        Ok(())
    }

    pub(crate) fn pending(&self) -> bool {
        self.replies
            .as_ref()
            .is_some_and(|(_, pending)| !pending.is_empty())
    }

    pub(crate) fn into_pending(self) -> HashSet<String> {
        self.replies
            .map_or_else(HashSet::new, |(_, pending)| pending)
    }

    pub(crate) fn poll(&mut self) -> io::Result<Vec<io::Result<PathBuf>>> {
        let Some((mut output, mut pending)) = self.replies.take() else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for _ in 0..128 {
            if pending.is_empty() {
                break;
            }
            let Some(frame) = output.next()? else {
                if !self.job.active()? {
                    results.push(Err(io::Error::other("This session has stopped.")));
                    pending.clear();
                }
                break;
            };
            if frame["type"] == "control_response"
                && let Some(id) = frame["response"]["request_id"].as_str()
                && pending.remove(id)
            {
                results.push(resolved_file_link(&frame["response"]));
            }
        }
        if !pending.is_empty() {
            self.replies = Some((output, pending));
        }
        Ok(results)
    }
}

pub(crate) fn resolved_file_link(response: &Value) -> io::Result<PathBuf> {
    response["response"]["path"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| {
            io::Error::other(
                response["error"]
                    .as_str()
                    .unwrap_or("File link unavailable."),
            )
        })
}
