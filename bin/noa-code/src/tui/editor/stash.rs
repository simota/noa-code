use std::io;

use noa_code_core::Image;
use serde_json::{Map, Value, json};

use crate::background_sessions::{self, Job};

use super::queued_draft::image_range;
use super::{Draft, Editor, ImageChip};

pub(super) struct Stash {
    pub(super) draft: Draft,
    receipt: Option<String>,
}

pub(crate) struct StashRecord {
    pub(super) text: String,
    pub(super) cursor: usize,
    receipt: String,
    pub(super) images: Vec<ImageChip>,
}

impl StashRecord {
    pub(crate) const MAX_BYTES: usize = 10 * 1024 * 1024;

    pub(super) fn new(draft: &Draft) -> io::Result<Self> {
        let mut kept = 0;
        let mut cursor = 0;
        let mut text = String::new();
        let mut images = Vec::with_capacity(draft.images.len());
        let mut chips = draft.images.iter().peekable();
        let mut image_end = 0;
        for (index, (&ch, &pasted)) in draft.text.iter().zip(&draft.pasted).enumerate() {
            if let Some(chip) = chips.next_if(|chip| chip.range.start == index) {
                image_end = chip.range.end;
                images.push(ImageChip {
                    range: kept..kept + chip.range.len(),
                    image: chip.image.clone(),
                });
            }
            if !pasted || index < image_end {
                text.push(ch);
                kept += 1;
                cursor += usize::from(index < draft.cursor);
            }
        }
        Ok(Self {
            text,
            cursor,
            receipt: crate::managed_sessions::random_session_id()?,
            images,
        })
    }

    pub(crate) fn object(&self) -> Map<String, Value> {
        let mut object = Map::from_iter([
            ("text".into(), json!(self.text)),
            ("cursor".into(), json!(self.cursor)),
            ("receipt".into(), json!(self.receipt)),
        ]);
        if !self.images.is_empty() {
            let images: Vec<_> = self
                .images
                .iter()
                .map(|chip| {
                    json!({
                        "range": [chip.range.start, chip.range.end],
                        "media_type": chip.image.media_type(),
                        "data": chip.image.base64(),
                    })
                })
                .collect();
            object.insert("images".into(), json!(images));
        }
        object
    }

    pub(crate) fn read(bytes: &[u8]) -> io::Result<Self> {
        let object: Value = serde_json::from_slice(bytes)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid stashed draft.");
        let text = object["text"].as_str().ok_or_else(invalid)?;
        let cursor = object["cursor"]
            .as_u64()
            .and_then(|cursor| usize::try_from(cursor).ok())
            .ok_or_else(invalid)?;
        let receipt = object["receipt"].as_str().ok_or_else(invalid)?;
        let characters: Vec<_> = text.chars().collect();
        if cursor > characters.len() || characters.iter().any(|&ch| ch != '\n' && ch.is_control()) {
            return Err(invalid());
        }
        let mut images = Vec::new();
        if let Some(records) = object.get("images") {
            let mut previous_end = 0;
            for record in records.as_array().ok_or_else(invalid)? {
                let range =
                    image_range(&record["range"], &characters, previous_end).ok_or_else(invalid)?;
                if range.start < cursor && cursor < range.end {
                    return Err(invalid());
                }
                let image = record["media_type"]
                    .as_str()
                    .zip(record["data"].as_str())
                    .and_then(|(media_type, data)| Image::from_base64(media_type, data))
                    .ok_or_else(invalid)?;
                previous_end = range.end;
                images.push(ImageChip { range, image });
            }
        }
        Ok(Self {
            text: text.to_owned(),
            cursor,
            receipt: receipt.to_owned(),
            images,
        })
    }

    pub(super) fn into_draft(self) -> Draft {
        let text: Vec<_> = self.text.chars().collect();
        let mut pasted = vec![false; text.len()];
        for chip in &self.images {
            pasted[chip.range.clone()].fill(true);
        }
        Draft {
            pasted,
            text,
            cursor: self.cursor,
            images: self.images,
            collapsed: Vec::new(),
        }
    }
}

impl Editor {
    pub(in crate::tui) fn toggle_stash(
        &mut self,
        attached: Option<&Job>,
    ) -> io::Result<Option<&'static str>> {
        let resumed = if attached.is_none() {
            self.transcript
                .as_deref()
                .map(background_sessions::job_for_transcript)
                .transpose()?
                .flatten()
        } else {
            None
        };
        let job = attached.or(resumed.as_ref());
        if !self.text.is_empty() {
            let draft = self.draft();
            let record = job
                .map(|job| {
                    let record = StashRecord::new(&draft)?;
                    job.save_stash(&record)?;
                    Ok::<_, io::Error>(record)
                })
                .transpose()?;
            self.clear();
            self.stash = Some(Stash {
                draft,
                receipt: record.map(|record| record.receipt),
            });
            return Ok(Some("Draft stashed"));
        }

        let draft = if let Some(job) = job {
            let record = job.take_stash()?;
            let cached = self.stash.take();
            match (record, cached) {
                (Some(record), Some(cached))
                    if cached.receipt.as_ref() == Some(&record.receipt) =>
                {
                    Some(cached.draft)
                }
                (Some(record), _) => Some(record.into_draft()),
                (None, Some(cached)) if cached.receipt.is_none() => Some(cached.draft),
                _ => None,
            }
        } else {
            self.stash.take().map(|cached| cached.draft)
        };
        let Some(draft) = draft else {
            return Ok(None);
        };
        self.clear();
        self.restore(draft);
        Ok(Some("Draft restored"))
    }
}
