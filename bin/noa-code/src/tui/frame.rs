use crossterm::queue;
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use std::io::{self, Write};

pub(super) fn begin() -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    queue!(frame, BeginSynchronizedUpdate)?;
    Ok(frame)
}

pub(super) fn present(mut frame: Vec<u8>, mut out: impl Write) -> io::Result<()> {
    queue!(frame, EndSynchronizedUpdate)?;
    out.write_all(&frame)?;
    out.flush()
}

pub(super) fn next_row(out: &mut impl Write) -> io::Result<()> {
    write!(out, "{}\r\n", Clear(ClearType::UntilNewLine))
}

#[test]
fn synchronized_frame_contains_the_entire_multiline_update() {
    let mut frame = begin().unwrap();
    write!(frame, "first").unwrap();
    next_row(&mut frame).unwrap();
    write!(frame, "second").unwrap();
    let mut output = Vec::new();
    present(frame, &mut output).unwrap();
    assert_eq!(output, b"\x1b[?2026hfirst\x1b[K\r\nsecond\x1b[?2026l");
}
