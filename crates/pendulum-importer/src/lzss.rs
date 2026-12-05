use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LzssError {
    #[error("unexpected end of LZSS stream at offset {offset}")]
    UnexpectedEof { offset: usize },
    #[error("back-reference distance {distance} is invalid for output length {output_len}")]
    InvalidBackReference { distance: usize, output_len: usize },
    #[error("decompressed output exceeded safety limit of {max_bytes} bytes")]
    OutputLimitExceeded { max_bytes: usize },
    #[error("LZSS main segment ended at offset {position}, expected {expected}")]
    MisalignedSegmentEnd { position: usize, expected: usize },
}

/// Decompressed LZSS payload along with the exact number of input bytes consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LzssOutput {
    pub data: Vec<u8>,
    pub bytes_consumed: usize,
}

/// Decompresses a two-mode segmented SNES LZSS block and reports consumed stream length.
///
/// Stream layout:
/// - Bytes `0..2`: `u16` little-endian byte length of the main flag/command body.
/// - Bytes `2..2+hdr`: groups of 8 LSB-first control bits (`0` = 1-byte literal,
///   `1` = 2-byte LE back-reference).
/// - Byte `2+hdr` and any trailing segments: mode/tail descriptor byte where bit 6
///   (`0x40`) selects 11-bit distance / 5-bit length (`length = raw + 3`, otherwise
///   12-bit distance / 4-bit length) and bits `0..6` specify the trailing command count
///   (`0` terminates the block; `1..=63` is followed by a 2-byte offset, one or more
///   8-bit control bytes, and that many commands).
pub fn decompress_lzss_with_stats(input: &[u8], max_bytes: usize) -> Result<LzssOutput, LzssError> {
    if input.len() < 3 {
        return Err(LzssError::UnexpectedEof {
            offset: input.len(),
        });
    }

    let hdr = usize::from(u16::from_le_bytes([input[0], input[1]]));
    let ctrl_end = 2 + hdr;
    if ctrl_end >= input.len() {
        return Err(LzssError::UnexpectedEof { offset: ctrl_end });
    }

    let mode_byte = input[ctrl_end];
    let wide_len = (mode_byte & 0x40) != 0;
    let (dist_mask, len_shift) = if wide_len {
        (0x07FFu16, 11u32)
    } else {
        (0x0FFFu16, 12u32)
    };

    let mut out = Vec::new();
    let mut pos = 2usize;

    while pos < ctrl_end {
        let ctrl = input[pos];
        pos += 1;
        for bit in 0..8 {
            decode_command(
                input,
                &mut pos,
                (ctrl & (1 << bit)) != 0,
                dist_mask,
                len_shift,
                &mut out,
                max_bytes,
            )?;
        }
    }

    if pos != ctrl_end {
        return Err(LzssError::MisalignedSegmentEnd {
            position: pos,
            expected: ctrl_end,
        });
    }

    loop {
        if pos >= input.len() {
            return Err(LzssError::UnexpectedEof { offset: pos });
        }
        let tail_byte = input[pos];
        pos += 1;
        let count = usize::from(tail_byte & 0x3F);
        if count == 0 {
            break;
        }
        if pos + 2 > input.len() {
            return Err(LzssError::UnexpectedEof { offset: pos });
        }
        // Skip 2-byte continuation offset, then process `count` commands across control bytes.
        pos += 2;
        let mut remaining = count;
        while remaining > 0 {
            if pos >= input.len() {
                return Err(LzssError::UnexpectedEof { offset: pos });
            }
            let ctrl = input[pos];
            pos += 1;
            let bits = remaining.min(8);
            for bit in 0..bits {
                decode_command(
                    input,
                    &mut pos,
                    (ctrl & (1 << bit)) != 0,
                    dist_mask,
                    len_shift,
                    &mut out,
                    max_bytes,
                )?;
            }
            remaining -= bits;
        }
    }

    Ok(LzssOutput {
        data: out,
        bytes_consumed: pos,
    })
}

