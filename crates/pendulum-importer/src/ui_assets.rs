//! Authentic SNES Bank `$3F` / `$C2` UI asset extractors:
//! - 7 × 48×48 4bpp character portraits (`0x3F_0000`) + BGR555 palettes (`0x3F_1F80`)
//! - 96-glyph 12×12 2bpp proportional VWF dialogue font (`0x3F_2060`, `0x3F_3860`, widths `0x02_60E6`)
//! - Spec-compliant proportional TrueType (`.ttf`) synthesizer from the extracted VWF glyphs

use std::collections::BTreeMap;

use pendulum_schema::Rgba8;
use serde::{Deserialize, Serialize};

use crate::export::ImportError;
use crate::graphics::{bgr555_to_rgba8, decode_tile_4bpp};
use crate::rom::RomImage;
use crate::text::decode_glyph;
use crate::tilesets::IndexedImage;

/// Verified US v1.0 file offset of the 7 uncompressed 48×48 (6×6 = 36 4bpp tiles) character portraits.
pub const PORTRAITS_GFX_OFFSET: usize = 0x3F_0000;
/// Verified US v1.0 file offset of the 7 × 16-color BGR555 character portrait palettes.
pub const PORTRAITS_PALETTE_OFFSET: usize = 0x3F_1F80;
/// Number of playable character portraits (`pc_0..pc_6`).
pub const PORTRAIT_COUNT: usize = 7;
const PORTRAIT_TILES_W: usize = 6;
const PORTRAIT_TILES_H: usize = 6;
const PORTRAIT_TILE_COUNT: usize = PORTRAIT_TILES_W * PORTRAIT_TILES_H;
const PORTRAIT_BYTES: usize = PORTRAIT_TILE_COUNT * 32;

/// Verified US v1.0 file offset of the 12×12 VWF left-8px plane table (`$C2:5DC4`: `+$2060 + c*24`).
pub const FONT_VWF_LEFT_OFFSET: usize = 0x3F_2060;
/// Verified US v1.0 file offset of the 12×12 VWF right-4px packed plane table (`$C2:5DD8`: `+$3860 + (c>>1)*24`).
pub const FONT_VWF_RIGHT_OFFSET: usize = 0x3F_3860;
/// Verified US v1.0 file offset of the 96-byte VWF proportional glyph width table (`$C2:60E6`).
pub const FONT_VWF_WIDTHS_OFFSET: usize = 0x02_60E6;
const VWF_FIRST_CODE: usize = 0xA0;
const VWF_GLYPH_COUNT: usize = 96;
const VWF_GLYPH_W: usize = 12;
const VWF_GLYPH_H: usize = 12;

/// Metadata emitted alongside `fonts/font_vwf.png`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VwfFontMetadata {
    pub glyph_width: u16,
    pub glyph_height: u16,
    pub first_code: u8,
    pub widths: Vec<u8>,
    pub ascii_map: BTreeMap<String, usize>,
}

/// Extracted 12×12 VWF dialogue font sheet, proportional width metadata, and optional `.ttf` bytes.
#[derive(Debug, Clone)]
pub struct ExtractedVwfFont {
    pub sheet: IndexedImage,
    pub metadata: VwfFontMetadata,
    pub ttf_bytes: Option<Vec<u8>>,
}

