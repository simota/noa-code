use std::collections::BTreeMap;
use std::io::{self, SeekFrom};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use noa_code_core::{Image, Pdf, ToolOutput, ToolResultPart, encode_base64};
use serde_json::json;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::process::Command;
use tokio::time::timeout;

const MAX_PAGES: u32 = 20;
const WHOLE_FILE_PAGES: u32 = 10;
const WHOLE_FILE_BYTES: u64 = 20 * 1024 * 1024;
const RENDER_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const RENDER_OUTPUT_BYTES: u64 = 24 * 1024 * 1024;
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(crate) struct PageRange {
    first: u32,
    last: u32,
}

impl PageRange {
    pub(crate) fn parse(value: &str) -> Result<Self, &'static str> {
        let (first, last) = value.split_once('-').unwrap_or((value, value));
        let page = |value: &str| {
            let value = value.trim();
            value
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| value.parse::<i32>().ok())
                .flatten()
                .filter(|&page| page > 0)
                .map(|page| page as u32)
        };
        let range = page(first)
            .zip(page(last))
            .filter(|(first, last)| first <= last)
            .map(|(first, last)| Self { first, last })
            .ok_or("pages must specify a positive PDF page or an inclusive range such as 1-5")?;
        if range.last - range.first >= MAX_PAGES {
            return Err("Read can render at most 20 pages per call");
        }
        Ok(range)
    }
}

pub(crate) fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

pub(crate) async fn read(
    path: &Path,
    mut file: File,
    original_size: u64,
    range: Option<PageRange>,
) -> io::Result<ToolOutput> {
    let size_limit = if range.is_some() {
        RENDER_INPUT_BYTES
    } else {
        WHOLE_FILE_BYTES
    };
    if original_size > size_limit {
        return Err(io::Error::other(if range.is_some() {
            "PDF exceeds the 128 MiB rendering limit. Split it into smaller PDFs before reading."
        } else {
            "PDF exceeds the whole-file size limit. Read a page range with pages."
        }));
    }
    let mut header = Vec::with_capacity(1024);
    (&mut file).take(1024).read_to_end(&mut header).await?;
    if !header.windows(5).any(|window| window == b"%PDF-") {
        return Err(io::Error::other("File is not a valid PDF."));
    }
    let info = page_info(&mut file).await?;
    if let Some(range) = range {
        return render(
            path,
            &mut file,
            original_size,
            range,
            info.map(|info| info.pages),
            "pdftoppm",
        )
        .await;
    }
    if let Some(info) = info {
        if info.pages > WHOLE_FILE_PAGES {
            return Err(io::Error::other(format!(
                "This PDF has {} pages. Use pages (for example, \"1-10\") to read at most 20 pages per call.",
                info.pages
            )));
        }
        if info.encrypted {
            return Err(io::Error::other(
                "This PDF is encrypted. Use pages or export a decrypted PDF.",
            ));
        }
    }
    file.seek(SeekFrom::Start(0)).await?;
    let bytes = read_limited(file, WHOLE_FILE_BYTES).await?;
    let data = encode_base64(&bytes);
    let filename = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let pdf = Pdf::from_base64(filename.clone(), &data).expect("encoded PDF");
    let mut output = ToolOutput::ok(format!("PDF: {filename} ({} bytes)", bytes.len()))
        .with_response(json!({"type":"pdf","file":{
            "filePath":path.to_string_lossy(),"base64":data,"originalSize":bytes.len(),
        }}));
    output.parts = Box::new([ToolResultPart::Pdf(pdf)]);
    Ok(output)
}

struct PageInfo {
    pages: u32,
    encrypted: bool,
}

async fn pdf_command(program: &str, file: &mut File) -> io::Result<Command> {
    file.seek(SeekFrom::Start(0)).await?;
    let input = file.try_clone().await?.into_std().await;
    let mut command = Command::new(program);
    command
        .kill_on_drop(true)
        .env("LC_ALL", "C")
        .stdin(Stdio::from(input))
        .stderr(Stdio::null());
    Ok(command)
}

