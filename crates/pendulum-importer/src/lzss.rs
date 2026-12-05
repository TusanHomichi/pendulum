use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LzssError {
    #[error("unexpected end of LZSS stream at offset {offset}")]
    UnexpectedEof { offset: usize },
    #[error("back-reference offset {distance} exceeds current output length {output_len}")]
    InvalidBackReference { distance: usize, output_len: usize },
    #[error("decompressed output exceeded safety limit of {max_bytes} bytes")]
    OutputLimitExceeded { max_bytes: usize },
}

/// Decompresses a standard bit-flagged LZSS sliding-window block.
///
/// Each control byte supplies 8 flags (LSB first): `0` copies one literal byte,
/// `1` reads a 16-bit little-endian back-reference where the low 12 bits store
/// `distance - 1` (`1..=4096`) and the high 4 bits store `length - 3` (`3..=18`).
pub fn decompress_lzss(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, LzssError> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos < input.len() {
        let flags = input[pos];
        pos += 1;

        for bit in 0..8 {
            if pos >= input.len() {
                break;
            }
            if (flags & (1 << bit)) == 0 {
                if out.len() >= max_bytes {
                    return Err(LzssError::OutputLimitExceeded { max_bytes });
                }
                out.push(input[pos]);
                pos += 1;
            } else {
                if pos + 1 >= input.len() {
                    return Err(LzssError::UnexpectedEof { offset: pos });
                }
                let word = u16::from_le_bytes([input[pos], input[pos + 1]]);
                pos += 2;

                let distance = usize::from(word & 0x0FFF) + 1;
                let length = usize::from((word >> 12) & 0x000F) + 3;
                if distance > out.len() {
                    return Err(LzssError::InvalidBackReference {
                        distance,
                        output_len: out.len(),
                    });
                }
                if out.len() + length > max_bytes {
                    return Err(LzssError::OutputLimitExceeded { max_bytes });
                }
                for _ in 0..length {
                    let b = out[out.len() - distance];
                    out.push(b);
                }
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decompresses_literals_and_overlapping_back_references() {
        // Flag byte 0b0000_0100:
        // bit 0: literal 'A'
        // bit 1: literal 'B'
        // bit 2: back-ref distance=2 (low 12 bits = 1), length=6 (high 4 bits = 3) -> "ABABAB"
        let word = (3u16 << 12) | 1u16;
        let mut encoded = vec![0b0000_0100, b'A', b'B'];
        encoded.extend_from_slice(&word.to_le_bytes());

        let decoded = decompress_lzss(&encoded, 64).expect("valid stream");
        assert_eq!(decoded, b"ABABABAB");
    }
}
