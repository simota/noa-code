use super::*;

pub(super) const MAX_CHUNK: usize = 1024 * 1024;
const MORE_CHUNKS: u32 = 1 << 31;

pub(super) fn read_frame(input: &mut impl Read) -> io::Result<Option<Value>> {
    let mut header = [0; 4];
    if input.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut header[1..])?;
    let mut bytes = Vec::new();
    loop {
        let (chunk, more) = append_chunk(&mut bytes, u32::from_be_bytes(header))?;
        input.read_exact(chunk)?;
        if !more {
            return decoded_frame(&bytes).map(Some);
        }
        input.read_exact(&mut header)?;
    }
}

pub(super) fn write_frame(output: &mut impl Write, value: &Value) -> io::Result<()> {
    let bytes = encoded_frame(value)?;
    for (header, chunk) in frame_chunks(&bytes) {
        output.write_all(&header)?;
        output.write_all(chunk)?;
    }
    Ok(())
}

pub(super) async fn read_async_frame(
    input: &mut (impl AsyncRead + Unpin),
) -> Result<Value, ModelError> {
    let mut bytes = Vec::new();
    loop {
        let header = input.read_u32().await.map_err(transport)?;
        let (chunk, more) = append_chunk(&mut bytes, header).map_err(protocol)?;
        input.read_exact(chunk).await.map_err(transport)?;
        if !more {
            return decoded_frame(&bytes).map_err(protocol);
        }
    }
}

pub(super) async fn write_async_frame(
    output: &mut (impl AsyncWrite + Unpin),
    value: &Value,
) -> Result<(), ModelError> {
    let bytes = encoded_frame(value).map_err(protocol)?;
    for (header, chunk) in frame_chunks(&bytes) {
        output.write_all(&header).await.map_err(transport)?;
        output.write_all(chunk).await.map_err(transport)?;
    }
    Ok(())
}

fn encoded_frame(value: &Value) -> io::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| invalid_frame())
}

fn frame_chunks(bytes: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let chunks = bytes.chunks(MAX_CHUNK);
    let count = chunks.len();
    chunks.enumerate().map(move |(index, chunk)| {
        let more = if index + 1 < count { MORE_CHUNKS } else { 0 };
        let header = more | chunk.len() as u32;
        (header.to_be_bytes(), chunk)
    })
}

fn append_chunk(bytes: &mut Vec<u8>, header: u32) -> io::Result<(&mut [u8], bool)> {
    let size = (header & !MORE_CHUNKS) as usize;
    if !(1..=MAX_CHUNK).contains(&size) {
        return Err(invalid_frame());
    }
    let offset = bytes.len();
    bytes.try_reserve(size).map_err(io::Error::other)?;
    bytes.resize(offset + size, 0);
    Ok((&mut bytes[offset..], header & MORE_CHUNKS != 0))
}

fn decoded_frame(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid_frame())
}

pub(super) fn optional_u64(value: &Value) -> io::Result<Option<u64>> {
    match value {
        Value::Null => Ok(None),
        value => value.as_u64().map(Some).ok_or_else(invalid_frame),
    }
}

pub(super) fn optional_u32(value: &Value) -> io::Result<Option<u32>> {
    optional_u64(value)?
        .map(|value| u32::try_from(value).map_err(|_| invalid_frame()))
        .transpose()
}

pub(super) fn array(value: Value) -> io::Result<Vec<Value>> {
    match value {
        Value::Array(values) => Ok(values),
        _ => Err(invalid_frame()),
    }
}

pub(super) fn take(value: &mut Value, field: &str) -> Value {
    value.get_mut(field).map(Value::take).unwrap_or_default()
}

pub(super) fn string(value: Value) -> io::Result<String> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(invalid_frame()),
    }
}

pub(super) fn boolean(value: &Value) -> io::Result<bool> {
    value.as_bool().ok_or_else(invalid_frame)
}

pub(super) fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid model worker frame")
}

pub(super) fn protocol(error: io::Error) -> ModelError {
    ModelError::Protocol(error.to_string())
}

pub(super) fn transport(error: io::Error) -> ModelError {
    ModelError::Transport(format!("Model worker IPC: {error}"))
}
