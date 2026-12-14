//! Literal-only compressed streams for synthetic importer tests.

pub(crate) fn wrap_lzss_literals(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut body = Vec::new();
    for chunk in payload.chunks(8) {
        body.push(0x00);
        body.extend_from_slice(chunk);
        if chunk.len() < 8 {
            body.resize(body.len() + (8 - chunk.len()), 0x00);
        }
    }
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out.push(0x00);
    out
}