async fn page_info(file: &mut File) -> io::Result<Option<PageInfo>> {
    let mut command = pdf_command("pdfinfo", file).await?;
    let mut child = match command.arg("-").stdout(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let report = timeout(Duration::from_secs(10), async {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .expect("piped pdfinfo stdout")
            .take(65_536)
            .read_to_end(&mut bytes)
            .await?;
        if !child.wait().await?.success() {
            return Err(io::Error::other(
                "Could not inspect this PDF. It may be invalid or password-protected.",
            ));
        }
        Ok::<_, io::Error>(bytes)
    })
    .await
    .map_err(|_| io::Error::other("pdfinfo timed out while inspecting the PDF."))??;
    let report = String::from_utf8_lossy(&report);
    let value = |label| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(label).map(str::trim))
    };
    let pages = value("Pages:")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|&pages| pages > 0)
        .ok_or_else(|| io::Error::other("pdfinfo did not report a positive page count."))?;
    Ok(Some(PageInfo {
        pages,
        encrypted: value("Encrypted:").is_some_and(|value| value.starts_with("yes")),
    }))
}

async fn read_limited(file: File, max_bytes: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut data).await?;
    if data.len() as u64 > max_bytes {
        return Err(io::Error::other(
            "PDF result exceeds the inline size limit. Read fewer pages per call.",
        ));
    }
    Ok(data)
}

