use std::fs;
use std::io::Cursor;
use std::path::Path;

use pendulum_schema::Rgba8;

use crate::{TileSheet, TileSheetData};

/// Decodes an indexed-color (`PLTE` + `tRNS`) or direct RGBA PNG file into a [`TileSheet`].
pub fn decode_tile_sheet_png(path: &Path, bpp: u8) -> Result<TileSheet, String> {
    let bytes = fs::read(path).map_err(|err| format!("read {}: {err}", path.display()))?;

    let mut id_decoder = png::Decoder::new(Cursor::new(&bytes));
    id_decoder.set_transformations(png::Transformations::IDENTITY);
    let mut id_reader = id_decoder
        .read_info()
        .map_err(|err| format!("read PNG header {}: {err}", path.display()))?;

    let (width, height, bit_depth, color_type, fallback_palette) = {
        let info = id_reader.info();
        let palette = if info.color_type == png::ColorType::Indexed {
            decode_plte_trns(info.palette.as_deref(), info.trns.as_deref())
        } else {
            Vec::new()
        };
        (
            info.width,
            info.height,
            info.bit_depth,
            info.color_type,
            palette,
        )
    };

    if color_type == png::ColorType::Indexed {
        let buf_len = id_reader
            .output_buffer_size()
            .ok_or_else(|| format!("{}: unknown PNG output buffer size", path.display()))?;
        let mut raw = vec![0u8; buf_len];
        let frame_info = id_reader
            .next_frame(&mut raw)
            .map_err(|err| format!("decode PNG pixels {}: {err}", path.display()))?;
        let indices =
            unpack_indexed_pixels(&raw[..frame_info.buffer_size()], width, height, bit_depth)?;
        return Ok(TileSheet {
            width,
            height,
            data: TileSheetData::Indexed {
                indices,
                bpp,
                fallback_palette,
            },
        });
    }

    let mut rgba_decoder = png::Decoder::new(Cursor::new(&bytes));
    rgba_decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = rgba_decoder
        .read_info()
        .map_err(|err| format!("read PNG header {}: {err}", path.display()))?;
    let buf_len = reader
        .output_buffer_size()
        .ok_or_else(|| format!("{}: unknown PNG output buffer size", path.display()))?;
    let mut raw = vec![0u8; buf_len];
    let frame_info = reader
        .next_frame(&mut raw)
        .map_err(|err| format!("decode PNG pixels {}: {err}", path.display()))?;
    let frame_bytes = &raw[..frame_info.buffer_size()];
    let pixel_count = (frame_info.width as usize).saturating_mul(frame_info.height as usize);
    let pixels = match frame_info.color_type {
        png::ColorType::Rgba => frame_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[1],
                b: c[2],
                a: c[3],
            })
            .collect(),
        png::ColorType::Rgb => frame_bytes
            .as_chunks::<3>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[1],
                b: c[2],
                a: 255,
            })
            .collect(),
        png::ColorType::GrayscaleAlpha => frame_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .take(pixel_count)
            .map(|c| Rgba8 {
                r: c[0],
                g: c[0],
                b: c[0],
                a: c[1],
            })
            .collect(),
        png::ColorType::Grayscale => frame_bytes
            .iter()
            .take(pixel_count)
            .map(|&v| Rgba8 {
                r: v,
                g: v,
                b: v,
                a: 255,
            })
            .collect(),
        other => {
            return Err(format!(
                "{}: unsupported PNG color type {:?}",
                path.display(),
                other
            ));
        }
    };

    Ok(TileSheet {
        width: frame_info.width,
        height: frame_info.height,
        data: TileSheetData::Rgba(pixels),
    })
}

fn decode_plte_trns(plte: Option<&[u8]>, trns: Option<&[u8]>) -> Vec<Rgba8> {
    let Some(plte) = plte else {
        return Vec::new();
    };
    plte.as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .map(|(idx, rgb)| {
            let default_alpha = if idx == 0 { 0 } else { 255 };
            let alpha = trns
                .and_then(|t| t.get(idx))
                .copied()
                .unwrap_or(default_alpha);
            Rgba8 {
                r: rgb[0],
                g: rgb[1],
                b: rgb[2],
                a: alpha,
            }
        })
        .collect()
}

