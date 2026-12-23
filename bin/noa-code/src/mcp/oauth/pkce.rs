use std::io::{self, Read};

fn base64_url(bytes: &[u8]) -> String {
    noa_code_core::encode_base64(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

pub(super) fn random() -> io::Result<String> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(base64_url(&bytes))
}

pub(super) async fn challenge_for(verifier: &str) -> Result<String, String> {
    let digest = noa_code_tools::mcp::sha256(verifier.as_bytes())
        .await
        .map_err(|_| "Cannot compute the MCP OAuth PKCE hash")?;
    let digest: Vec<u8> = (0..64)
        .step_by(2)
        .map(|index| {
            digest
                .get(index..index + 2)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or("Invalid PKCE hash")
        })
        .collect::<Result<_, _>>()?;
    Ok(base64_url(&digest))
}
