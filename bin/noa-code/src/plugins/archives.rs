use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use noa_code_tools::{TempDir, tempdir};
use tokio::io::AsyncWriteExt;
use zip::{CompressionMethod, ZipArchive};

use super::hosted;

const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 16_384;
const ZIP_TOO_LARGE: &str = "Plugin ZIP exceeds 128 MiB";
const SOURCE_ZIP: &str = "source.zip";

#[derive(Debug)]
pub(crate) struct Archive {
    staging: TempDir,
    root: PathBuf,
}

impl Archive {
    pub(crate) fn path(&self) -> &Path {
        &self.root
    }

    pub(crate) fn zip_path(&self) -> PathBuf {
        self.staging.path().join(SOURCE_ZIP)
    }
}

pub(crate) async fn fetch(url: &str) -> Result<Archive, String> {
    let url = hosted::endpoint(url, "plugin ZIP")?;
    let staging = private_staging().map_err(|error| format!("Cannot stage plugin ZIP: {error}"))?;
    let path = staging.path().join(SOURCE_ZIP);
    tokio::time::timeout(Duration::from_secs(30), download(url, &path))
        .await
        .map_err(|_| "Plugin ZIP download timed out")??;
    tokio::task::spawn_blocking(move || {
        expand(staging).map_err(|error| format!("Cannot unpack plugin ZIP: {error}"))
    })
    .await
    .map_err(|error| format!("Cannot finish unpacking plugin ZIP: {error}"))?
}

async fn download(url: reqwest::Url, path: &Path) -> Result<(), String> {
    let mut response = hosted::download_response(url, Default::default(), "plugin ZIP").await?;
    let mut remaining = MAX_ARCHIVE_BYTES;
    if response
        .content_length()
        .is_some_and(|size| size > remaining)
    {
        return Err(ZIP_TOO_LARGE.into());
    }
    let write_error = |error| format!("Cannot write the plugin ZIP download: {error}");
    let mut output = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .await
        .map_err(write_error)?;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Cannot read the plugin ZIP response")?
    {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .ok_or(ZIP_TOO_LARGE)?;
        output.write_all(&chunk).await.map_err(write_error)?;
    }
    output.flush().await.map_err(write_error)
}

pub(crate) fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        && !path.is_dir()
}

pub(crate) fn unpack(path: &Path) -> io::Result<Archive> {
    let staging = private_staging()?;
    copy_archive(path, &staging.path().join(SOURCE_ZIP))?;
    expand(staging)
}

fn private_staging() -> io::Result<TempDir> {
    let staging = tempdir()?;
    fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
    Ok(staging)
}

pub(crate) fn copy_archive(source: &Path, destination: &Path) -> io::Result<()> {
    let metadata = fs::metadata(source)?;
    if !metadata.is_file() || metadata.len() > MAX_ARCHIVE_BYTES {
        return Err(io::Error::other(
            "Plugin ZIP must be a regular file of at most 128 MiB",
        ));
    }
    let mut file = File::open(source)?.take(MAX_ARCHIVE_BYTES + 1);
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)?;
    if io::copy(&mut file, &mut output)? > MAX_ARCHIVE_BYTES {
        return Err(io::Error::other(ZIP_TOO_LARGE));
    }
    Ok(())
}

fn expand(staging: TempDir) -> io::Result<Archive> {
    let file = BufReader::new(File::open(staging.path().join(SOURCE_ZIP))?);
    let mut archive = ZipArchive::new(file)?;
    if archive.len() > MAX_ENTRIES {
        return Err(io::Error::other("Plugin ZIP contains too many entries"));
    }
    archive.validate_header_consistency()?;
    let root = staging.path().join("plugin");
    fs::create_dir(&root)?;
    let mut remaining = MAX_EXPANDED_BYTES;
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index)?;
        let name = entry
            .enclosed_name()
            .filter(|name| {
                name.components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
            })
            .ok_or_else(|| io::Error::other("Plugin ZIP contains an invalid entry path"))?;
        if entry.is_symlink() {
            return Err(io::Error::other("Plugin ZIP contains a symbolic link"));
        }
        let target = root.join(name);
        if entry.is_dir() {
            fs::create_dir_all(target)?;
            continue;
        }
        if !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(io::Error::other(
                "Plugin ZIP uses an unsupported compression method",
            ));
        }
        let size = entry.size();
        if size > remaining {
            return Err(io::Error::other("Plugin ZIP expands beyond 512 MiB"));
        }
        let mode = 0o600 | (entry.unix_mode().unwrap_or_default() & 0o100);
        fs::create_dir_all(target.parent().expect("archive destination has a parent"))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(target)?;
        let mut file = archive.by_index(index)?.take(size + 1);
        if io::copy(&mut file, &mut output)? != size {
            return Err(io::Error::other(
                "Plugin ZIP entry size does not match its header",
            ));
        }
        remaining -= size;
    }
    Ok(Archive { staging, root })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn plugin_zip_rejects_symbolic_links() {
        let fixture = tempdir().unwrap();
        let path = fixture.path().join("plugin.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        zip.start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"{}").unwrap();
        zip.add_symlink("alias.json", "plugin.json", SimpleFileOptions::default())
            .unwrap();
        zip.finish().unwrap();
        assert_eq!(
            unpack(&path).unwrap_err().to_string(),
            "Plugin ZIP contains a symbolic link"
        );
    }
}
