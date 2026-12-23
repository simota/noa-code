use std::io;
use std::path::Path;

use noa_code_core::{Image, ToolOutput, ToolResultPart, encode_base64};
use serde_json::json;
use tokio::fs::File;
use tokio::io::AsyncReadExt;

const MAX_BYTES: u64 = 7_500_000;

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl Format {
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    fn matches_header(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => bytes.starts_with(b"\xff\xd8\xff"),
            Self::Gif => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            Self::Webp => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        }
    }
}

fn too_large() -> io::Error {
    io::Error::other(
        "Image data exceeds the model's inline image size limit. Resize the image or export a smaller copy and read that file.",
    )
}

fn encode(format: Format, bytes: &[u8]) -> Image {
    Image::from_base64(format.media_type(), &encode_base64(bytes)).expect("encoded image")
}

pub fn detect_inline_image(bytes: &[u8]) -> io::Result<Option<Image>> {
    let Some(format) = [Format::Png, Format::Jpeg, Format::Gif, Format::Webp]
        .into_iter()
        .find(|format| format.matches_header(bytes))
    else {
        return Ok(None);
    };
    if bytes.len() as u64 > MAX_BYTES {
        return Err(too_large());
    }
    Ok(Some(encode(format, bytes)))
}

pub(crate) async fn read(file: File, size: u64, format: Format) -> io::Result<ToolOutput> {
    if size > MAX_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(too_large());
    }
    let media_type = format.media_type();
    if !format.matches_header(&bytes) {
        return Err(io::Error::other(format!(
            "File is not a valid {media_type} image."
        )));
    }
    let image = encode(format, &bytes);
    let mut output = ToolOutput::ok("").with_response(json!({
        "type":"image",
        "file":{"base64":image.base64(),"type":media_type,"originalSize":bytes.len()}
    }));
    output.parts = Box::new([ToolResultPart::Image(image)]);
    Ok(output)
}
