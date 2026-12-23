use std::io::{self, Read};

use crate::prompt_options::append_prompt;
use crate::tui;

pub(crate) async fn read_prompt_input<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    let (output, response) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("stdin".into())
        .spawn(move || {
            let _ = output.send(read());
        })?;
    response.await.map_err(io::Error::other)
}

pub(crate) fn read_print_input(input: impl Read) -> io::Result<Option<String>> {
    const MAX_INPUT_BYTES: usize = 10 * 1024 * 1024;
    let mut bytes = Vec::new();
    match input
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
    {
        Err(error) => {
            eprintln!("noa-code: cannot read standard input: {error}");
            Ok(None)
        }
        Ok(size) if size > MAX_INPUT_BYTES => {
            Err(io::Error::other("standard input exceeds 10 MiB"))
        }
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
    }
}

pub(crate) fn startup_task(
    initial: &str,
    positional: Option<&str>,
    piped: Option<&str>,
) -> tui::Task {
    let mut prompt = initial.to_owned();
    let positional = positional.filter(|input| !input.trim().is_empty());
    if let Some(positional) = positional {
        append_prompt(&mut prompt, positional);
    }
    if let Some(piped) = piped.filter(|input| !input.trim().is_empty()) {
        if positional.is_some() {
            prompt.push('\n');
            prompt.push_str(piped);
        } else {
            append_prompt(&mut prompt, piped);
        }
    }
    tui::Task::new(prompt)
}