/// Decompresses a two-mode segmented SNES LZSS block.
pub fn decompress_lzss(input: &[u8], max_bytes: usize) -> Result<Vec<u8>, LzssError> {
    decompress_lzss_with_stats(input, max_bytes).map(|out| out.data)
}

fn decode_command(
    input: &[u8],
    pos: &mut usize,
    is_backref: bool,
    dist_mask: u16,
    len_shift: u32,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(), LzssError> {
    if !is_backref {
        if *pos >= input.len() {
            return Err(LzssError::UnexpectedEof { offset: *pos });
        }
        if out.len() >= max_bytes {
            return Err(LzssError::OutputLimitExceeded { max_bytes });
        }
        out.push(input[*pos]);
        *pos += 1;
        return Ok(());
    }

    if *pos + 1 >= input.len() {
        return Err(LzssError::UnexpectedEof { offset: *pos });
    }
    let word = u16::from_le_bytes([input[*pos], input[*pos + 1]]);
    *pos += 2;

    let distance = usize::from(word & dist_mask);
    // Both 11-bit/5-bit and 12-bit/4-bit modes copy `encoded_length + 3` bytes
    // (65816 `MVN` copies `A + 1` bytes, with `A = encoded_length + 2`).
    let length = usize::from(word >> len_shift) + 3;
    if distance == 0 || distance > out.len() {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decompresses_wide_len_mode_with_overlapping_backref() {
        // Main body: 1 control byte + 2 literals ('A', 'B') + 6 back-refs (distance=2, length=3).
        // Wide-length mode (0x40): 11-bit distance (2), 5-bit length_minus_3 (0 -> len=3).
        let word = 2u16.to_le_bytes();
        // Control byte 0b1111_1100: bits 0,1 = literals; bits 2..7 = back-refs.
        let mut stream = Vec::new();
        let body_len: u16 = 1 + 2 + 6 * 2;
        stream.extend_from_slice(&body_len.to_le_bytes());
        stream.push(0b1111_1100);
        stream.push(b'A');
        stream.push(b'B');
        for _ in 0..6 {
            stream.extend_from_slice(&word);
        }
        stream.push(0x40);

        let decoded = decompress_lzss_with_stats(&stream, 64).expect("valid wide-len stream");
        assert_eq!(decoded.data, b"AB".repeat(10));
        assert_eq!(decoded.bytes_consumed, stream.len());
    }

    #[test]
    fn decompresses_12bit_mode_with_partial_tail_segment() {
        // Main body: 1 control byte + 2 literals ('X', 'Y') + 6 back-refs (dist=2, len=3 => 20 bytes).
        // 12-bit distance mode (tail terminator 0x00): 12-bit distance (2), 4-bit length_minus_3 (0 -> len=3).
        let main_word = 2u16.to_le_bytes();
        let mut stream = Vec::new();
        let body_len: u16 = 1 + 2 + 6 * 2;
        stream.extend_from_slice(&body_len.to_le_bytes());
        stream.push(0b1111_1100);
        stream.push(b'X');
        stream.push(b'Y');
        for _ in 0..6 {
            stream.extend_from_slice(&main_word);
        }

        // Tail segment: 3 commands (literal 'Z', backref dist=1 len=3 -> "ZZZ", literal '!').
        let tail_word = 1u16; // 4-bit length_minus_3 = 0 (len=3), 12-bit dist = 1
        stream.push(0x03); // 12-bit mode, 3 commands in tail
        let next_ptr = (stream.len() + 2 + 1 + 1 + 2 + 1) as u16;
        stream.extend_from_slice(&next_ptr.to_le_bytes());
        stream.push(0b0000_0010); // bit0=lit('Z'), bit1=backref, bit2=lit('!')
        stream.push(b'Z');
        stream.extend_from_slice(&tail_word.to_le_bytes());
        stream.push(b'!');
        stream.push(0x00); // terminator

        let decoded = decompress_lzss_with_stats(&stream, 64).expect("valid tail stream");
        let mut expected = b"XY".repeat(10);
        expected.extend_from_slice(b"ZZZZ!");
        assert_eq!(decoded.data, expected);
        assert_eq!(decoded.bytes_consumed, stream.len());
    }

    #[test]
    fn decompresses_trailer_segment_with_more_than_eight_commands() {
        let mut stream = Vec::new();
        // Main body: 1 control byte (all 8 literals) + "ABCDEFGH".
        stream.extend_from_slice(&9u16.to_le_bytes());
        stream.push(0x00);
        stream.extend_from_slice(b"ABCDEFGH");

        // Trailer segment: 10 commands across 2 control bytes in 12-bit mode.
        stream.push(10);
        let next_ptr = (stream.len() + 2 + 1 + 9 + 1 + 3) as u16;
        stream.extend_from_slice(&next_ptr.to_le_bytes());
        // Control byte 1 (8 commands): backref(dist=4, len=3 -> "EFG"), then 7 literals "!123456".
        stream.push(0b0000_0001);
        stream.extend_from_slice(&4u16.to_le_bytes());
        stream.extend_from_slice(b"!123456");
        // Control byte 2 (2 commands): literal '?', backref(dist=2, len=4 -> "6?6?").
        stream.push(0b0000_0010);
        stream.push(b'?');
        let ref_word = (1u16 << 12) | 2u16;
        stream.extend_from_slice(&ref_word.to_le_bytes());
        stream.push(0x00); // terminator

        let decoded = decompress_lzss_with_stats(&stream, 64).expect("valid >8 tail stream");
        assert_eq!(decoded.data, b"ABCDEFGHEFG!123456?6?6?");
        assert_eq!(decoded.bytes_consumed, stream.len());
    }

    #[test]
    fn rejects_invalid_distances_limits_and_misaligned_headers() {
        // Zero distance back-reference.
        let mut zero_dist = Vec::new();
        zero_dist.extend_from_slice(&3u16.to_le_bytes());
        zero_dist.push(0x01);
        zero_dist.extend_from_slice(&0u16.to_le_bytes());
        zero_dist.push(0x00);
        assert!(matches!(
            decompress_lzss(&zero_dist, 64),
            Err(LzssError::InvalidBackReference {
                distance: 0,
                output_len: 0
            })
        ));

        // Distance > output_len.
        let mut too_far = Vec::new();
        too_far.extend_from_slice(&3u16.to_le_bytes());
        too_far.push(0x01);
        too_far.extend_from_slice(&5u16.to_le_bytes());
        too_far.push(0x00);
        assert!(matches!(
            decompress_lzss(&too_far, 64),
            Err(LzssError::InvalidBackReference {
                distance: 5,
                output_len: 0
            })
        ));

        // Truncated stream.
        assert!(matches!(
            decompress_lzss(&[0x10, 0x00, 0x00], 64),
            Err(LzssError::UnexpectedEof { .. })
        ));

        // Misaligned ctrl_end (header points inside the 8-command block).
        let misaligned = [
            0x02, 0x00, 0x00, 0x41, 0x00, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
        ];
        assert!(matches!(
            decompress_lzss(&misaligned, 64),
            Err(LzssError::MisalignedSegmentEnd { .. })
        ));

        // Output limit exceeded.
        let mut over_limit = Vec::new();
        over_limit.extend_from_slice(&9u16.to_le_bytes());
        over_limit.push(0x00);
        over_limit.extend_from_slice(b"ABCDEFGH");
        over_limit.push(0x00);
        assert!(matches!(
            decompress_lzss(&over_limit, 4),
            Err(LzssError::OutputLimitExceeded { max_bytes: 4 })
        ));
    }
}