/// Extracts all 7 character 48×48 portraits (`pc_0`..`pc_6`) with authentic BGR555 palettes.
pub fn extract_portraits(rom: &RomImage) -> Result<Vec<IndexedImage>, ImportError> {
    let mut out = Vec::with_capacity(PORTRAIT_COUNT);
    let width = (PORTRAIT_TILES_W * 8) as u32;
    let height = (PORTRAIT_TILES_H * 8) as u32;

    for idx in 0..PORTRAIT_COUNT {
        let gfx = rom.slice(PORTRAITS_GFX_OFFSET + idx * PORTRAIT_BYTES, PORTRAIT_BYTES)?;
        let pal_raw = rom.slice(PORTRAITS_PALETTE_OFFSET + idx * 32, 32)?;
        // Portrait color index 0 is the opaque portrait backdrop color on SNES.
        let palette: Vec<Rgba8> = pal_raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| bgr555_to_rgba8(u16::from_le_bytes(*c), 255))
            .collect();

        let tile_chunks = gfx.as_chunks::<32>().0;
        let mut pixels = vec![0u8; (width * height) as usize];
        for ty in 0..PORTRAIT_TILES_H {
            for tx in 0..PORTRAIT_TILES_W {
                let tile_idx = ty * PORTRAIT_TILES_W + tx;
                let tile = decode_tile_4bpp(&tile_chunks[tile_idx]);
                for py in 0..8 {
                    let dst_row = (ty * 8 + py) * (width as usize) + tx * 8;
                    pixels[dst_row..dst_row + 8].copy_from_slice(&tile[py * 8..py * 8 + 8]);
                }
            }
        }

        out.push(IndexedImage {
            id: format!("pc_{idx}"),
            width,
            height,
            pixels,
            palette,
        });
    }

    Ok(out)
}

/// Extracts the authentic 12×12 2bpp proportional VWF dialogue font, width table, and `.ttf`.
pub fn extract_font_vwf(rom: &RomImage) -> Result<ExtractedVwfFont, ImportError> {
    let widths = rom.slice(FONT_VWF_WIDTHS_OFFSET, VWF_GLYPH_COUNT)?.to_vec();

    let cols = 16usize;
    let rows = VWF_GLYPH_COUNT.div_ceil(cols);
    let sheet_w = (cols * VWF_GLYPH_W) as u32;
    let sheet_h = (rows * VWF_GLYPH_H) as u32;
    let mut sheet_pixels = vec![0u8; (sheet_w * sheet_h) as usize];
    let mut glyphs = vec![[0u8; VWF_GLYPH_W * VWF_GLYPH_H]; VWF_GLYPH_COUNT];
    let mut any_foreground = false;

    for (i, glyph) in glyphs.iter_mut().enumerate() {
        let code = VWF_FIRST_CODE + i;
        let left_bytes = rom.slice(FONT_VWF_LEFT_OFFSET + code * 24, 24)?;
        let right_bytes = rom.slice(FONT_VWF_RIGHT_OFFSET + (code >> 1) * 24, 24)?;
        let gx0 = (i % cols) * VWF_GLYPH_W;
        let gy0 = (i / cols) * VWF_GLYPH_H;

        for y in 0..VWF_GLYPH_H {
            let lb0 = left_bytes[y * 2];
            let lb1 = left_bytes[y * 2 + 1];
            let raw_rb0 = right_bytes[y * 2];
            let raw_rb1 = right_bytes[y * 2 + 1];
            // $C2:5E91: even code uses high nibble; odd code shifts low nibble up 4 bits.
            let (rb0, rb1) = if (code & 1) == 0 {
                (raw_rb0 & 0xF0, raw_rb1 & 0xF0)
            } else {
                ((raw_rb0 << 4) & 0xF0, (raw_rb1 << 4) & 0xF0)
            };

            for x in 0..VWF_GLYPH_W {
                let (b0, b1) = if x < 8 {
                    let s = 7 - x;
                    ((lb0 >> s) & 1, (lb1 >> s) & 1)
                } else {
                    let s = 7 - (x - 8);
                    ((rb0 >> s) & 1, (rb1 >> s) & 1)
                };
                let px = b0 | (b1 << 1);
                if px >= 2 {
                    any_foreground = true;
                }
                glyph[y * VWF_GLYPH_W + x] = px;
                sheet_pixels[(gy0 + y) * (sheet_w as usize) + (gx0 + x)] = px;
            }
        }
    }

    let mut ascii_map = BTreeMap::new();
    for i in 0..VWF_GLYPH_COUNT {
        let code = (VWF_FIRST_CODE + i) as u8;
        if let Some(ch) = decode_glyph(code) {
            ascii_map.entry(ch.to_string()).or_insert(i);
        }
    }

    let palette = vec![
        Rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        },
        Rgba8 {
            r: 24,
            g: 28,
            b: 48,
            a: 255,
        },
        Rgba8 {
            r: 152,
            g: 160,
            b: 184,
            a: 255,
        },
        Rgba8 {
            r: 248,
            g: 248,
            b: 252,
            a: 255,
        },
    ];

    let ttf_bytes = if any_foreground && widths.iter().any(|&w| (2..=12).contains(&w)) {
        Some(build_vwf_pixel_ttf(&glyphs, &widths, &ascii_map))
    } else {
        None
    };

    Ok(ExtractedVwfFont {
        sheet: IndexedImage {
            id: "font_vwf".to_string(),
            width: sheet_w,
            height: sheet_h,
            pixels: sheet_pixels,
            palette,
        },
        metadata: VwfFontMetadata {
            glyph_width: VWF_GLYPH_W as u16,
            glyph_height: VWF_GLYPH_H as u16,
            first_code: VWF_FIRST_CODE as u8,
            widths,
            ascii_map,
        },
        ttf_bytes,
    })
}