fn unpack_indexed_pixels(
    raw: &[u8],
    width: u32,
    height: u32,
    bit_depth: png::BitDepth,
) -> Result<Vec<u8>, String> {
    let w = usize::try_from(width).map_err(|_| "PNG width overflow".to_string())?;
    let h = usize::try_from(height).map_err(|_| "PNG height overflow".to_string())?;
    let expected = w
        .checked_mul(h)
        .ok_or_else(|| "PNG pixel count overflow".to_string())?;

    match bit_depth {
        png::BitDepth::Eight => {
            if raw.len() < expected {
                return Err(format!(
                    "PNG pixel buffer too short: {} < {expected}",
                    raw.len()
                ));
            }
            Ok(raw[..expected].to_vec())
        }
        png::BitDepth::Four | png::BitDepth::Two | png::BitDepth::One => {
            let bits_per_pixel = match bit_depth {
                png::BitDepth::Four => 4usize,
                png::BitDepth::Two => 2usize,
                png::BitDepth::One => 1usize,
                _ => unreachable!(),
            };
            let mask = (1u8 << bits_per_pixel) - 1;
            let row_bytes = (w * bits_per_pixel).div_ceil(8);
            if raw.len() < row_bytes * h {
                return Err(format!(
                    "packed indexed PNG buffer too short: {} < {}",
                    raw.len(),
                    row_bytes * h
                ));
            }
            let mut out = Vec::with_capacity(expected);
            for row in raw.chunks_exact(row_bytes).take(h) {
                for x in 0..w {
                    let bit_offset = x * bits_per_pixel;
                    let byte = row[bit_offset / 8];
                    let shift = 8 - bits_per_pixel - (bit_offset % 8);
                    out.push((byte >> shift) & mask);
                }
            }
            Ok(out)
        }
        other => Err(format!("unsupported indexed PNG bit depth: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_temp_path(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("pendulum-{tag}-{}-{nanos}.png", std::process::id()))
    }

    #[test]
    fn decodes_indexed_8bit_png_with_palette_and_transparency() {
        let path = unique_temp_path("indexed-8bit");

        let indices = vec![0, 1, 2, 1, 0, 2, 1, 0];
        let palette_rgb = [0u8, 0, 0, 250, 80, 40, 20, 180, 220];
        let trns = [0u8, 255, 160];

        {
            let file = File::create(&path).expect("create temp png");
            let mut encoder = png::Encoder::new(file, 4, 2);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_palette(&palette_rgb);
            encoder.set_trns(&trns);
            let mut writer = encoder.write_header().expect("write png header");
            writer.write_image_data(&indices).expect("write png pixels");
        }

        let decoded = decode_tile_sheet_png(&path, 4).expect("decode indexed png");
        let _ = fs::remove_file(&path);

        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 2);
        match decoded.data {
            TileSheetData::Indexed {
                bpp,
                indices: decoded_indices,
                fallback_palette,
            } => {
                assert_eq!(bpp, 4);
                assert_eq!(decoded_indices, indices);
                assert_eq!(
                    fallback_palette,
                    vec![
                        Rgba8 {
                            r: 0,
                            g: 0,
                            b: 0,
                            a: 0
                        },
                        Rgba8 {
                            r: 250,
                            g: 80,
                            b: 40,
                            a: 255
                        },
                        Rgba8 {
                            r: 20,
                            g: 180,
                            b: 220,
                            a: 160
                        },
                    ]
                );
            }
            other => panic!("expected indexed sheet, got {other:?}"),
        }
    }

    #[test]
    fn decodes_sub_byte_indexed_pngs() {
        let path = unique_temp_path("indexed-4bit");
        let palette_rgb = [0u8, 0, 0, 10, 20, 30, 40, 50, 60, 70, 80, 90];
        // 4 pixels wide, 2 rows tall, 4-bit packed: [0, 1, 2, 3] and [3, 2, 1, 0].
        let packed = [0x01u8, 0x23, 0x32, 0x10];

        {
            let file = File::create(&path).expect("create temp png");
            let mut encoder = png::Encoder::new(file, 4, 2);
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::Four);
            encoder.set_palette(&palette_rgb);
            let mut writer = encoder.write_header().expect("write png header");
            writer.write_image_data(&packed).expect("write png pixels");
        }

        let decoded = decode_tile_sheet_png(&path, 4).expect("decode 4-bit indexed png");
        let _ = fs::remove_file(&path);
        match decoded.data {
            TileSheetData::Indexed { indices, .. } => {
                assert_eq!(indices, vec![0, 1, 2, 3, 3, 2, 1, 0]);
            }
            other => panic!("expected indexed sheet, got {other:?}"),
        }
    }

    #[test]
    fn decodes_rgba_png_as_direct_rgba_tile_sheet() {
        let path = unique_temp_path("rgba");

        let rgba_bytes = vec![
            10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 0, 100, 110, 120, 255, 130, 140, 150,
            255, 160, 170, 180, 255, 190, 200, 210, 255, 220, 230, 240, 255,
        ];
        {
            let file = File::create(&path).expect("create temp png");
            let mut encoder = png::Encoder::new(file, 4, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("write png header");
            writer.write_image_data(&rgba_bytes).expect("write pixels");
        }

        let decoded = decode_tile_sheet_png(&path, 4).expect("decode rgba png");
        let _ = fs::remove_file(&path);
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 2);
        match decoded.data {
            TileSheetData::Rgba(pixels) => {
                assert_eq!(pixels.len(), 8);
                assert_eq!(
                    pixels[0],
                    Rgba8 {
                        r: 10,
                        g: 20,
                        b: 30,
                        a: 255
                    }
                );
                assert_eq!(
                    pixels[1],
                    Rgba8 {
                        r: 40,
                        g: 50,
                        b: 60,
                        a: 128
                    }
                );
            }
            other => panic!("expected Rgba sheet, got {other:?}"),
        }
    }
}
