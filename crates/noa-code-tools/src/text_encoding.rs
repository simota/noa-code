use std::borrow::Cow;
use std::io::{self, BufWriter, Read, Write};

use tokio::io::{AsyncRead, AsyncReadExt};

const PROBE_BYTES: usize = 8 * 1024;
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";
const UTF16_LE_BOM: &[u8] = b"\xff\xfe";
const INVALID_UTF8: &str = "File is not valid UTF-8";
const INVALID_UTF16: &str = "File is not valid UTF-16 little-endian text";
const ODD_UTF16: &str =
    "File starts with a UTF-16LE byte-order mark but has an odd number of bytes";

#[derive(Clone, Copy, Default)]
pub(crate) enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
}

impl Encoding {
    pub(crate) fn decode(mut bytes: Vec<u8>) -> io::Result<(String, Self)> {
        let encoding = Self::detect(&bytes)?;
        let text = if matches!(encoding, Self::Utf16Le) {
            let (units, tail) = bytes[UTF16_LE_BOM.len()..].as_chunks::<2>();
            if !tail.is_empty() {
                return Err(invalid_encoding(ODD_UTF16));
            }
            decode_utf16(units)?
        } else {
            bytes.drain(..encoding.bom().len());
            String::from_utf8(bytes).map_err(|_| invalid_encoding(INVALID_UTF8))?
        };
        Ok((text, encoding))
    }

    pub(crate) fn validate(mut reader: impl Read) -> io::Result<(Self, bool)> {
        let mut chunk = Vec::with_capacity(PROBE_BYTES + 4);
        (&mut reader)
            .take(PROBE_BYTES as u64)
            .read_to_end(&mut chunk)?;
        let encoding = Self::detect(&chunk)?;
        chunk.drain(..encoding.bom().len());
        let mut line_endings = LineEndings::default();
        loop {
            let valid = encoding.valid_prefix(&chunk)?;
            line_endings.observe_encoded(encoding, &chunk[..valid]);
            chunk.drain(..valid);
            if (&mut reader)
                .take(PROBE_BYTES as u64)
                .read_to_end(&mut chunk)?
                == 0
            {
                encoding.check_end(&chunk)?;
                return Ok((encoding, line_endings.is_crlf()));
            }
        }
    }

    pub(crate) async fn decode_chunks(
        reader: impl AsyncRead + Unpin,
        mut visit: impl FnMut(&str),
    ) -> io::Result<()> {
        Self::decode_chunks_while(reader, |chunk| {
            visit(chunk);
            true
        })
        .await
    }

    pub(crate) async fn decode_chunks_while(
        mut reader: impl AsyncRead + Unpin,
        mut visit: impl FnMut(&str) -> bool,
    ) -> io::Result<()> {
        let mut chunk = Vec::with_capacity(PROBE_BYTES + 4);
        (&mut reader)
            .take(PROBE_BYTES as u64)
            .read_to_end(&mut chunk)
            .await?;
        let encoding = Self::detect(&chunk)?;
        chunk.drain(..encoding.bom().len());
        loop {
            let valid = encoding.valid_prefix(&chunk)?;
            let prefix = &chunk[..valid];
            let keep_reading = if matches!(encoding, Self::Utf16Le) {
                visit(&decode_utf16(prefix.as_chunks::<2>().0)?)
            } else {
                visit(std::str::from_utf8(prefix).expect("validated UTF-8 prefix"))
            };
            if !keep_reading {
                return Ok(());
            }
            chunk.drain(..valid);
            if (&mut reader)
                .take(PROBE_BYTES as u64)
                .read_to_end(&mut chunk)
                .await?
                == 0
            {
                return encoding.check_end(&chunk);
            }
        }
    }

    pub(crate) fn sample_crlf(bytes: &[u8], truncated: bool) -> io::Result<Option<bool>> {
        let encoding = Self::detect(bytes)?;
        let text = &bytes[encoding.bom().len()..];
        let valid = encoding.valid_prefix(text)?;
        if !truncated && valid != text.len() {
            return Ok(None);
        }
        let mut line_endings = LineEndings::default();
        line_endings.observe_encoded(encoding, &text[..valid]);
        Ok((line_endings.saw_crlf || line_endings.saw_bare_lf).then(|| line_endings.is_crlf()))
    }

    pub(crate) fn write(self, mut file: impl Write, text: &str) -> io::Result<()> {
        file.write_all(self.bom())?;
        if matches!(self, Self::Utf16Le) {
            let mut file = BufWriter::new(file);
            for unit in text.encode_utf16() {
                file.write_all(&unit.to_le_bytes())?;
            }
            file.flush()
        } else {
            file.write_all(text.as_bytes())
        }
    }