async fn render(
    path: &Path,
    file: &mut File,
    original_size: u64,
    mut range: PageRange,
    total_pages: Option<u32>,
    program: &str,
) -> io::Result<ToolOutput> {
    if let Some(total) = total_pages {
        range.last = range.last.min(total);
        if range.first > range.last {
            return Err(io::Error::other(format!(
                "PDF page {} is past the end of the {total}-page document.",
                range.first
            )));
        }
    }
    let directory = tempfile::Builder::new().prefix("noa-pdf-").tempdir()?;
    let mut command = pdf_command(program, file).await?;
    command
        .current_dir(directory.path())
        .stdout(Stdio::null())
        .args([
            "-f",
            &range.first.to_string(),
            "-l",
            &range.last.to_string(),
            "-forcenum",
            "-scale-to",
            "1500",
            "-jpeg",
            "-jpegopt",
            "quality=85",
            "-",
            "page",
        ]);
    let status = timeout(RENDER_TIMEOUT, command.status())
        .await
        .map_err(|_| io::Error::other("pdftoppm timed out. Read a smaller page range."))?
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::other(
                    "pdftoppm is not installed. Install poppler-utils to read PDF page ranges.",
                )
            } else {
                error
            }
        })?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "pdftoppm could not render the requested PDF pages ({status})."
        )));
    }

    let mut files = BTreeMap::new();
    let mut entries = tokio::fs::read_dir(directory.path()).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        if let Some(page) = name
            .to_str()
            .and_then(|name| name.strip_prefix("page-"))
            .and_then(|name| name.strip_suffix(".jpg"))
            .and_then(|index| index.parse::<u32>().ok())
            .filter(|index| (range.first..=range.last).contains(index))
        {
            files.insert(page, entry.path());
        }
    }
    let (&last_file, _) = files.last_key_value().ok_or_else(|| {
        io::Error::other("pdftoppm returned no images for the requested PDF pages.")
    })?;
    if total_pages.is_none() {
        range.last = last_file;
    }
    let mut budget = RENDER_OUTPUT_BYTES;
    let mut parts = Vec::new();
    for page in range.first..=range.last {
        let part = if let Some(file) = files.get(&page) {
            let bytes = read_limited(File::open(file).await?, budget).await?;
            budget -= bytes.len() as u64;
            if bytes.starts_with(b"\xff\xd8\xff") {
                let data = encode_base64(&bytes);
                ToolResultPart::Image(
                    Image::from_base64("image/jpeg", &data).expect("encoded PDF page"),
                )
            } else {
                ToolResultPart::Text(format!(
                    "PDF page {page} could not be rendered as an image."
                ))
            }
        } else {
            ToolResultPart::Text(format!(
                "PDF page {page} could not be rendered as an image."
            ))
        };
        parts.push(part);
    }
    let saved_directory = directory.keep();
    let mut output = ToolOutput::ok(format!(
        "PDF pages {}-{} in page order.",
        range.first, range.last
    ))
    .with_response(json!({
        "type":"parts",
        "file":{
            "filePath":path.to_string_lossy(),
            "originalSize":original_size,
            "count":parts.len(),
            "outputDir":saved_directory.to_string_lossy(),
        },
        "firstPage":range.first,
    }));
    output.parts = parts.into_boxed_slice();
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use noa_code_core::{Tool, ToolContext, ToolDisposition};

    fn fixture() -> String {
        let mut pdf = "%PDF-1.4\n".to_owned();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Contents 5 0 R >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] /Contents 5 0 R >>",
            "<< /Length 0 >>\nstream\nendstream",
        ];
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            pdf,
            "trailer\n<< /Root 1 0 R /Size 6 >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        pdf
    }

    #[tokio::test]
    async fn read_returns_a_short_pdf_as_a_document_and_sdk_payload() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let contents = fixture();
        let path = cwd.join("fixture.PDF");
        std::fs::write(&path, &contents).unwrap();
        let output = crate::Read::default()
            .run(json!({"file_path":"fixture.PDF"}), &ToolContext { cwd })
            .await;
        assert!(!output.is_error, "{}", output.content);
        let encoded = encode_base64(contents.as_bytes());
        assert_eq!(
            output.parts.as_ref(),
            &[ToolResultPart::Pdf(
                Pdf::from_base64("fixture.PDF".into(), &encoded).unwrap(),
            )]
        );
        let ToolDisposition::Completed(Some(response)) = output.disposition else {
            panic!("expected PDF tool response");
        };
        assert_eq!(
            response,
            json!({"type":"pdf","file":{
                "filePath":path,"base64":encoded,"originalSize":contents.len(),
            }})
        );
    }

    #[tokio::test]
    async fn a_file_mention_loads_the_pdf_as_a_direct_user_attachment() {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let contents = fixture();
        let path = cwd.join("fixture.pdf");
        std::fs::write(&path, &contents).unwrap();
        let (resolved, block) = crate::file_mentions::load(
            &cwd,
            Path::new("fixture.pdf"),
            &crate::PermissionRules::default(),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(resolved, path);
        let crate::file_mentions::Attachment::File(noa_code_core::Block::Pdf(pdf)) = block else {
            panic!("expected a PDF attachment");
        };
        assert_eq!(pdf.filename, "fixture.pdf");
        assert_eq!(pdf.base64(), encode_base64(contents.as_bytes()));
    }

    #[tokio::test]
    async fn rendered_pdf_parts_stay_in_page_order_and_identify_a_missing_page() {
        let directory = tempfile::tempdir().unwrap();
        let renderer = directory.path().join("renderer");
        crate::subprocess::write_executable(
            &renderer,
            br#"#!/bin/sh
IFS= read -r header
[ "$header" = "%PDF-1.4" ] && [ "$1 $2 $3 $4" = "-f 8 -l 10" ] || exit 1
printf '\377\330\377ten' > page-010.jpg
printf '\377\330\377eight' > page-008.jpg
"#,
        )
        .unwrap();
        let path = directory.path().join("fixture.pdf");
        let contents = fixture();
        std::fs::write(&path, &contents).unwrap();
        let result = render(
            &path,
            &mut File::open(&path).await.unwrap(),
            contents.len() as u64,
            PageRange::parse("8-11").unwrap(),
            Some(10),
            renderer.to_str().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            result.parts.as_ref(),
            &[
                ToolResultPart::Image(Image::from_base64("image/jpeg", "/9j/ZWlnaHQ=").unwrap()),
                ToolResultPart::Text("PDF page 9 could not be rendered as an image.".into()),
                ToolResultPart::Image(Image::from_base64("image/jpeg", "/9j/dGVu").unwrap()),
            ]
        );
        let ToolDisposition::Completed(Some(response)) = result.disposition else {
            panic!("expected PDF parts tool response");
        };
        assert_eq!(response["type"], "parts");
        assert_eq!(response["firstPage"], 8);
        assert_eq!(response["file"]["count"], 3);
        assert!(response.get("pages").is_none());
        let output_dir = Path::new(response["file"]["outputDir"].as_str().unwrap());
        assert!(output_dir.join("page-008.jpg").is_file());
        std::fs::remove_dir_all(output_dir).unwrap();
    }

    #[tokio::test]
    async fn missing_pdftoppm_reports_how_to_enable_page_reads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.pdf");
        std::fs::write(&path, fixture()).unwrap();
        let error = render(
            &path,
            &mut File::open(&path).await.unwrap(),
            0,
            PageRange::parse("1").unwrap(),
            Some(2),
            directory.path().join("absent-pdftoppm").to_str().unwrap(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("pdftoppm is not installed"));
    }
}