/// Synthesizes a spec-compliant proportional TrueType font (`.ttf`) from the extracted
/// 12×12 VWF glyph bitmaps and ROM width table.
fn build_vwf_pixel_ttf(
    glyphs: &[[u8; VWF_GLYPH_W * VWF_GLYPH_H]],
    widths: &[u8],
    ascii_map: &BTreeMap<String, usize>,
) -> Vec<u8> {
    const UNITS_PER_EM: i16 = 1200;
    const SCALE: i16 = 100;
    const ASCENT: i16 = 1000;
    const DESCENT: i16 = -200;
    const FIRST_CHAR: u16 = 0x20;
    const LAST_CHAR: u16 = 0x7E;
    const ASCII_COUNT: usize = (LAST_CHAR - FIRST_CHAR + 1) as usize;
    const NUM_GLYPHS: usize = 1 + ASCII_COUNT; // GID 0 = .notdef, GIDs 1..=95 = ASCII 0x20..=0x7E

    let mut glyf = Vec::new();
    let mut loca_offsets = Vec::with_capacity(NUM_GLYPHS + 1);
    let mut advances: Vec<(u16, i16)> = Vec::with_capacity(NUM_GLYPHS);
    let mut max_points: u16 = 0;
    let mut max_contours: u16 = 0;
    let mut bbox_min_x: i16 = 0;
    let mut bbox_min_y: i16 = 0;
    let mut bbox_max_x: i16 = 800;
    let mut bbox_max_y: i16 = 1000;

    // GID 0: .notdef hollow rectangle.
    loca_offsets.push(glyf.len() as u32);
    let notdef_rects = [(1i16, 1i16, 6i16, 9i16)];
    let (pts, cnts) = append_simple_glyph(&mut glyf, &notdef_rects, SCALE, ASCENT);
    max_points = max_points.max(pts);
    max_contours = max_contours.max(cnts);
    advances.push((700, 100));

    for code in FIRST_CHAR..=LAST_CHAR {
        loca_offsets.push(glyf.len() as u32);
        let ch = (code as u8) as char;
        if ch == ' ' {
            advances.push((400, 0));
            continue;
        }
        let lookup = ascii_map.get(&ch.to_string()).copied().or_else(|| {
            ch.to_ascii_uppercase()
                .ne(&ch)
                .then(|| ascii_map.get(&ch.to_ascii_uppercase().to_string()).copied())
                .flatten()
        });
        let Some(gidx) = lookup else {
            advances.push((600, 0));
            continue;
        };
        let bitmap = &glyphs[gidx];
        let raw_w = widths.get(gidx).copied().unwrap_or(7).clamp(2, 12);
        let has_core = bitmap.contains(&3);
        let threshold = if has_core { 3 } else { 2 };

        let mut rects = Vec::new();
        for y in 0..VWF_GLYPH_H {
            let mut x = 0;
            while x < VWF_GLYPH_W {
                if bitmap[y * VWF_GLYPH_W + x] >= threshold {
                    let start = x;
                    while x < VWF_GLYPH_W && bitmap[y * VWF_GLYPH_W + x] >= threshold {
                        x += 1;
                    }
                    rects.push((start as i16, y as i16, x as i16, (y + 1) as i16));
                } else {
                    x += 1;
                }
            }
        }

        if rects.is_empty() {
            advances.push(((u16::from(raw_w) + 1) * (SCALE as u16), 0));
            continue;
        }
        let min_x = rects.iter().map(|r| r.0 * SCALE).min().unwrap_or(0);
        let max_x = rects.iter().map(|r| r.2 * SCALE).max().unwrap_or(0);
        let max_y = rects
            .iter()
            .map(|r| ASCENT - r.1 * SCALE)
            .max()
            .unwrap_or(0);
        let min_y = rects
            .iter()
            .map(|r| ASCENT - r.3 * SCALE)
            .min()
            .unwrap_or(0);
        bbox_min_x = bbox_min_x.min(min_x);
        bbox_min_y = bbox_min_y.min(min_y);
        bbox_max_x = bbox_max_x.max(max_x);
        bbox_max_y = bbox_max_y.max(max_y);

        let (pts, cnts) = append_simple_glyph(&mut glyf, &rects, SCALE, ASCENT);
        max_points = max_points.max(pts);
        max_contours = max_contours.max(cnts);
        let adv = (u16::from(raw_w) + 1) * (SCALE as u16);
        advances.push((adv, min_x));
    }
    loca_offsets.push(glyf.len() as u32);

    let max_adv = advances.iter().map(|a| a.0).max().unwrap_or(800);
    let cmap = build_cmap_table(FIRST_CHAR, LAST_CHAR);
    let head = build_head_table(
        UNITS_PER_EM as u16,
        bbox_min_x,
        bbox_min_y,
        bbox_max_x,
        bbox_max_y,
    );
    let hhea = build_hhea_table(ASCENT, DESCENT, 100, max_adv, NUM_GLYPHS as u16);
    let hmtx = build_hmtx_table(&advances);
    let loca = build_loca_table(&loca_offsets);
    let maxp = build_maxp_table(NUM_GLYPHS as u16, max_points, max_contours);
    let name = build_name_table("Pendulum SNES VWF", "PendulumSNESVWF-1.0");
    let os2 = build_os2_table(FIRST_CHAR, LAST_CHAR, ASCENT, DESCENT, 100, 700, *b"PNDL");
    let post = build_post_table();

    assemble_sfnt(vec![
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ])
}

