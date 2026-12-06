use std::fs;
use std::path::{Component, Path, PathBuf};

use pendulum_schema::{MapDef, PaletteDef, Rgba8};

use super::{TILED_FLIP_ALL, TiledError, TiledLayerData, TiledMap, validate_map_id};

const MAX_ATLAS_BYTES: usize = 64 * 1024 * 1024;

/// Extracts `(width, height)` from a PNG header if `bytes` begins with a valid `IHDR` chunk.
pub(super) fn read_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

/// Encodes raw row-major `RGBA8` pixels as a standards-compliant 8-bit RGBA PNG.
pub(super) fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, TiledError> {
    if width == 0 || height == 0 {
        return Err(TiledError::InvalidMapDef(
            "PNG dimensions must both be > 0".to_string(),
        ));
    }
    let w = usize::try_from(width).map_err(|_| {
        TiledError::InvalidMapDef("PNG width exceeds platform address space".to_string())
    })?;
    let h = usize::try_from(height).map_err(|_| {
        TiledError::InvalidMapDef("PNG height exceeds platform address space".to_string())
    })?;
    let row_bytes = w.checked_mul(4).ok_or_else(|| {
        TiledError::InvalidMapDef("PNG row byte size overflows usize".to_string())
    })?;
    let expected_rgba = row_bytes.checked_mul(h).ok_or_else(|| {
        TiledError::InvalidMapDef("PNG pixel buffer size overflows usize".to_string())
    })?;
    if rgba.len() != expected_rgba {
        return Err(TiledError::InvalidMapDef(format!(
            "RGBA buffer length {} does not match {width}x{height} ({expected_rgba} bytes)",
            rgba.len()
        )));
    }
    let raw_row_len = row_bytes.checked_add(1).ok_or_else(|| {
        TiledError::InvalidMapDef("PNG filtered scanline size overflows usize".to_string())
    })?;
    let raw_len = raw_row_len.checked_mul(h).ok_or_else(|| {
        TiledError::InvalidMapDef("PNG uncompressed image buffer overflows usize".to_string())
    })?;

    let mut raw = Vec::with_capacity(raw_len);
    for row in 0..h {
        raw.push(0); // Filter type 0 (None)
        let start = row * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]); // Zlib CMF/FLG (valid FCHECK, 32K window)
    if raw.is_empty() {
        zlib.push(0x01);
        zlib.extend_from_slice(&0u16.to_le_bytes());
        zlib.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        let mut offset = 0usize;
        while offset < raw.len() {
            let chunk_len = (raw.len() - offset).min(u16::MAX as usize);
            let is_last = offset + chunk_len == raw.len();
            zlib.push(u8::from(is_last));
            let len16 = chunk_len as u16;
            zlib.extend_from_slice(&len16.to_le_bytes());
            zlib.extend_from_slice(&(!len16).to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
            offset += chunk_len;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    if u32::try_from(zlib.len()).is_err() {
        return Err(TiledError::InvalidMapDef(
            "PNG IDAT payload exceeds u32 chunk length limit".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, standard DEFLATE, no interlace
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    Ok(out)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, &chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFF).to_be_bytes());
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn fallback_tile_rgba(tile_id: u32) -> [u8; 4] {
    let r = (((tile_id.wrapping_mul(73)).wrapping_add(47)) % 180 + 48) as u8;
    let g = (((tile_id.wrapping_mul(139)).wrapping_add(89)) % 180 + 48) as u8;
    let b = (((tile_id.wrapping_mul(197)).wrapping_add(131)) % 180 + 48) as u8;
    [r, g, b, 255]
}

fn resolve_tile_swatch(tile_id: u32, palette: Option<&PaletteDef>) -> [u8; 4] {
    if let Some(Rgba8 { r, g, b, a }) = palette.and_then(|p| p.colors.get(tile_id as usize))
        && *a > 0
    {
        return [*r, *g, *b, *a];
    }
    fallback_tile_rgba(tile_id)
}

/// Renders an `columns * tile_size` × `rows * tile_size` RGBA tileset sheet for Tiled display.
pub(super) fn render_palette_atlas_rgba(
    tile_size: u32,
    tilecount: u32,
    columns: u32,
    palette: Option<&PaletteDef>,
) -> Result<(u32, u32, Vec<u8>), TiledError> {
    if tile_size == 0 {
        return Err(TiledError::InvalidMapDef(
            "cannot render tileset atlas with tile_size 0".to_string(),
        ));
    }
    let count = tilecount.max(1);
    let cols = columns.max(1);
    let rows = count.div_ceil(cols);
    let width = cols.checked_mul(tile_size).ok_or_else(|| {
        TiledError::InvalidMapDef(format!(
            "tileset atlas width overflows u32 ({cols} * {tile_size})"
        ))
    })?;
    let height = rows.checked_mul(tile_size).ok_or_else(|| {
        TiledError::InvalidMapDef(format!(
            "tileset atlas height overflows u32 ({rows} * {tile_size})"
        ))
    })?;
    let w_usize = usize::try_from(width).map_err(|_| {
        TiledError::InvalidMapDef("tileset atlas width exceeds platform address space".to_string())
    })?;
    let h_usize = usize::try_from(height).map_err(|_| {
        TiledError::InvalidMapDef("tileset atlas height exceeds platform address space".to_string())
    })?;
    let byte_len = w_usize
        .checked_mul(h_usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| {
            TiledError::InvalidMapDef(format!(
                "tileset atlas size overflows usize for {width}x{height} RGBA"
            ))
        })?;
    if byte_len > MAX_ATLAS_BYTES {
        return Err(TiledError::InvalidMapDef(format!(
            "tileset atlas {width}x{height} ({byte_len} bytes) exceeds maximum allowed size of {MAX_ATLAS_BYTES} bytes"
        )));
    }

    let tile_px = tile_size as usize;
    let mut rgba = vec![0u8; byte_len];

    for slot in 0..count {
        let tile_id = slot + 1;
        let base = resolve_tile_swatch(tile_id, palette);
        let edge = [
            base[0].saturating_sub(24),
            base[1].saturating_sub(24),
            base[2].saturating_sub(24),
            base[3],
        ];
        let tile_x = ((slot % cols) as usize) * tile_px;
        let tile_y = ((slot / cols) as usize) * tile_px;

        for ly in 0..tile_px {
            for lx in 0..tile_px {
                let is_bevel = tile_px >= 4 && (lx + 1 == tile_px || ly + 1 == tile_px);
                let color = if is_bevel { edge } else { base };
                let idx = ((tile_y + ly) * w_usize + (tile_x + lx)) * 4;
                rgba[idx..idx + 4].copy_from_slice(&color);
            }
        }
    }

    Ok((width, height, rgba))
}

fn infer_pack_root(input_map_path: &Path) -> Option<PathBuf> {
    let maps_dir = input_map_path.parent()?;
    if maps_dir.file_name().and_then(|n| n.to_str()) == Some("maps") {
        return maps_dir.parent().map(Path::to_path_buf);
    }
    None
}

fn is_safe_relative_asset_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return false;
    }
    let mut comps = Path::new(rel).components();
    let Some(first) = comps.next() else {
        return false;
    };
    matches!(first, Component::Normal(_)) && comps.all(|c| matches!(c, Component::Normal(_)))
}

fn find_pack_tileset_png(pack_root: &Path, tileset_id: &str) -> Option<PathBuf> {
    if !is_safe_relative_asset_path(tileset_id) {
        return None;
    }
    let candidates = [
        pack_root.join(format!("assets/tilesets/{tileset_id}.png")),
        pack_root.join(tileset_id),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn load_pack_palette(pack_root: &Path, palette_id: &str) -> Option<PaletteDef> {
    validate_map_id(palette_id).ok()?;
    let dir = pack_root.join("assets/palettes");
    let direct = dir.join(format!("{palette_id}.json"));
    if let Ok(text) = fs::read_to_string(&direct)
        && let Ok(pal) = serde_json::from_str::<PaletteDef>(&text)
        && pal.id == palette_id
    {
        return Some(pal);
    }
    for path in super::sorted_files_with_ext(&dir, "json").ok()? {
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(pal) = serde_json::from_str::<PaletteDef>(&text)
            && pal.id == palette_id
        {
            return Some(pal);
        }
    }
    None
}

/// Materializes renderable PNG atlases for all exported Tiled tilesets and rebases GIDs if needed.
pub(super) fn materialize_tileset_image(
    map: &MapDef,
    input_map_path: &Path,
    output_tmj_path: &Path,
    tiled: &mut TiledMap,
) -> Result<(), TiledError> {
    validate_map_id(&map.id)?;
    let out_dir = output_tmj_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(out_dir).map_err(|source| TiledError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;

    let pack_root = infer_pack_root(input_map_path);
    let tile_size = u32::from(map.tile_size);
    if tile_size == 0 {
        return Err(TiledError::InvalidMapDef(format!(
            "map '{}' tile_size must be > 0",
            map.id
        )));
    }
    let primary_palette = pack_root
        .as_deref()
        .zip(map.palette.as_deref())
        .and_then(|(root, pal_id)| load_pack_palette(root, pal_id));

    struct GidRange {
        old_start: u32,
        old_end: u32,
        new_start: u32,
    }

    let mut ranges = Vec::with_capacity(tiled.tilesets.len());
    let mut next_firstgid = 1u32;

    for (idx, ts) in tiled.tilesets.iter_mut().enumerate() {
        let old_start = ts.firstgid;
        let min_tiles = ts.tilecount.max(1);
        let old_end = old_start.checked_add(min_tiles).ok_or_else(|| {
            TiledError::InvalidMapDef("tileset GID range overflows u32".to_string())
        })?;
        let new_start = next_firstgid;
        ts.firstgid = new_start;

        let file_name = if idx == 0 {
            format!("{}_tileset.png", map.id)
        } else {
            format!("{}_tileset_{idx}.png", map.id)
        };
        let atlas_path = out_dir.join(&file_name);
        let ts_asset_id = if idx == 0 {
            map.tileset.as_deref()
        } else {
            Some(ts.name.as_str())
        };

        let copied_pack_sheet = if let Some(root) = &pack_root
            && let Some(ts_id) = ts_asset_id
            && let Some(src_png) = find_pack_tileset_png(root, ts_id)
            && let Ok(bytes) = fs::read(&src_png)
            && let Some((w, h)) = read_png_dimensions(&bytes)
            && w >= tile_size
            && h >= tile_size
        {
            let cols = w / tile_size;
            let rows = h / tile_size;
            let capacity = cols.saturating_mul(rows);
            if capacity >= min_tiles {
                fs::write(&atlas_path, bytes).map_err(|source| TiledError::Io {
                    path: atlas_path.clone(),
                    source,
                })?;
                ts.imagewidth = Some(w);
                ts.imageheight = Some(h);
                ts.columns = cols;
                ts.tilecount = capacity;
                true
            } else {
                false
            }
        } else {
            false
        };

        if !copied_pack_sheet {
            let columns = ts.columns.max(1);
            let pal = if idx == 0 {
                primary_palette.as_ref()
            } else {
                None
            };
            let (w, h, rgba) = render_palette_atlas_rgba(tile_size, min_tiles, columns, pal)?;
            let png_bytes = encode_rgba_png(w, h, &rgba)?;
            fs::write(&atlas_path, png_bytes).map_err(|source| TiledError::Io {
                path: atlas_path.clone(),
                source,
            })?;
            ts.imagewidth = Some(w);
            ts.imageheight = Some(h);
            ts.columns = columns;
            ts.tilecount = min_tiles;
        }
        ts.image = Some(file_name);

        next_firstgid = new_start.checked_add(ts.tilecount.max(1)).ok_or_else(|| {
            TiledError::InvalidMapDef("rebased tileset GID range overflows u32".to_string())
        })?;
        if next_firstgid > super::TILED_FLIP_D {
            return Err(TiledError::InvalidMapDef(
                "rebased tileset GID range collides with Tiled flip flag bits".to_string(),
            ));
        }
        ranges.push(GidRange {
            old_start,
            old_end,
            new_start,
        });
    }

    if ranges.iter().any(|r| r.old_start != r.new_start) {
        for layer in &mut tiled.layers {
            if layer.layer_type != "tilelayer" {
                continue;
            }
            let role = super::props::get_non_empty_string_prop(
                &layer.properties,
                "pendulum_role",
                &format!("tilelayer '{}'", layer.name),
            )?;
            let is_collision = match role.as_deref() {
                Some(r) => r == "collision",
                None => layer.name == "collision",
            };
            if is_collision {
                continue;
            }
            if let Some(TiledLayerData::Array(gids)) = &mut layer.data {
                for raw in gids.iter_mut() {
                    let gid = *raw & !TILED_FLIP_ALL;
                    if gid == 0 {
                        continue;
                    }
                    let flags = *raw & TILED_FLIP_ALL;
                    if let Some(r) = ranges
                        .iter()
                        .find(|r| (r.old_start..r.old_end).contains(&gid))
                    {
                        *raw = flags | (r.new_start + (gid - r.old_start));
                    }
                }
            }
        }
    }

    Ok(())
}
