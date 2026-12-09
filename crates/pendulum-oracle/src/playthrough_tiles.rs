use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;

use pendulum_core::{ContentStack, TileSheet, TileSheetData};
use pendulum_schema::{MapDef, Rgba8};

/// Loads all tileset PNGs referenced by `map` into `cache`, returning the map's subset.
pub(crate) fn load_tilesets_cached(
    stack: &ContentStack,
    map: &MapDef,
    cache: &mut BTreeMap<String, TileSheet>,
    issues: &mut Vec<String>,
) -> BTreeMap<String, TileSheet> {
    let mut ids = BTreeSet::new();
    if let Some(id) = &map.tileset {
        ids.insert(id.clone());
    }
    for layer in &map.layers {
        if let Some(id) = &layer.tileset {
            ids.insert(id.clone());
        }
    }
    let mut out = BTreeMap::new();
    for id in ids {
        if !cache.contains_key(&id) {
            let Some(path) = stack
                .resolve_file(format!("assets/tilesets/{id}.png"))
                .or_else(|| stack.resolve_file(&id))
            else {
                continue;
            };
            let bpp = if id.contains("_l3_") { 2 } else { 4 };
            match decode_png_tilesheet(&path, bpp) {
                Ok(sheet) => {
                    cache.insert(id.clone(), sheet);
                }
                Err(err) => issues.push(err),
            }
        }
        if let Some(sheet) = cache.get(&id) {
            out.insert(id, sheet.clone());
        }
    }
    out
}

fn decode_png_tilesheet(path: &Path, bpp: u8) -> Result<TileSheet, String> {
    let bytes = fs::read(path).map_err(|err| format!("read {}: {err}", path.display()))?;
    let mut decoder = png::Decoder::new(Cursor::new(&bytes));
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder
        .read_info()
        .map_err(|err| format!("read PNG {}: {err}", path.display()))?;
    let (width, height, bit_depth, color_type, palette) = {
        let info = reader.info();
        let pal = info
            .palette
            .as_deref()
            .map(|plte| {
                let trns = info.trns.as_deref().unwrap_or(&[]);
                plte.as_chunks::<3>()
                    .0
                    .iter()
                    .enumerate()
                    .map(|(i, rgb)| Rgba8 {
                        r: rgb[0],
                        g: rgb[1],
                        b: rgb[2],
                        a: trns.get(i).copied().unwrap_or(255),
                    })
                    .collect()
            })
            .unwrap_or_default();
        (
            info.width,
            info.height,
            info.bit_depth,
            info.color_type,
            pal,
        )
    };
    if color_type == png::ColorType::Indexed {
        let buf_len = reader
            .output_buffer_size()
            .ok_or_else(|| format!("{}: unknown PNG buffer size", path.display()))?;
        let mut raw = vec![0u8; buf_len];
        let frame = reader
            .next_frame(&mut raw)
            .map_err(|err| format!("decode PNG {}: {err}", path.display()))?;
        let indices = unpack_indexed(&raw[..frame.buffer_size()], width, height, bit_depth);
        return Ok(TileSheet {
            width,
            height,
            data: TileSheetData::Indexed {
                indices,
                bpp,
                fallback_palette: palette,
            },
        });
    }

    let mut rgba_dec = png::Decoder::new(Cursor::new(&bytes));
    rgba_dec.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut rgba_reader = rgba_dec
        .read_info()
        .map_err(|err| format!("read PNG {}: {err}", path.display()))?;
    let buf_len = rgba_reader
        .output_buffer_size()
        .ok_or_else(|| format!("{}: unknown RGBA buffer size", path.display()))?;
    let mut raw = vec![0u8; buf_len];
    let frame = rgba_reader
        .next_frame(&mut raw)
        .map_err(|err| format!("decode RGBA {}: {err}", path.display()))?;
    let pixels = raw[..frame.buffer_size()]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| Rgba8 {
            r: px[0],
            g: px[1],
            b: px[2],
            a: px[3],
        })
        .collect();
    Ok(TileSheet {
        width: frame.width,
        height: frame.height,
        data: TileSheetData::Rgba(pixels),
    })
}

fn unpack_indexed(raw: &[u8], width: u32, height: u32, bit_depth: png::BitDepth) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = Vec::with_capacity(w * h);
    let bpp = match bit_depth {
        png::BitDepth::One => 1usize,
        png::BitDepth::Two => 2,
        png::BitDepth::Four => 4,
        _ => 8,
    };
    let row_bytes = (w * bpp).div_ceil(8);
    let mask = (1u8 << bpp).wrapping_sub(1);
    for y in 0..h {
        let row = &raw[y * row_bytes..((y + 1) * row_bytes).min(raw.len())];
        for x in 0..w {
            if bpp == 8 {
                out.push(row.get(x).copied().unwrap_or(0));
            } else {
                let bit_pos = x * bpp;
                let byte = row.get(bit_pos / 8).copied().unwrap_or(0);
                let shift = 8 - bpp - (bit_pos % 8);
                out.push((byte >> shift) & mask);
            }
        }
    }
    out
}
