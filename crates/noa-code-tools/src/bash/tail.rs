use std::collections::VecDeque;
use std::io::{self};

use tokio::io::{AsyncRead, AsyncReadExt};

use super::BASH_MAX_OUTPUT_CHARS;
use crate::hooks;

pub(crate) async fn stream_tail(
    reader: impl AsyncRead + Unpin,
    tail: &mut VecDeque<u8>,
) -> io::Result<()> {
    read_stream_tail(reader, tail, None, BASH_MAX_OUTPUT_CHARS).await
}

pub(crate) async fn read_stream_tail(
    mut reader: impl AsyncRead + Unpin,
    tail: &mut VecDeque<u8>,
    output: Option<&hooks::ShellOutput>,
    max_output_chars: usize,
) -> std::io::Result<()> {
    let capacity = 4usize.saturating_mul(max_output_chars);
    let mut chunk = [0; 8192];
    let mut pending = Vec::new();
    loop {
        let len = reader.read(&mut chunk).await?;
        if len == 0 {
            if let Some(output) = output
                && !pending.is_empty()
            {
                (output.write)(&String::from_utf8_lossy(&pending))?;
            }
            break;
        }
        if let Some(output) = output {
            pending.extend_from_slice(&chunk[..len]);
            let mut rest = pending.as_slice();
            while !rest.is_empty() {
                match std::str::from_utf8(rest) {
                    Ok(text) => {
                        (output.write)(text)?;
                        rest = &[];
                    }
                    Err(error) => {
                        let (valid, invalid) = rest.split_at(error.valid_up_to());
                        if !valid.is_empty() {
                            (output.write)(
                                std::str::from_utf8(valid).expect("valid UTF-8 prefix"),
                            )?;
                        }
                        let Some(invalid_len) = error.error_len() else {
                            rest = invalid;
                            break;
                        };
                        (output.write)("�")?;
                        rest = &invalid[invalid_len..];
                    }
                }
            }
            let written = pending.len() - rest.len();
            pending.drain(..written);
        }
        tail.extend(&chunk[..len]);
        let excess = tail.len().saturating_sub(capacity);
        tail.drain(..excess);
    }
    Ok(())
}

pub(crate) fn keep_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(total - max_chars).collect();
    format!("[{} earlier characters omitted]\n{tail}", total - max_chars)
}
