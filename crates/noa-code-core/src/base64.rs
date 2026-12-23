use std::sync::Arc;

pub(crate) fn inline_base64(data: &str) -> Option<Arc<str>> {
    let payload = data.trim_end_matches('=');
    (!payload.is_empty()
        && data.len().is_multiple_of(4)
        && data.len() - payload.len() <= 2
        && payload
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/')))
    .then(|| Arc::from(data))
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or_default();
        let third = chunk.get(2).copied().unwrap_or_default();
        let symbols = [
            first >> 2,
            (first & 3) << 4 | second >> 4,
            (second & 15) << 2 | third >> 6,
            third & 63,
        ];
        for (index, symbol) in symbols.into_iter().enumerate() {
            encoded.push(if index <= chunk.len() {
                ALPHABET[usize::from(symbol)] as char
            } else {
                '='
            });
        }
    }
    encoded
}

pub fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let payload = data.trim_end_matches('=');
    let padding = data.len() - payload.len();
    if !data.len().is_multiple_of(4) || padding > 2 {
        return None;
    }
    let mut decoded = Vec::with_capacity(data.len() / 4 * 3 - padding);
    let mut bits = 0_u16;
    let mut count = 0;
    for symbol in payload.bytes() {
        let value = match symbol {
            b'A'..=b'Z' => symbol - b'A',
            b'a'..=b'z' => symbol - b'a' + 26,
            b'0'..=b'9' => symbol - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u16::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    (bits == 0).then_some(decoded)
}

#[cfg(test)]
mod tests;