fn append_simple_glyph(
    out: &mut Vec<u8>,
    rects: &[(i16, i16, i16, i16)],
    scale: i16,
    ascent: i16,
) -> (u16, u16) {
    let n_contours = rects.len() as i16;
    let x_min = rects.iter().map(|r| r.0 * scale).min().unwrap_or(0);
    let x_max = rects.iter().map(|r| r.2 * scale).max().unwrap_or(0);
    let y_max = rects
        .iter()
        .map(|r| ascent - r.1 * scale)
        .max()
        .unwrap_or(0);
    let y_min = rects
        .iter()
        .map(|r| ascent - r.3 * scale)
        .min()
        .unwrap_or(0);

    out.extend_from_slice(&n_contours.to_be_bytes());
    out.extend_from_slice(&x_min.to_be_bytes());
    out.extend_from_slice(&y_min.to_be_bytes());
    out.extend_from_slice(&x_max.to_be_bytes());
    out.extend_from_slice(&y_max.to_be_bytes());

    for i in 0..rects.len() {
        let end_pt = ((i + 1) * 4 - 1) as u16;
        out.extend_from_slice(&end_pt.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0

    let n_pts = rects.len() * 4;
    // All points on-curve (`flag = 0x01`), 16-bit signed deltas.
    out.resize(out.len() + n_pts, 0x01);

    let mut xs = Vec::with_capacity(n_pts);
    let mut ys = Vec::with_capacity(n_pts);
    for &(x0, y0, x1, y1) in rects {
        let lx = x0 * scale;
        let rx = x1 * scale;
        let ty = ascent - y0 * scale;
        let by = ascent - y1 * scale;
        // Clockwise contour in Y-up coordinates: TL -> TR -> BR -> BL.
        xs.extend_from_slice(&[lx, rx, rx, lx]);
        ys.extend_from_slice(&[ty, ty, by, by]);
    }
    let mut prev_x = 0i16;
    for x in xs {
        out.extend_from_slice(&x.wrapping_sub(prev_x).to_be_bytes());
        prev_x = x;
    }
    let mut prev_y = 0i16;
    for y in ys {
        out.extend_from_slice(&y.wrapping_sub(prev_y).to_be_bytes());
        prev_y = y;
    }
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    (n_pts as u16, rects.len() as u16)
}

fn build_cmap_table(first_char: u16, last_char: u16) -> Vec<u8> {
    let mut sub = Vec::new();
    let seg_count = 2u16;
    let seg_count_x2 = seg_count * 2;
    let search_range = 4u16;
    let entry_selector = 1u16;
    let range_shift = 0u16;
    let id_delta = (1i32 - i32::from(first_char)) as i16;

    sub.extend_from_slice(&4u16.to_be_bytes()); // format 4
    sub.extend_from_slice(&0u16.to_be_bytes()); // length patched below
    sub.extend_from_slice(&0u16.to_be_bytes()); // language
    sub.extend_from_slice(&seg_count_x2.to_be_bytes());
    sub.extend_from_slice(&search_range.to_be_bytes());
    sub.extend_from_slice(&entry_selector.to_be_bytes());
    sub.extend_from_slice(&range_shift.to_be_bytes());
    // endCode
    sub.extend_from_slice(&last_char.to_be_bytes());
    sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    // startCode
    sub.extend_from_slice(&first_char.to_be_bytes());
    sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
    // idDelta
    sub.extend_from_slice(&id_delta.to_be_bytes());
    sub.extend_from_slice(&1i16.to_be_bytes());
    // idRangeOffset
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    let sub_len = sub.len() as u16;
    sub[2..4].copy_from_slice(&sub_len.to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // version
    out.extend_from_slice(&1u16.to_be_bytes()); // numTables = 1
    out.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    out.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    out.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
    out.extend_from_slice(&sub);
    out
}

fn build_head_table(upem: u16, x_min: i16, y_min: i16, x_max: i16, y_max: i16) -> Vec<u8> {
    let mut out = Vec::with_capacity(54);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // fontRevision 1.0
    out.extend_from_slice(&0u32.to_be_bytes()); // checkSumAdjustment (patched later)
    out.extend_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    out.extend_from_slice(&0x000Bu16.to_be_bytes()); // flags
    out.extend_from_slice(&upem.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // created + modified timestamps
    out.extend_from_slice(&x_min.to_be_bytes());
    out.extend_from_slice(&y_min.to_be_bytes());
    out.extend_from_slice(&x_max.to_be_bytes());
    out.extend_from_slice(&y_max.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // macStyle
    out.extend_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
    out.extend_from_slice(&2i16.to_be_bytes()); // fontDirectionHint
    out.extend_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = long (u32)
    out.extend_from_slice(&0i16.to_be_bytes()); // glyphDataFormat
    out
}

fn build_hhea_table(
    ascent: i16,
    descent: i16,
    line_gap: i16,
    max_adv: u16,
    num_hmetrics: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(36);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&ascent.to_be_bytes());
    out.extend_from_slice(&descent.to_be_bytes());
    out.extend_from_slice(&line_gap.to_be_bytes());
    out.extend_from_slice(&max_adv.to_be_bytes());
    out.extend_from_slice(&0i16.to_be_bytes()); // minLeftSideBearing
    out.extend_from_slice(&0i16.to_be_bytes()); // minRightSideBearing
    out.extend_from_slice(&(max_adv as i16).to_be_bytes()); // xMaxExtent
    out.extend_from_slice(&1i16.to_be_bytes()); // caretSlopeRise
    out.extend_from_slice(&0i16.to_be_bytes()); // caretSlopeRun
    out.extend_from_slice(&[0u8; 10]); // caretOffset + reserved
    out.extend_from_slice(&0i16.to_be_bytes()); // metricDataFormat
    out.extend_from_slice(&num_hmetrics.to_be_bytes());
    out
}

fn build_hmtx_table(advances: &[(u16, i16)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(advances.len() * 4);
    for &(adv, lsb) in advances {
        out.extend_from_slice(&adv.to_be_bytes());
        out.extend_from_slice(&lsb.to_be_bytes());
    }
    out
}

fn build_loca_table(offsets: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(offsets.len() * 4);
    for &off in offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    out
}

fn build_maxp_table(num_glyphs: u16, max_points: u16, max_contours: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_glyphs.to_be_bytes());
    out.extend_from_slice(&max_points.to_be_bytes());
    out.extend_from_slice(&max_contours.to_be_bytes());
    out.extend_from_slice(&[0u8; 22]);
    out
}

fn build_name_table(family: &str, unique_id: &str) -> Vec<u8> {
    let entries: [(u16, &str); 6] = [
        (1, family),
        (2, "Regular"),
        (3, unique_id),
        (4, family),
        (5, "Version 1.0"),
        (6, "PendulumSNESVWF-Regular"),
    ];
    let mut storage = Vec::new();
    let mut records = Vec::new();
    for (name_id, text) in entries {
        let start = storage.len() as u16;
        for unit in text.encode_utf16() {
            storage.extend_from_slice(&unit.to_be_bytes());
        }
        let len = (storage.len() as u16) - start;
        records.push((name_id, len, start));
    }

    let string_offset = (6 + records.len() * 12) as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // format
    out.extend_from_slice(&(records.len() as u16).to_be_bytes());
    out.extend_from_slice(&string_offset.to_be_bytes());
    for (name_id, len, off) in records {
        out.extend_from_slice(&3u16.to_be_bytes()); // platform = Windows
        out.extend_from_slice(&1u16.to_be_bytes()); // encoding = Unicode BMP
        out.extend_from_slice(&0x0409u16.to_be_bytes()); // English US
        out.extend_from_slice(&name_id.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
    }
    out.extend_from_slice(&storage);
    out
}

fn build_os2_table(
    first_char: u16,
    last_char: u16,
    ascent: i16,
    descent: i16,
    line_gap: i16,
    avg_char_width: i16,
    vendor_tag: [u8; 4],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(&4u16.to_be_bytes()); // version 4
    out.extend_from_slice(&avg_char_width.to_be_bytes());
    out.extend_from_slice(&400u16.to_be_bytes()); // usWeightClass (Regular)
    out.extend_from_slice(&5u16.to_be_bytes()); // usWidthClass (Medium)
    out.extend_from_slice(&0u16.to_be_bytes()); // fsType
    for v in [300i16, 300, 0, 100, 300, 300, 0, 300, 100, 300, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&[2, 11, 5, 3, 0, 0, 0, 0, 0, 0]); // PANOSE (proportional sans)
    out.extend_from_slice(&0x0000_0003u32.to_be_bytes()); // ulUnicodeRange1
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&vendor_tag);
    out.extend_from_slice(&0x00C0u16.to_be_bytes()); // fsSelection (REGULAR | USE_TYPO_METRICS)
    out.extend_from_slice(&first_char.to_be_bytes());
    out.extend_from_slice(&last_char.to_be_bytes());
    out.extend_from_slice(&ascent.to_be_bytes());
    out.extend_from_slice(&descent.to_be_bytes());
    out.extend_from_slice(&line_gap.to_be_bytes());
    out.extend_from_slice(&(ascent as u16).to_be_bytes());
    out.extend_from_slice(&((-descent) as u16).to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes()); // ulCodePageRange1 (Latin 1)
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&600i16.to_be_bytes()); // sxHeight
    out.extend_from_slice(&ascent.to_be_bytes()); // sCapHeight
    out.extend_from_slice(&0u16.to_be_bytes()); // usDefaultChar
    out.extend_from_slice(&0x20u16.to_be_bytes()); // usBreakChar
    out.extend_from_slice(&0u16.to_be_bytes()); // usMaxContext
    out
}

fn build_post_table() -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&0x0003_0000u32.to_be_bytes()); // format 3.0
    out.extend_from_slice(&[0u8; 28]);
    out
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        let b1 = data.get(i + 1).copied().unwrap_or(0);
        let b2 = data.get(i + 2).copied().unwrap_or(0);
        let b3 = data.get(i + 3).copied().unwrap_or(0);
        sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
        i += 4;
    }
    sum
}