    fn detect(bytes: &[u8]) -> io::Result<Self> {
        if bytes.starts_with(UTF16_LE_BOM) {
            return Ok(Self::Utf16Le);
        }
        if bytes.starts_with(b"\xfe\xff") {
            return Err(invalid_encoding("File is UTF-16 big-endian"));
        }
        if bytes[..bytes.len().min(PROBE_BYTES)].contains(&0) {
            return Err(invalid_encoding("File has NUL bytes in its first 8 KB"));
        }
        Ok(if bytes.starts_with(UTF8_BOM) {
            Self::Utf8Bom
        } else {
            Self::Utf8
        })
    }

    fn bom(self) -> &'static [u8] {
        match self {
            Self::Utf8 => b"",
            Self::Utf8Bom => UTF8_BOM,
            Self::Utf16Le => UTF16_LE_BOM,
        }
    }

    fn valid_prefix(self, bytes: &[u8]) -> io::Result<usize> {
        if matches!(self, Self::Utf16Le) {
            let (units, _) = bytes.as_chunks::<2>();
            let trailing_high_surrogate = units
                .last()
                .is_some_and(|unit| (0xd800..=0xdbff).contains(&u16::from_le_bytes(*unit)));
            let complete = &units[..units.len() - usize::from(trailing_high_surrogate)];
            for character in char::decode_utf16(utf16_units(complete)) {
                character.map_err(|_| invalid_encoding(INVALID_UTF16))?;
            }
            Ok(complete.len() * 2)
        } else {
            match std::str::from_utf8(bytes) {
                Ok(_) => Ok(bytes.len()),
                Err(error) if error.error_len().is_none() => Ok(error.valid_up_to()),
                Err(_) => Err(invalid_encoding(INVALID_UTF8)),
            }
        }
    }

    fn check_end(self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        Err(invalid_encoding(match self {
            Self::Utf16Le if !bytes.len().is_multiple_of(2) => ODD_UTF16,
            Self::Utf16Le => INVALID_UTF16,
            _ => INVALID_UTF8,
        }))
    }
}

fn utf16_units(pairs: &[[u8; 2]]) -> impl Iterator<Item = u16> {
    pairs.iter().copied().map(u16::from_le_bytes)
}

fn decode_utf16(units: &[[u8; 2]]) -> io::Result<String> {
    char::decode_utf16(utf16_units(units))
        .map(|character| character.map_err(|_| invalid_encoding(INVALID_UTF16)))
        .collect()
}

#[derive(Default)]
struct LineEndings {
    previous_cr: bool,
    saw_crlf: bool,
    saw_bare_lf: bool,
}

impl LineEndings {
    fn observe_encoded(&mut self, encoding: Encoding, bytes: &[u8]) {
        if matches!(encoding, Encoding::Utf16Le) {
            self.observe(utf16_units(bytes.as_chunks::<2>().0));
        } else {
            self.observe(bytes.iter().copied().map(u16::from));
        }
    }

    fn observe(&mut self, units: impl Iterator<Item = u16>) {
        if self.saw_bare_lf {
            return;
        }
        for unit in units {
            if unit == u16::from(b'\n') {
                if !self.previous_cr {
                    self.saw_bare_lf = true;
                    break;
                }
                self.saw_crlf = true;
            }
            self.previous_cr = unit == u16::from(b'\r');
        }
    }

    fn is_crlf(&self) -> bool {
        self.saw_crlf && !self.saw_bare_lf
    }
}

pub(crate) fn uses_crlf(text: &str) -> bool {
    let mut line_endings = LineEndings::default();
    line_endings.observe(text.bytes().map(u16::from));
    line_endings.is_crlf()
}

pub(crate) fn with_crlf(text: &str) -> Cow<'_, str> {
    let mut bare_lf = text
        .match_indices('\n')
        .map(|(at, _)| at)
        .filter(|&at| at == 0 || text.as_bytes()[at - 1] != b'\r');
    let Some(first) = bare_lf.next() else {
        return Cow::Borrowed(text);
    };
    let mut converted = String::with_capacity(text.len() + 1);
    let mut start = 0;
    for at in std::iter::once(first).chain(bare_lf) {
        converted.push_str(&text[start..at]);
        converted.push('\r');
        start = at;
    }
    converted.push_str(&text[start..]);
    Cow::Owned(converted)
}

fn invalid_encoding(message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{message}. Use a shell command that preserves the original encoding, or ask before converting the file to UTF-8."
        ),
    )
}
