use std::sync::Arc;

use crate::base64::inline_base64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    media_type: &'static str,
    base64: Arc<str>,
}

impl Image {
    pub fn from_base64(media_type: &str, data: &str) -> Option<Self> {
        let media_type = match media_type {
            "image/jpeg" => "image/jpeg",
            "image/png" => "image/png",
            "image/gif" => "image/gif",
            "image/webp" => "image/webp",
            _ => return None,
        };
        let base64 = inline_base64(data)?;
        Some(Self { media_type, base64 })
    }

    pub fn media_type(&self) -> &str {
        self.media_type
    }

    pub fn base64(&self) -> &str {
        &self.base64
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pdf {
    pub filename: String,
    base64: Arc<str>,
}

impl Pdf {
    pub fn from_base64(filename: String, data: &str) -> Option<Self> {
        Some(Self {
            filename,
            base64: inline_base64(data)?,
        })
    }

    pub fn base64(&self) -> &str {
        &self.base64
    }
}