fn assemble_sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let num_tables = tables.len() as u16;
    let max_pow2 =
        (num_tables as u32).next_power_of_two() >> usize::from(!num_tables.is_power_of_two());
    let search_range = (max_pow2 * 16) as u16;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // sfntVersion
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    let mut head_offset = None;
    for (tag, bytes) in &tables {
        let csum = sfnt_checksum(bytes);
        if tag == b"head" {
            head_offset = Some(offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&csum.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        offset += bytes.len().next_multiple_of(4);
    }

    for (_, bytes) in &tables {
        out.extend_from_slice(bytes);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    if let Some(hoff) = head_offset {
        let adj = 0xB1B0_AFBAu32.wrapping_sub(sfnt_checksum(&out));
        out[hoff + 8..hoff + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::rom::HIROM_4MB_SIZE;

    use super::*;

    #[test]
    fn extracts_portraits_and_vwf_font_and_synthesizes_valid_sfnt_ttf() {
        let mut bytes = vec![0u8; HIROM_4MB_SIZE];

        // Portrait 0 palette: index 0 dark slate, index 1 bright white.
        bytes[PORTRAITS_PALETTE_OFFSET..PORTRAITS_PALETTE_OFFSET + 2]
            .copy_from_slice(&0x1084u16.to_le_bytes());
        bytes[PORTRAITS_PALETTE_OFFSET + 2..PORTRAITS_PALETTE_OFFSET + 4]
            .copy_from_slice(&0x7FFFu16.to_le_bytes());
        // Portrait 0 tile 0 pixel (0,0) = color index 1.
        bytes[PORTRAITS_GFX_OFFSET] = 0x80;

        // VWF glyph 'A' (0xA0, even): width=7, left row 0 = 0x7C (2bpp both planes = color 3).
        bytes[FONT_VWF_WIDTHS_OFFSET] = 7;
        let a_left = FONT_VWF_LEFT_OFFSET + 0xA0 * 24;
        bytes[a_left] = 0x7C;
        bytes[a_left + 1] = 0x7C;

        // VWF glyph 'W' (0xB6, even): width=11, right high nibble row 0 = 0xE0 (color 3).
        bytes[FONT_VWF_WIDTHS_OFFSET + (0xB6 - 0xA0)] = 11;
        let w_left = FONT_VWF_LEFT_OFFSET + 0xB6 * 24;
        bytes[w_left] = 0xCC;
        bytes[w_left + 1] = 0xCC;
        let w_right = FONT_VWF_RIGHT_OFFSET + (0xB6 >> 1) * 24;
        bytes[w_right] = 0xE0;
        bytes[w_right + 1] = 0xE0;

        let rom = RomImage::from_bytes(bytes).expect("synthetic rom");
        let portraits = extract_portraits(&rom).expect("extract portraits");
        assert_eq!(portraits.len(), 7);
        assert_eq!(portraits[0].id, "pc_0");
        assert_eq!(portraits[0].width, 48);
        assert_eq!(portraits[0].height, 48);
        assert_eq!(portraits[0].pixels[0], 1);
        assert_eq!(portraits[0].palette[0].a, 255);

        let vwf = extract_font_vwf(&rom).expect("extract vwf");
        assert_eq!(vwf.sheet.width, 192);
        assert_eq!(vwf.sheet.height, 72);
        assert_eq!(vwf.metadata.widths[0], 7);
        assert_eq!(vwf.metadata.widths[0xB6 - 0xA0], 11);
        // Check 'W' right-half pixel x=8, y=0 decoded to color 3.
        let w_idx = 0xB6 - 0xA0;
        let wx = (w_idx % 16) * 12 + 8;
        let wy = (w_idx / 16) * 12;
        assert_eq!(vwf.sheet.pixels[wy * 192 + wx], 3);

        let ttf = vwf.ttf_bytes.expect("synthesized vwf ttf");
        assert_eq!(&ttf[0..4], &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(ttf.len() % 4, 0);
        assert_eq!(sfnt_checksum(&ttf), 0xB1B0_AFBA);
    }
}
