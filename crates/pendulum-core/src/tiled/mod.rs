mod atlas;
mod export;
mod import;
mod objects;
mod props;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use pendulum_schema::{BlendMode, MapDef, MapKind, SpawnAnchor};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::sim::validate_map_tile_copy;
use crate::vfs::ContentError;
use crate::vfs_validate::{
    validate_map_bottom_blank_rows, validate_map_hdma, validate_map_mode7,
    validate_map_tile_animations, validate_map_wind_hazard,
};

pub use export::map_def_to_tiled;
pub use import::{tiled_to_map_def, tiled_to_map_def_with_defaults};
pub(super) use kit_tiled::{
    TILED_FLIP_ALL, default_compressionlevel, default_map_type, default_orientation,
    default_renderorder, default_tiledversion, default_version, prop_bool, prop_int, prop_str,
};
pub use kit_tiled::{TILED_FLIP_D, TILED_FLIP_H, TILED_FLIP_V, TiledLayerData, TiledProperty};

#[derive(Debug, Error)]
pub enum TiledError {
    #[error("failed to read or write {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse or serialize Tiled JSON {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid map header: {0}")]
    InvalidMapHeader(String),
    #[error("unsupported Tiled orientation '{0}' (expected 'orthogonal')")]
    UnsupportedOrientation(String),
    #[error("infinite Tiled maps are not supported")]
    UnsupportedInfiniteMap,
    #[error("non-square Tiled tiles ({width}x{height}) are not supported")]
    NonSquareTiles { width: u32, height: u32 },
    #[error("unsupported tile layer encoding/compression in layer '{layer}': {detail}")]
    UnsupportedEncoding { layer: String, detail: String },
    #[error("layer '{layer}' dimensions/data length {actual} do not match expected {expected}")]
    DimensionMismatch {
        layer: String,
        expected: usize,
        actual: usize,
    },
    #[error("diagonal tile flip bit in layer '{layer}' is not supported by Pendulum")]
    UnsupportedDiagonalFlip { layer: String },
    #[error("tile GID {gid} in layer '{layer}' is invalid or overflows 16-bit local tile ID")]
    TileIdOverflow { layer: String, gid: u32 },
    #[error("visual layer '{layer}' mixes tiles from multiple tilesets")]
    MixedTilesetsInLayer { layer: String },
    #[error("priority layer '{layer}' references missing target visual layer '{target}'")]
    MissingPriorityTargetLayer { layer: String, target: String },
    #[error(
        "priority layer '{layer}' ambiguously matches multiple visual layers '{target}'; use unique layer names or a 'target_layer_id' property"
    )]
    AmbiguousPriorityTargetLayer { layer: String, target: String },
    #[error("missing required property '{property}' in {context}")]
    MissingProperty { context: String, property: String },
    #[error("invalid property '{property}' in {context}: {reason}")]
    InvalidProperty {
        context: String,
        property: String,
        reason: String,
    },
    #[error(
        "object '{object}' in layer '{layer}' is negative or exceeds map bounds {width}x{height}"
    )]
    ObjectOutOfBounds {
        layer: String,
        object: String,
        width: u16,
        height: u16,
    },
    #[error(
        "object '{object}' in layer '{layer}' has off-grid {axis} ({value}px is not a multiple of {tile_size}px)"
    )]
    OffGridObject {
        layer: String,
        object: String,
        axis: String,
        value: f64,
        tile_size: u16,
    },
    #[error("layer '{layer}' has unsupported non-zero tile offset ({offset_x}, {offset_y})")]
    UnsupportedLayerOffset {
        layer: String,
        offset_x: f64,
        offset_y: f64,
    },
    #[error("unsupported Tiled layer type '{layer_type}' on layer '{layer}'")]
    UnsupportedLayerType { layer: String, layer_type: String },
    #[error("layer '{layer}' has unsupported non-default tintcolor '{tintcolor}'")]
    UnsupportedLayerTint { layer: String, tintcolor: String },
    #[error("unsupported object group role '{role}' on layer '{layer}'")]
    UnsupportedObjectGroupRole { layer: String, role: String },
    #[error("object '{object}' in layer '{layer}' uses unsupported geometry: {detail}")]
    UnsupportedObjectGeometry {
        layer: String,
        object: String,
        detail: String,
    },
    #[error("duplicate {role} id '{id}' in objectgroup '{layer}'")]
    DuplicateObjectId {
        layer: String,
        role: String,
        id: String,
    },
    #[error("invalid map definition: {0}")]
    InvalidMapDef(String),
    #[error(
        "external tileset reference '{tileset_source}' is not supported; embed the tileset in Tiled before importing"
    )]
    UnsupportedExternalTileset { tileset_source: String },
    #[error(transparent)]
    MapValidation(#[from] ContentError),
}

/// Top-level Tiled JSON (`.tmj` 1.10) map document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TiledMap {
    #[serde(rename = "type", default = "default_map_type")]
    pub map_type: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_tiledversion")]
    pub tiledversion: String,
    #[serde(default = "default_orientation")]
    pub orientation: String,
    #[serde(default = "default_renderorder")]
    pub renderorder: String,
    #[serde(default = "default_compressionlevel")]
    pub compressionlevel: i32,
    #[serde(default)]
    pub infinite: bool,
    pub width: u32,
    pub height: u32,
    pub tilewidth: u32,
    pub tileheight: u32,
    #[serde(default = "default_next_id")]
    pub nextlayerid: u32,
    #[serde(default = "default_next_id")]
    pub nextobjectid: u32,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub parallaxoriginx: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub parallaxoriginy: f64,
    #[serde(default)]
    pub tilesets: Vec<TiledTileset>,
    #[serde(default)]
    pub layers: Vec<TiledLayer>,
    #[serde(default)]
    pub properties: Vec<TiledProperty>,
}

/// Drawing offset in pixels attached to an inline Tiled tileset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiledTileOffset {
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

/// One animation frame inside a Tiled inline tileset's `tiles` metadata array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiledTileAnimationFrame {
    pub tileid: u32,
    pub duration: u32,
}

/// Per-tile metadata attached inside a Tiled inline tileset (`id` is 0-based local tile ID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiledTileMeta {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub animation: Vec<TiledTileAnimationFrame>,
}

/// Tileset reference entry in a Tiled `.tmj` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TiledTileset {
    pub firstgid: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub tilewidth: u32,
    #[serde(default)]
    pub tileheight: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub margin: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub spacing: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tileoffset: Option<TiledTileOffset>,
    #[serde(default)]
    pub tilecount: u32,
    #[serde(default)]
    pub columns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imagewidth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imageheight: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiles: Vec<TiledTileMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<TiledProperty>,
}

/// Layer entry (`tilelayer`, `objectgroup`, or nested `group`) in a Tiled `.tmj` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TiledLayer {
    #[serde(default)]
    pub id: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub layer_type: String,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default = "default_one_f32")]
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tintcolor: Option<String>,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub offsetx: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub offsety: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallaxx: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallaxy: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<TiledLayerData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<TiledObject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<TiledLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<TiledProperty>,
}

/// Object entry inside a Tiled `objectgroup` layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TiledObject {
    #[serde(default)]
    pub id: u32,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type", alias = "class", default)]
    pub object_type: String,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub rotation: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
    #[serde(default)]
    pub point: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ellipse: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polyline: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<TiledProperty>,
}

const fn default_next_id() -> u32 {
    1
}

const fn default_true() -> bool {
    true
}

const fn default_one_f32() -> f32 {
    1.0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

pub(super) fn prop_color(name: &str, rgba: [u8; 4]) -> TiledProperty {
    TiledProperty {
        name: name.to_string(),
        property_type: "color".to_string(),
        value: serde_json::Value::String(format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            rgba[3], rgba[0], rgba[1], rgba[2]
        )),
    }
}

pub(super) fn parse_tiled_color(
    raw: &str,
    context: &str,
    property: &str,
) -> Result<[u8; 4], TiledError> {
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    if !hex.is_ascii() {
        return Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: property.to_string(),
            reason: format!("invalid hex color '{raw}'"),
        });
    }
    let byte = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&hex[range], 16).map_err(|_| TiledError::InvalidProperty {
            context: context.to_string(),
            property: property.to_string(),
            reason: format!("invalid hex color '{raw}'"),
        })
    };
    match hex.len() {
        6 => Ok([byte(0..2)?, byte(2..4)?, byte(4..6)?, 255]),
        8 => Ok([byte(2..4)?, byte(4..6)?, byte(6..8)?, byte(0..2)?]),
        _ => Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: property.to_string(),
            reason: format!("expected #RRGGBB or #AARRGGBB color, got '{raw}'"),
        }),
    }
}

pub(super) fn blend_name(blend: BlendMode) -> &'static str {
    match blend {
        BlendMode::Normal => "normal",
        BlendMode::Additive => "additive",
        BlendMode::Additive5Bit => "additive_5bit",
        BlendMode::Subtractive => "subtractive",
        BlendMode::AlphaHalf => "alpha_half",
    }
}

pub(super) fn parse_blend(value: &str, context: &str) -> Result<BlendMode, TiledError> {
    match value {
        "normal" => Ok(BlendMode::Normal),
        "additive" => Ok(BlendMode::Additive),
        "additive_5bit" => Ok(BlendMode::Additive5Bit),
        "subtractive" => Ok(BlendMode::Subtractive),
        "alpha_half" => Ok(BlendMode::AlphaHalf),
        other => Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: "blend".to_string(),
            reason: format!("unknown blend mode '{other}'"),
        }),
    }
}

pub(super) fn map_kind_name(kind: MapKind) -> &'static str {
    match kind {
        MapKind::Interior => "interior",
        MapKind::Overworld => "overworld",
    }
}

pub(super) fn parse_map_kind(value: &str, context: &str) -> Result<MapKind, TiledError> {
    match value {
        "interior" => Ok(MapKind::Interior),
        "overworld" => Ok(MapKind::Overworld),
        other => Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: "kind".to_string(),
            reason: format!("unknown map kind '{other}'"),
        }),
    }
}

pub(super) fn spawn_anchor_name(anchor: SpawnAnchor) -> &'static str {
    match anchor {
        SpawnAnchor::Center => "center",
        SpawnAnchor::Origin => "origin",
    }
}

pub(super) fn parse_spawn_anchor(value: &str, context: &str) -> Result<SpawnAnchor, TiledError> {
    match value {
        "center" => Ok(SpawnAnchor::Center),
        "origin" => Ok(SpawnAnchor::Origin),
        other => Err(TiledError::InvalidProperty {
            context: context.to_string(),
            property: "anchor".to_string(),
            reason: format!("unknown spawn anchor '{other}' (expected 'center' or 'origin')"),
        }),
    }
}

fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, TiledError> {
    let text = fs::read_to_string(path).map_err(|source| TiledError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| TiledError::Json {
        path: path.to_path_buf(),
        source,
    })
}

fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), TiledError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| TiledError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let json = serde_json::to_string_pretty(value).map_err(|source| TiledError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    fs::write(path, format!("{json}\n")).map_err(|source| TiledError::Io {
        path: path.to_path_buf(),
        source,
    })
}

pub(super) fn validate_map_id(id: &str) -> Result<(), TiledError> {
    if id.is_empty() || id.trim() != id {
        return Err(TiledError::InvalidProperty {
            context: "map".to_string(),
            property: "id".to_string(),
            reason: "map id must not be empty or contain leading/trailing whitespace".to_string(),
        });
    }
    if id.contains('/') || id.contains('\\') || id.contains('\0') {
        return Err(TiledError::InvalidProperty {
            context: "map".to_string(),
            property: "id".to_string(),
            reason: format!("map id '{id}' must not contain path separators or null bytes"),
        });
    }
    let mut components = Path::new(id).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(TiledError::InvalidProperty {
            context: "map".to_string(),
            property: "id".to_string(),
            reason: format!("map id '{id}' must be a single normal path component"),
        }),
    }
}

/// Exports one `maps/<id>.json` [`MapDef`] file into a Tiled `.tmj` file, returning the map ID.
pub fn export_map_file_to_tmj(input: &Path, output: &Path) -> Result<String, TiledError> {
    let map: MapDef = read_json_file(input)?;
    let mut tiled = map_def_to_tiled(&map)?;
    atlas::materialize_tileset_image(&map, input, output, &mut tiled)?;
    write_json_pretty(output, &tiled)?;
    Ok(map.id)
}

/// Imports one Tiled `.tmj` file into a validated `maps/<id>.json` [`MapDef`] file.
pub fn import_tmj_file_to_map(
    input: &Path,
    output: &Path,
    id_override: Option<&str>,
    name_override: Option<&str>,
) -> Result<MapDef, TiledError> {
    if let Some(id) = id_override {
        validate_map_id(id)?;
    }
    if let Some(name) = name_override
        && name.trim().is_empty()
    {
        return Err(TiledError::InvalidProperty {
            context: "map".to_string(),
            property: "name".to_string(),
            reason: "explicit map name override must not be empty".to_string(),
        });
    }

    let tiled: TiledMap = read_json_file(input)?;
    let stem = input.file_stem().and_then(|s| s.to_str());
    let mut map = tiled_to_map_def_with_defaults(&tiled, id_override.or(stem), name_override)?;
    if let Some(id) = id_override {
        map.id = id.to_string();
    }
    if let Some(name) = name_override {
        map.name = name.to_string();
    }
    validate_map_id(&map.id)?;
    validate_map_bottom_blank_rows(&map)?;
    validate_map_mode7(&map)?;
    validate_map_wind_hazard(&map)?;
    validate_map_hdma(&map)?;
    validate_map_tile_animations(&map)?;
    validate_map_tile_copy(&map)?;
    write_json_pretty(output, &map)?;
    Ok(map)
}

fn collect_sorted_files_with_ext<I>(
    dir: &Path,
    entries: I,
    ext: &str,
) -> Result<Vec<PathBuf>, TiledError>
where
    I: IntoIterator<Item = std::io::Result<PathBuf>>,
{
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|source| TiledError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        if path.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(ext))
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

pub(super) fn sorted_files_with_ext(dir: &Path, ext: &str) -> Result<Vec<PathBuf>, TiledError> {
    let read_dir = fs::read_dir(dir).map_err(|source| TiledError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    collect_sorted_files_with_ext(dir, read_dir.map(|res| res.map(|entry| entry.path())), ext)
}

/// Batch-exports all `.json` maps in `input_dir` to `<stem>.tmj` files inside `output_dir`.
pub fn export_maps_dir_to_tmj(
    input_dir: &Path,
    output_dir: &Path,
) -> Result<Vec<PathBuf>, TiledError> {
    let mut written = Vec::new();
    for path in sorted_files_with_ext(input_dir, "json")? {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("map");
        let out_path = output_dir.join(format!("{stem}.tmj"));
        export_map_file_to_tmj(&path, &out_path)?;
        written.push(out_path);
    }
    Ok(written)
}

/// Batch-imports all `.tmj` files in `input_dir` to `<map.id>.json` files inside `output_dir`.
pub fn import_tmj_dir_to_maps(
    input_dir: &Path,
    output_dir: &Path,
) -> Result<Vec<PathBuf>, TiledError> {
    let mut written = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for path in sorted_files_with_ext(input_dir, "tmj")? {
        let tiled: TiledMap = read_json_file(&path)?;
        let stem = path.file_stem().and_then(|s| s.to_str());
        let map = tiled_to_map_def_with_defaults(&tiled, stem, None)?;
        validate_map_id(&map.id)?;
        if !seen_ids.insert(map.id.clone()) {
            return Err(TiledError::InvalidMapDef(format!(
                "duplicate map id '{}' resolved from '{}' during directory import",
                map.id,
                path.display()
            )));
        }
        let out_path = output_dir.join(format!("{}.json", map.id));
        write_json_pretty(&out_path, &map)?;
        written.push(out_path);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_schema::{
        ActorSpawn, HdmaEffectConfig, HdmaPreset, LandingZone, MapExit, MapLayer, MapSpawn,
        Mode7Config, TileCell, TileZone, WindHazardConfig,
    };

    use crate::{ContentStack, WorldSim};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-tiled-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn sandbox_maps_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox/maps")
    }

    #[test]
    fn roundtrips_all_sandbox_maps_losslessly() {
        let maps_dir = sandbox_maps_dir();
        let map_files = sorted_files_with_ext(&maps_dir, "json").expect("list sandbox maps");
        assert_eq!(map_files.len(), 5, "expected all 5 sandbox maps");

        let mod_dir = temp_dir("sandbox-roundtrip-pack");
        fs::write(
            mod_dir.join("mod.json"),
            r#"{"schema_version":1,"id":"tmj_roundtrip","name":"TMJ Roundtrip","version":"0.1.0","kind":"overlay","requires":{"sandbox":"*"}}"#,
        )
        .unwrap();
        fs::create_dir_all(mod_dir.join("patches/maps")).unwrap();

        for path in &map_files {
            let original: MapDef = read_json_file(path).expect("read sandbox map");
            let tiled = map_def_to_tiled(&original).expect("export to TiledMap");
            let encoded = serde_json::to_string_pretty(&tiled).expect("serialize tmj");
            let decoded: TiledMap = serde_json::from_str(&encoded).expect("deserialize tmj");
            let roundtripped = tiled_to_map_def(&decoded).expect("import from TiledMap");
            assert_eq!(
                roundtripped, original,
                "lossless round-trip failed for {}",
                original.id
            );

            let out_map = mod_dir.join(format!("patches/maps/{}.json", roundtripped.id));
            write_json_pretty(&out_map, &roundtripped).unwrap();
        }

        let sandbox_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&sandbox_dir, &mod_dir]).expect("mount roundtrip stack");
        let db = stack.load_database().expect("validate roundtrip database");
        let _sim = WorldSim::new(db).expect("boot sim with roundtripped maps");

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn roundtrips_full_feature_map_with_palettes_flips_priority_parallax_mode7_wind_and_hdma() {
        let w = 4u16;
        let h = 4u16;
        let mut bg2_tiles = vec![TileCell::default(); usize::from(w * h)];
        for (idx, cell) in bg2_tiles.iter_mut().enumerate() {
            cell.tile = (idx as u16) + 1;
            cell.palette = (idx % 8) as u8;
            cell.flip_x = idx % 2 == 1;
            cell.flip_y = idx % 3 == 0;
        }
        let mut bg1_tiles = vec![TileCell::default(); usize::from(w * h)];
        bg1_tiles[1] = TileCell {
            tile: 12,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority: true,
        };
        bg1_tiles[6] = TileCell {
            tile: 25,
            palette: 7,
            flip_x: true,
            flip_y: true,
            high_priority: true,
        };
        bg1_tiles[10] = TileCell {
            tile: 3,
            palette: 4,
            flip_x: true,
            flip_y: false,
            high_priority: false,
        };

        let bg3_tiles = vec![
            TileCell {
                tile: 40,
                palette: 2,
                flip_x: false,
                flip_y: true,
                high_priority: false,
            };
            usize::from(w * h)
        ];

        let mut collision = vec![false; usize::from(w * h)];
        collision[0] = true;
        collision[15] = true;

        let map = MapDef {
            id: "full_feature_world".to_string(),
            name: "Full Feature World".to_string(),
            width: w,
            height: h,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: Some("era.clockwork_present".to_string()),
            mode7: Some(Mode7Config {
                horizon_fraction: 0.35,
                focal_length: 1.25,
                cruise_altitude_px: 48.0,
                wrap_edges: false,
                sky_top: [10, 20, 60, 255],
                sky_horizon: [120, 180, 220, 255],
                fog_strength: 0.4,
                vehicle_spawn: Some([2, 2]),
                vehicle_name: Some("Epoch Wing".to_string()),
                landing_zones: vec![LandingZone {
                    id: "lz_north".to_string(),
                    tile_x: 1,
                    tile_y: 0,
                    width: 2,
                    height: 1,
                }],
                landable: Vec::new(),
            }),
            wind_hazard: Some(WindHazardConfig {
                calm_ticks: 90,
                warning_ticks: 30,
                gust_ticks: 60,
                push_x_subpx: -12,
                push_y_subpx: 24,
                calm_flag: Some("gale_ridge_calmed".to_string()),
                shelter_zones: vec![TileZone {
                    id: "alcove".to_string(),
                    tile_x: 2,
                    tile_y: 2,
                    width: 1,
                    height: 1,
                }],
                slip_zones: vec![TileZone {
                    id: "ledge".to_string(),
                    tile_x: 0,
                    tile_y: 3,
                    width: 4,
                    height: 1,
                }],
                slip_reset_spawn: Some("start".to_string()),
                slip_reset_map: None,
            }),
            hdma: Some(HdmaEffectConfig {
                preset: HdmaPreset::WaterShimmer,
                wave_amplitude_px: 2.5,
                wave_frequency: 4.5,
                wave_speed: 3.0,
                top_tint: [30, 80, 190, 255],
                bottom_tint: [12, 32, 96, 255],
                tint_strength: 0.25,
                window_radius: 0.5,
                window_softness: 0.12,
            }),
            tileset: Some("overworld_main".to_string()),
            palette: Some("sandbox_overworld".to_string()),
            music: Some("square_theme".to_string()),
            script: Some("full_feature_script".to_string()),
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg2".to_string(),
                    z_order: -5,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: bg2_tiles,
                },
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 10,
                    tileset: Some("bridges_2bpp".to_string()),
                    tileset_bpp: None,
                    blend: BlendMode::AlphaHalf,
                    opacity: 0.875,
                    parallax_x: 1.25,
                    parallax_y: 0.75,
                    overlay: None,
                    tiles: bg1_tiles,
                },
                MapLayer {
                    name: "bg3".to_string(),
                    z_order: 20,
                    tileset: Some("fog_2bpp".to_string()),
                    tileset_bpp: Some(2),
                    blend: BlendMode::Additive,
                    opacity: 0.5,
                    parallax_x: 0.5,
                    parallax_y: 0.5,
                    overlay: None,
                    tiles: bg3_tiles,
                },
                MapLayer {
                    name: "bg_shadow".to_string(),
                    z_order: 25,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Subtractive,
                    opacity: 0.35,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![TileCell::default(); usize::from(w * h)],
                },
            ],
            collision,
            spawns: vec![MapSpawn {
                id: "start".to_string(),
                tile_x: 1,
                tile_y: 1,
                facing: "up".to_string(),
                anchor: SpawnAnchor::Center,
            }],
            exits: vec![MapExit {
                id: "south_gate".to_string(),
                tile_x: 1,
                tile_y: 3,
                width: 2,
                height: 1,
                target_map: "clockwork_square".to_string(),
                target_spawn: "default".to_string(),
            }],
            actors: vec![ActorSpawn {
                id: "watchman".to_string(),
                name: "Gate Watchman".to_string(),
                sprite: "sprites/warden".to_string(),
                tile_x: 2,
                tile_y: 1,
                solid: false,
                tint: [88, 177, 240, 200],
            }],
        };

        let tiled = map_def_to_tiled(&map).expect("export full feature map");
        assert_eq!(
            tiled.tilesets.len(),
            3,
            "expected primary + 2 override tilesets"
        );
        assert_eq!(tiled.tilesets[0].name, "overworld_main");
        assert_eq!(tiled.tilesets[1].name, "bridges_2bpp");
        assert_eq!(tiled.tilesets[2].name, "fog_2bpp");
        let ts1_start = tiled.tilesets[1].firstgid;
        let ts1_end = ts1_start + tiled.tilesets[1].tilecount;
        let ts2_start = tiled.tilesets[2].firstgid;
        let ts2_end = ts2_start + tiled.tilesets[2].tilecount;
        assert!(ts1_start > 1 && ts2_start >= ts1_end);
        let check_layer_gid_range = |layer_name: &str, start: u32, end: u32| {
            let layer = tiled
                .layers
                .iter()
                .find(|l| l.name == layer_name)
                .expect(layer_name);
            let Some(TiledLayerData::Array(gids)) = &layer.data else {
                panic!("expected array data for {layer_name}");
            };
            for &raw in gids {
                let gid = raw & !TILED_FLIP_ALL;
                if gid != 0 {
                    assert!(
                        (start..end).contains(&gid),
                        "layer '{layer_name}' gid {gid} outside {start}..{end}"
                    );
                }
            }
        };
        check_layer_gid_range("bg1", ts1_start, ts1_end);
        check_layer_gid_range("bg1:priority", ts1_start, ts1_end);
        check_layer_gid_range("bg3", ts2_start, ts2_end);
        let json = serde_json::to_string_pretty(&tiled).unwrap();
        let parsed: TiledMap = serde_json::from_str(&json).unwrap();
        let back = tiled_to_map_def(&parsed).expect("import full feature map");
        assert_eq!(back, map);
    }

    #[test]
    fn imports_hand_authored_tiled_map_with_groups_tile_objects_and_multi_tilesets() {
        let tmj = r##"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 3,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "ground_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 256, "columns": 16 },
            { "firstgid": 257, "name": "canopy_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 64, "columns": 8 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "WorldGroup",
              "type": "group",
              "layers": [
                {
                  "id": 2,
                  "name": "bg2",
                  "type": "tilelayer",
                  "width": 4,
                  "height": 3,
                  "data": [1, 2, 0, 0, 3, 4, 0, 0, 0, 0, 0, 0]
                },
                {
                  "id": 3,
                  "name": "canopy",
                  "type": "tilelayer",
                  "width": 4,
                  "height": 3,
                  "data": [0, 0, 258, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                  "properties": [
                    { "name": "high_priority", "type": "bool", "value": true },
                    { "name": "z_order", "type": "int", "value": 15 }
                  ]
                }
              ]
            },
            {
              "id": 4,
              "name": "spawns",
              "type": "objectgroup",
              "objects": [
                { "id": 1, "name": "entry", "x": 16, "y": 32, "point": true }
              ]
            },
            {
              "id": 5,
              "name": "actors",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 2,
                  "name": "Clockwork Clerk",
                  "class": "npc",
                  "x": 32,
                  "y": 32,
                  "width": 16,
                  "height": 16,
                  "gid": 259,
                  "properties": [
                    { "name": "id", "type": "string", "value": "clerk" },
                    { "name": "sprite", "type": "string", "value": "sprites/clerk" },
                    { "name": "tint", "type": "color", "value": "#336699" }
                  ]
                }
              ]
            }
          ]
        }"##;

        let parsed: TiledMap = serde_json::from_str(tmj).expect("parse hand-authored tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("market_hall"), Some("Market Hall"))
            .expect("import hand-authored tmj");

        assert_eq!(map.id, "market_hall");
        assert_eq!(map.name, "Market Hall");
        assert_eq!(map.tileset.as_deref(), Some("ground_tiles"));
        assert_eq!(map.collision, vec![false; 12]);
        assert_eq!(map.layers.len(), 2);
        assert_eq!(map.layers[0].tileset, None);
        assert_eq!(map.layers[0].z_order, 0);
        assert_eq!(map.layers[1].name, "canopy");
        assert_eq!(map.layers[1].z_order, 15);
        assert_eq!(map.layers[1].tileset.as_deref(), Some("canopy_tiles"));
        assert_eq!(map.layers[1].tiles[2].tile, 2);
        assert!(map.layers[1].tiles[2].high_priority);
        assert_eq!(map.spawns[0].id, "entry");
        assert_eq!((map.spawns[0].tile_x, map.spawns[0].tile_y), (1, 2));
        assert_eq!(map.actors[0].id, "clerk");
        assert_eq!(map.actors[0].name, "Clockwork Clerk");
        // Tile object bottom-left y=32, height=16 -> top_y=16 -> tile_y=1.
        assert_eq!((map.actors[0].tile_x, map.actors[0].tile_y), (2, 1));
        assert_eq!(map.actors[0].tint, [0x33, 0x66, 0x99, 0xFF]);
    }

    #[test]
    fn rejects_invalid_tiled_maps_with_actionable_errors() {
        let base_map = MapDef {
            id: "valid".to_string(),
            name: "Valid".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![TileCell::default(); 4],
            }],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let valid_tmj = map_def_to_tiled(&base_map).unwrap();

        let mut inf = valid_tmj.clone();
        inf.infinite = true;
        assert!(matches!(
            tiled_to_map_def(&inf),
            Err(TiledError::UnsupportedInfiniteMap)
        ));

        let mut iso = valid_tmj.clone();
        iso.orientation = "isometric".to_string();
        assert!(matches!(
            tiled_to_map_def(&iso),
            Err(TiledError::UnsupportedOrientation(_))
        ));

        let mut nonsq = valid_tmj.clone();
        nonsq.tileheight = 32;
        assert!(matches!(
            tiled_to_map_def(&nonsq),
            Err(TiledError::NonSquareTiles { .. })
        ));

        let mut b64 = valid_tmj.clone();
        b64.layers[0].encoding = Some("base64".to_string());
        assert!(matches!(
            tiled_to_map_def(&b64),
            Err(TiledError::UnsupportedEncoding { .. })
        ));

        let mut diag = valid_tmj.clone();
        diag.layers[0].data = Some(TiledLayerData::Array(vec![TILED_FLIP_D | 1, 0, 0, 0]));
        assert!(matches!(
            tiled_to_map_def(&diag),
            Err(TiledError::UnsupportedDiagonalFlip { .. })
        ));

        let mut mixed = valid_tmj.clone();
        mixed.tilesets.push(TiledTileset {
            firstgid: 10,
            name: "second".to_string(),
            source: None,
            tilewidth: 16,
            tileheight: 16,
            margin: 0,
            spacing: 0,
            tileoffset: None,
            tilecount: 10,
            columns: 5,
            image: None,
            imagewidth: None,
            imageheight: None,
            tiles: Vec::new(),
            properties: Vec::new(),
        });
        mixed.layers[0].data = Some(TiledLayerData::Array(vec![1, 10, 0, 0]));
        assert!(matches!(
            tiled_to_map_def(&mixed),
            Err(TiledError::MixedTilesetsInLayer { .. })
        ));

        let mut orphan_prio = valid_tmj.clone();
        orphan_prio.layers.push(TiledLayer {
            id: 99,
            name: "ghost:priority".to_string(),
            layer_type: "tilelayer".to_string(),
            visible: true,
            opacity: 1.0,
            tintcolor: None,
            x: 0,
            y: 0,
            offsetx: 0.0,
            offsety: 0.0,
            width: Some(2),
            height: Some(2),
            parallaxx: None,
            parallaxy: None,
            encoding: None,
            compression: None,
            data: Some(TiledLayerData::Array(vec![0, 0, 0, 0])),
            objects: Vec::new(),
            layers: Vec::new(),
            properties: Vec::new(),
        });
        assert!(matches!(
            tiled_to_map_def(&orphan_prio),
            Err(TiledError::MissingPriorityTargetLayer { .. })
        ));

        let mut oob = valid_tmj.clone();
        oob.layers[2].objects.push(TiledObject {
            id: 50,
            name: "outside".to_string(),
            object_type: "spawn".to_string(),
            x: 64.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
            gid: None,
            point: false,
            rotation: 0.0,
            ellipse: false,
            polygon: None,
            polyline: None,
            text: None,
            template: None,
            visible: true,
            properties: Vec::new(),
        });
        assert!(matches!(
            tiled_to_map_def(&oob),
            Err(TiledError::ObjectOutOfBounds { .. })
        ));

        let mut bad_tint = valid_tmj.clone();
        bad_tint.layers[4].objects.push(TiledObject {
            id: 51,
            name: "npc".to_string(),
            object_type: "actor".to_string(),
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
            gid: None,
            point: false,
            rotation: 0.0,
            ellipse: false,
            polygon: None,
            polyline: None,
            text: None,
            template: None,
            visible: true,
            properties: vec![
                prop_str("sprite", "sprites/npc"),
                prop_str("tint", "#äöü123"),
            ],
        });
        assert!(matches!(
            tiled_to_map_def(&bad_tint),
            Err(TiledError::InvalidProperty { .. })
        ));

        let mut bad_hdma = valid_tmj;
        bad_hdma.properties.push(prop_str(
            "hdma_json",
            r#"{"preset":"heat_wave","wave_amplitude_px":99.0}"#,
        ));
        assert!(matches!(
            tiled_to_map_def(&bad_hdma),
            Err(TiledError::MapValidation(
                ContentError::InvalidHdmaConfig { .. }
            ))
        ));

        // Duplicate map ID across two .tmj files must fail instead of silently overwriting.
        let dup_dir = temp_dir("dup-id");
        let tmj_in = dup_dir.join("in");
        let maps_out = dup_dir.join("out");
        let src_valid = sandbox_maps_dir().join("clockwork_square.json");
        export_map_file_to_tmj(&src_valid, &tmj_in.join("a.tmj")).unwrap();
        export_map_file_to_tmj(&src_valid, &tmj_in.join("b.tmj")).unwrap();
        assert!(matches!(
            import_tmj_dir_to_maps(&tmj_in, &maps_out),
            Err(TiledError::InvalidMapDef(_))
        ));
        let _ = fs::remove_dir_all(&dup_dir);
    }

    #[test]
    fn batch_directory_export_and_import_roundtrips_sandbox_maps_on_disk() {
        let sandbox_maps = sandbox_maps_dir();
        let root = temp_dir("batch-dir");
        let tmj_dir = root.join("tmj");
        let reimported_dir = root.join("maps");

        let exported =
            export_maps_dir_to_tmj(&sandbox_maps, &tmj_dir).expect("batch export sandbox maps");
        assert_eq!(exported.len(), 5);

        let imported =
            import_tmj_dir_to_maps(&tmj_dir, &reimported_dir).expect("batch import tmj maps");
        assert_eq!(imported.len(), 5);

        for orig_path in sorted_files_with_ext(&sandbox_maps, "json").unwrap() {
            let orig: MapDef = read_json_file(&orig_path).unwrap();
            let round: MapDef =
                read_json_file(&reimported_dir.join(format!("{}.json", orig.id))).unwrap();
            assert_eq!(round, orig);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn imports_csv_encoded_string_tile_layers_and_rejects_base64_string_data() {
        let csv_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "encoding": "csv",
              "data": "1, 2,\n3, 0"
            },
            {
              "id": 2,
              "name": "bg2:priority",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "encoding": "csv",
              "data": "0, 0,\n0, 4"
            },
            {
              "id": 3,
              "name": "collision",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "encoding": "csv",
              "data": "1, 0,\n0, 1"
            }
          ]
        }"#;

        let parsed: TiledMap = serde_json::from_str(csv_tmj).expect("parse csv tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("csv_room"), None)
            .expect("import csv-encoded tile layers");
        assert_eq!(map.layers[0].tiles[0].tile, 1);
        assert_eq!(map.layers[0].tiles[1].tile, 2);
        assert_eq!(map.layers[0].tiles[2].tile, 3);
        assert_eq!(map.layers[0].tiles[3].tile, 4);
        assert!(map.layers[0].tiles[3].high_priority);
        assert_eq!(map.collision, vec![true, false, false, true]);

        let b64_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "encoding": "base64",
              "data": "AQAAAAAAAAA="
            }
          ]
        }"#;
        let b64_parsed: TiledMap = serde_json::from_str(b64_tmj).expect("parse base64 tmj wrapper");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&b64_parsed, Some("b64_room"), None),
            Err(TiledError::UnsupportedEncoding { .. })
        ));
    }

    #[test]
    fn exported_tmj_populates_renderable_tileset_image_and_writes_valid_png_atlas() {
        let root = temp_dir("renderable-atlas");
        let tmj_path = root.join("clockwork_square.tmj");
        let src = sandbox_maps_dir().join("clockwork_square.json");
        export_map_file_to_tmj(&src, &tmj_path).expect("export clockwork_square");

        let exported: TiledMap = read_json_file(&tmj_path).expect("read exported tmj");
        let ts = &exported.tilesets[0];
        let rel_img = ts
            .image
            .as_deref()
            .expect("exported tileset must reference a renderable image");
        assert!(!rel_img.is_empty());

        let png_path = tmj_path.parent().expect("tmj parent").join(rel_img);
        let bytes = fs::read(&png_path).expect("atlas PNG file must exist next to exported .tmj");
        assert!(
            bytes.len() > 33 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR"
        );
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        let expected_rows = ts.tilecount.div_ceil(ts.columns.max(1));
        assert_eq!(w, ts.columns * ts.tilewidth);
        assert_eq!(h, expected_rows * ts.tileheight);
        assert_eq!(ts.imagewidth, Some(w));
        assert_eq!(ts.imageheight, Some(h));

        // Pack with an explicit tileset PNG copies that real sheet cleanly and matches its dimensions.
        let fake_pack = root.join("pack");
        fs::create_dir_all(fake_pack.join("maps")).unwrap();
        fs::create_dir_all(fake_pack.join("tilesets")).unwrap();
        let (_, _, sheet_rgba) = atlas::render_palette_atlas_rgba(16, 4, 2, None).unwrap();
        let sheet_png = atlas::encode_rgba_png(32, 32, &sheet_rgba).unwrap();
        fs::write(fake_pack.join("tilesets/custom_sheet.png"), &sheet_png).unwrap();

        let mut custom_map: MapDef = read_json_file(&src).unwrap();
        custom_map.id = "custom_sheet_map".to_string();
        custom_map.tileset = Some("custom_sheet".to_string());
        for cell in &mut custom_map.layers[0].tiles {
            if cell.tile > 4 {
                cell.tile = 4;
            }
        }
        custom_map.layers.truncate(1);
        let custom_src = fake_pack.join("maps/custom_sheet_map.json");
        write_json_pretty(&custom_src, &custom_map).unwrap();
        let custom_tmj_path = root.join("custom_sheet_map.tmj");
        export_map_file_to_tmj(&custom_src, &custom_tmj_path).expect("export map with custom png");
        let custom_exported: TiledMap = read_json_file(&custom_tmj_path).unwrap();
        assert_eq!(custom_exported.tilesets[0].imagewidth, Some(32));
        assert_eq!(custom_exported.tilesets[0].imageheight, Some(32));
        assert_eq!(custom_exported.tilesets[0].columns, 2);
        assert_eq!(custom_exported.tilesets[0].tilecount, 4);
        let copied =
            fs::read(root.join(custom_exported.tilesets[0].image.as_deref().unwrap())).unwrap();
        assert_eq!(copied, sheet_png);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_and_absolute_map_ids() {
        let root = temp_dir("path-traversal");
        let tmj_in = root.join("tmj");
        let maps_out = root.join("maps");
        fs::create_dir_all(&tmj_in).unwrap();
        fs::create_dir_all(&maps_out).unwrap();

        let src = sandbox_maps_dir().join("clockwork_square.json");
        let orig: MapDef = read_json_file(&src).unwrap();
        let mut base_tmj = map_def_to_tiled(&orig).unwrap();

        for bad_id in ["../escape", "/tmp/evil", "sub/dir", "sub\\dir", "..", "."] {
            for prop in &mut base_tmj.properties {
                if prop.name == "id" {
                    prop.value = serde_json::Value::String(bad_id.to_string());
                }
            }
            let err = tiled_to_map_def(&base_tmj)
                .expect_err(&format!("unsafe map id '{bad_id}' must be rejected"));
            assert!(
                matches!(err, TiledError::InvalidProperty { ref property, .. } if property == "id"),
                "unexpected error for '{bad_id}': {err:?}"
            );
        }

        // Batch directory import must reject traversal IDs without writing outside maps_out.
        for prop in &mut base_tmj.properties {
            if prop.name == "id" {
                prop.value = serde_json::Value::String("../outside".to_string());
            }
        }
        write_json_pretty(&tmj_in.join("bad.tmj"), &base_tmj).unwrap();
        assert!(import_tmj_dir_to_maps(&tmj_in, &maps_out).is_err());
        assert!(
            !root.join("outside.json").exists(),
            "directory import must never write files outside output_dir"
        );

        // Single-file import must also reject unsafe --id override.
        let valid_tmj_path = root.join("valid.tmj");
        export_map_file_to_tmj(&src, &valid_tmj_path).unwrap();
        assert!(
            import_tmj_file_to_map(
                &valid_tmj_path,
                &maps_out.join("safe.json"),
                Some("../evil"),
                None,
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn handles_group_layer_offsets_for_objects_and_rejects_shifted_tilelayers() {
        let obj_offset_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 4,
              "height": 4,
              "data": [1,1,1,1, 1,1,1,1, 1,1,1,1, 1,1,1,1]
            },
            {
              "id": 2,
              "name": "OffsetGroup",
              "type": "group",
              "offsetx": 16.0,
              "offsety": 16.0,
              "layers": [
                {
                  "id": 3,
                  "name": "spawns",
                  "type": "objectgroup",
                  "objects": [
                    { "id": 10, "name": "entry", "x": 16.0, "y": 0.0, "point": true }
                  ]
                }
              ]
            }
          ]
        }"#;
        let parsed: TiledMap =
            serde_json::from_str(obj_offset_tmj).expect("parse group offset tmj");
        let imported = tiled_to_map_def_with_defaults(&parsed, Some("offset_room"), None)
            .expect("import group-offset objectgroup");
        assert_eq!(imported.spawns[0].tile_x, 2);
        assert_eq!(imported.spawns[0].tile_y, 1);

        let tile_offset_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "ShiftedGroup",
              "type": "group",
              "offsetx": 16.0,
              "offsety": 0.0,
              "layers": [
                {
                  "id": 2,
                  "name": "bg2",
                  "type": "tilelayer",
                  "width": 2,
                  "height": 2,
                  "data": [1, 1, 1, 1]
                }
              ]
            }
          ]
        }"#;
        let shifted_parsed: TiledMap =
            serde_json::from_str(tile_offset_tmj).expect("parse shifted tilegroup");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&shifted_parsed, Some("shifted_room"), None),
                Err(TiledError::UnsupportedLayerOffset { .. })
            ),
            "non-zero offset on a tilelayer must be rejected"
        );
    }

    #[test]
    fn carries_group_opacity_and_parallax_into_child_tilelayers() {
        let nested_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "OuterGroup",
              "type": "group",
              "opacity": 0.5,
              "parallaxx": 0.5,
              "parallaxy": 0.8,
              "layers": [
                {
                  "id": 2,
                  "name": "InnerGroup",
                  "type": "group",
                  "opacity": 0.8,
                  "parallaxx": 0.5,
                  "parallaxy": 1.0,
                  "layers": [
                    {
                      "id": 3,
                      "name": "bg3",
                      "type": "tilelayer",
                      "width": 2,
                      "height": 2,
                      "opacity": 0.5,
                      "parallaxx": 0.5,
                      "parallaxy": 0.5,
                      "data": [1, 1, 1, 1]
                    }
                  ]
                }
              ]
            }
          ]
        }"#;

        let parsed: TiledMap = serde_json::from_str(nested_tmj).expect("parse nested group tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("parallax_room"), None)
            .expect("import nested group opacity & parallax");
        let layer = &map.layers[0];
        assert!((layer.opacity - 0.2).abs() < 1e-5, "got {}", layer.opacity);
        assert!(
            (layer.parallax_x - 0.125).abs() < 1e-5,
            "got {}",
            layer.parallax_x
        );
        assert!(
            (layer.parallax_y - 0.4).abs() < 1e-5,
            "got {}",
            layer.parallax_y
        );

        let mut bad_opacity = parsed.clone();
        bad_opacity.layers[0].opacity = 1.5;
        assert!(matches!(
            tiled_to_map_def_with_defaults(&bad_opacity, Some("bad_op"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "opacity"
        ));

        let mut bad_parallax = parsed;
        bad_parallax.layers[0].parallaxx = Some(f32::INFINITY);
        // Note JSON/runtime construction could provide non-finite values programmatically.
        assert!(matches!(
            tiled_to_map_def_with_defaults(&bad_parallax, Some("bad_px"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "parallax"
        ));
    }

    #[test]
    fn exports_multi_tileset_map_with_separate_materialized_atlases_and_gid_rebasing() {
        let root = temp_dir("multi-tileset-atlas");
        let pack_dir = root.join("pack");
        let out_dir = root.join("out");
        fs::create_dir_all(pack_dir.join("maps")).unwrap();
        fs::create_dir_all(pack_dir.join("tilesets")).unwrap();

        let (_, _, main_rgba) = atlas::render_palette_atlas_rgba(16, 16, 4, None).unwrap();
        let main_png = atlas::encode_rgba_png(64, 64, &main_rgba).unwrap();
        fs::write(pack_dir.join("tilesets/main_sheet.png"), &main_png).unwrap();

        let (_, _, overlay_rgba) = atlas::render_palette_atlas_rgba(16, 4, 2, None).unwrap();
        let overlay_png = atlas::encode_rgba_png(32, 32, &overlay_rgba).unwrap();
        fs::write(pack_dir.join("tilesets/overlay_sheet.png"), &overlay_png).unwrap();

        let map = MapDef {
            id: "multi_sheet_map".to_string(),
            name: "Multi Sheet Map".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("main_sheet".to_string()),
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg2".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 2,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 10,
                    tileset: Some("overlay_sheet".to_string()),
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 3,
                            flip_x: true,
                            ..TileCell::default()
                        },
                        TileCell {
                            tile: 4,
                            high_priority: true,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
            ],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let map_path = pack_dir.join("maps/multi_sheet_map.json");
        assert!(matches!(
            atlas::render_palette_atlas_rgba(32768, 1, 1, None),
            Err(TiledError::InvalidMapDef(_))
        ));
        write_json_pretty(&map_path, &map).unwrap();
        let tmj_path = out_dir.join("multi_sheet_map.tmj");
        export_map_file_to_tmj(&map_path, &tmj_path).expect("export multi-tileset map");

        let exported: TiledMap = read_json_file(&tmj_path).expect("read multi-tileset tmj");
        assert_eq!(exported.tilesets.len(), 2);
        assert_eq!(exported.tilesets[0].firstgid, 1);
        assert_eq!(exported.tilesets[0].tilecount, 16);
        assert_eq!(exported.tilesets[1].firstgid, 17);
        assert_eq!(exported.tilesets[1].tilecount, 4);

        let png0 = fs::read(out_dir.join(exported.tilesets[0].image.as_deref().unwrap())).unwrap();
        let png1 = fs::read(out_dir.join(exported.tilesets[1].image.as_deref().unwrap())).unwrap();
        assert_eq!(png0, main_png);
        assert_eq!(png1, overlay_png);

        let bg1 = exported.layers.iter().find(|l| l.name == "bg1").unwrap();
        let Some(TiledLayerData::Array(bg1_gids)) = &bg1.data else {
            panic!("expected bg1 array data");
        };
        assert_eq!(bg1_gids[0], TILED_FLIP_H | 19);

        let bg1_prio = exported
            .layers
            .iter()
            .find(|l| l.name == "bg1:priority")
            .unwrap();
        let Some(TiledLayerData::Array(prio_gids)) = &bg1_prio.data else {
            panic!("expected bg1:priority array data");
        };
        assert_eq!(prio_gids[1], 20);

        let roundtripped = tiled_to_map_def(&exported).expect("re-import multi-tileset tmj");
        assert_eq!(roundtripped, map);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_external_tsx_tileset_references() {
        let external_primary_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "source": "ground_tiles.tsx" }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "data": [1, 2, 0, 0]
            }
          ]
        }"#;
        let parsed_primary: TiledMap =
            serde_json::from_str(external_primary_tmj).expect("parse external primary tmj");
        let err_primary = tiled_to_map_def_with_defaults(&parsed_primary, Some("ext_room"), None)
            .expect_err("external primary TSX tileset must be rejected");
        assert!(
            matches!(
                err_primary,
                TiledError::UnsupportedExternalTileset { ref tileset_source }
                    if tileset_source == "ground_tiles.tsx"
            ),
            "unexpected error for external primary TSX: {err_primary:?}"
        );

        let external_secondary_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "inline_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 },
            { "firstgid": 17, "source": "overlay.tsj" }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0]
            }
          ]
        }"#;
        let parsed_secondary: TiledMap =
            serde_json::from_str(external_secondary_tmj).expect("parse external secondary tmj");
        let err_secondary =
            tiled_to_map_def_with_defaults(&parsed_secondary, Some("ext_sec_room"), None)
                .expect_err("external secondary TSJ tileset must be rejected");
        assert!(
            matches!(
                err_secondary,
                TiledError::UnsupportedExternalTileset { ref tileset_source }
                    if tileset_source == "overlay.tsj"
            ),
            "unexpected error for external secondary TSJ: {err_secondary:?}"
        );
    }

    #[test]
    fn skips_hidden_visual_layers_and_hidden_groups_while_keeping_collision() {
        let tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "visible": true,
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0]
            },
            {
              "id": 2,
              "name": "draft_bg",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [2, 2, 2, 2]
            },
            {
              "id": 3,
              "name": "HiddenGroup",
              "type": "group",
              "visible": false,
              "layers": [
                {
                  "id": 4,
                  "name": "group_child",
                  "type": "tilelayer",
                  "visible": true,
                  "width": 2,
                  "height": 2,
                  "data": [3, 3, 3, 3]
                },
                {
                  "id": 5,
                  "name": "group_child:priority",
                  "type": "tilelayer",
                  "visible": true,
                  "width": 2,
                  "height": 2,
                  "data": [4, 0, 0, 0]
                }
              ]
            },
            {
              "id": 6,
              "name": "bg2:priority",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [5, 0, 0, 0]
            },
            {
              "id": 7,
              "name": "collision",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0]
            }
          ]
        }"#;
        let parsed: TiledMap = serde_json::from_str(tmj).expect("parse hidden layers tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("hidden_room"), None)
            .expect("import map with hidden visual layers");
        assert_eq!(map.layers.len(), 1);
        assert_eq!(map.layers[0].name, "bg2");
        assert_eq!(map.layers[0].tiles[0].tile, 1);
        assert!(!map.layers[0].tiles[0].high_priority);
        assert_eq!(map.collision, vec![true, false, false, false]);

        let orphan_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg1",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0]
            },
            {
              "id": 2,
              "name": "bg1:priority",
              "type": "tilelayer",
              "visible": true,
              "width": 2,
              "height": 2,
              "data": [2, 0, 0, 0]
            }
          ]
        }"#;
        let parsed_orphan: TiledMap = serde_json::from_str(orphan_tmj).expect("parse orphan tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&parsed_orphan, Some("orphan_prio_room"), None),
            Err(TiledError::MissingPriorityTargetLayer { .. })
        ));
    }

    #[test]
    fn rejects_oversized_procedural_atlas_without_panicking_or_overflowing() {
        let root = temp_dir("oversized-atlas");
        let map_path = root.join("huge.json");
        let tmj_path = root.join("huge.tmj");
        let map = MapDef {
            id: "huge".to_string(),
            name: "Huge".to_string(),
            width: 1,
            height: 1,
            tile_size: 32768,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![TileCell {
                    tile: 1,
                    ..TileCell::default()
                }],
            }],
            collision: vec![false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        assert!(matches!(
            atlas::render_palette_atlas_rgba(32768, 1, 1, None),
            Err(TiledError::InvalidMapDef(_))
        ));
        write_json_pretty(&map_path, &map).unwrap();
        let res = export_map_file_to_tmj(&map_path, &tmj_path);
        assert!(
            matches!(res, Err(TiledError::InvalidMapDef(_))),
            "expected InvalidMapDef for oversized atlas, got {res:?}"
        );
        assert!(!tmj_path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn roundtrips_duplicate_visual_layer_names_with_priority_and_rejects_ambiguous_name_pairing() {
        let map = MapDef {
            id: "dup_layer_names".to_string(),
            name: "Duplicate Layer Names".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 10,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 5,
                            high_priority: true,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "bg1".to_string(),
                    z_order: 15,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell {
                            tile: 2,
                            high_priority: false,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
            ],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let tiled = map_def_to_tiled(&map).expect("export duplicate layer names map");
        let back = tiled_to_map_def(&tiled).expect("re-import duplicate layer names map");
        assert_eq!(back, map);

        let ambiguous_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 }
          ],
          "layers": [
            { "id": 1, "name": "bg1", "type": "tilelayer", "width": 2, "height": 2, "data": [1, 0, 0, 0] },
            { "id": 2, "name": "bg1", "type": "tilelayer", "width": 2, "height": 2, "data": [0, 2, 0, 0] },
            { "id": 3, "name": "bg1:priority", "type": "tilelayer", "width": 2, "height": 2, "data": [0, 0, 3, 0] }
          ]
        }"#;
        let parsed: TiledMap = serde_json::from_str(ambiguous_tmj).expect("parse ambiguous tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed, Some("ambig"), None),
                Err(TiledError::AmbiguousPriorityTargetLayer { .. })
            ),
            "ambiguous name-only priority pairing must be rejected"
        );
    }

    #[test]
    fn bounds_map_cell_count_and_csv_preallocation_for_oversized_dimensions() {
        let huge_empty_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4096,
          "height": 4096,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": []
        }"#;
        let parsed: TiledMap =
            serde_json::from_str(huge_empty_tmj).expect("parse oversized empty tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed, Some("huge_empty"), None),
                Err(TiledError::InvalidMapHeader(_))
            ),
            "4096x4096 map must exceed MAX_MAP_CELLS"
        );

        let huge_csv_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 65535,
          "height": 65535,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 65535,
              "height": 65535,
              "encoding": "csv",
              "data": "1,2,3"
            }
          ]
        }"#;
        let huge_csv: TiledMap = serde_json::from_str(huge_csv_tmj).expect("parse 65535 csv tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&huge_csv, Some("huge_csv"), None),
            Err(TiledError::InvalidMapHeader(_))
        ));
        assert!(matches!(
            import::check_tilelayer_data(&huge_csv.layers[0], 65535, 65535),
            Err(TiledError::DimensionMismatch {
                expected: 4_294_836_225,
                actual: 3,
                ..
            })
        ));

        let within_cap_short_csv_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2048,
          "height": 2048,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "width": 2048,
              "height": 2048,
              "encoding": "csv",
              "data": "1,2,3"
            }
          ]
        }"#;
        let short_csv: TiledMap =
            serde_json::from_str(within_cap_short_csv_tmj).expect("parse 2048 short csv tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&short_csv, Some("short_csv"), None),
            Err(TiledError::DimensionMismatch {
                expected: 4_194_304,
                actual: 3,
                ..
            })
        ));
    }

    #[test]
    fn exports_layers_ordered_by_z_order_matching_ppu() {
        let make_layer = |name: &str, z_order: i16| MapLayer {
            name: name.to_string(),
            z_order,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell::default(); 4],
        };
        let map = MapDef {
            id: "z_order_test".to_string(),
            name: "Z Order Test".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                make_layer("top", 20),
                make_layer("bottom", -5),
                make_layer("mid_a", 10),
                make_layer("mid_b", 10),
            ],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let tiled = map_def_to_tiled(&map).expect("export z-order map");
        let names: Vec<&str> = tiled
            .layers
            .iter()
            .filter(|l| l.layer_type == "tilelayer" && l.name != "collision")
            .map(|l| l.name.as_str())
            .collect();
        assert_eq!(names, vec!["bottom", "mid_a", "mid_b", "top"]);
    }

    #[test]
    fn merges_multiple_collision_layers_without_dropping_blocked_tiles() {
        let tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "collision_walls",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0],
              "properties": [{ "name": "pendulum_role", "type": "string", "value": "collision" }]
            },
            {
              "id": 2,
              "name": "collision_props",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [0, 0, 0, 1],
              "properties": [{ "name": "pendulum_role", "type": "string", "value": "collision" }]
            }
          ]
        }"#;
        let parsed: TiledMap = serde_json::from_str(tmj).expect("parse multi-collision tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("multi_col"), None)
            .expect("import merged collision layers");
        assert_eq!(map.collision, vec![true, false, false, true]);
    }

    #[test]
    fn rejects_unsupported_image_layers() {
        let tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            { "id": 1, "name": "bg2", "type": "tilelayer", "width": 2, "height": 2, "data": [1, 0, 0, 0] },
            { "id": 2, "name": "backdrop", "type": "imagelayer", "image": "sky.png" }
          ]
        }"#;
        let parsed: TiledMap = serde_json::from_str(tmj).expect("parse imagelayer tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed, Some("img_room"), None),
                Err(TiledError::UnsupportedLayerType { .. })
            ),
            "imagelayer must be rejected instead of silently dropped"
        );
    }

    #[test]
    fn rejects_non_default_layer_and_group_tint_colors_while_allowing_white() {
        let tinted_tile_tmj = r##"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "tintcolor": "#ff8844",
              "width": 2,
              "height": 2,
              "data": [1, 0, 0, 0]
            }
          ]
        }"##;
        let tinted_tile: TiledMap =
            serde_json::from_str(tinted_tile_tmj).expect("parse tinted tilelayer");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&tinted_tile, Some("tinted_tile"), None),
                Err(TiledError::UnsupportedLayerTint { .. })
            ),
            "non-white tilelayer tintcolor must be rejected"
        );

        let tinted_group_tmj = r##"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "TintedGroup",
              "type": "group",
              "tintcolor": "#80ffffff",
              "layers": [
                { "id": 2, "name": "bg2", "type": "tilelayer", "width": 2, "height": 2, "data": [1, 0, 0, 0] }
              ]
            }
          ]
        }"##;
        let tinted_group: TiledMap =
            serde_json::from_str(tinted_group_tmj).expect("parse tinted group");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&tinted_group, Some("tinted_group"), None),
                Err(TiledError::UnsupportedLayerTint { .. })
            ),
            "translucent group tintcolor must be rejected"
        );

        let bad_tint_tmj = r##"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "bg2",
              "type": "tilelayer",
              "tintcolor": "#xyz",
              "width": 2,
              "height": 2,
              "data": [0, 0, 0, 0]
            }
          ]
        }"##;
        let bad_tint: TiledMap =
            serde_json::from_str(bad_tint_tmj).expect("parse malformed tintcolor tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&bad_tint, Some("bad_tint"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "tintcolor"
        ));

        let white_tint_tmj = r##"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "WhiteGroup",
              "type": "group",
              "tintcolor": "#ffffff",
              "layers": [
                {
                  "id": 2,
                  "name": "bg2",
                  "type": "tilelayer",
                  "tintcolor": "#ffffffff",
                  "width": 2,
                  "height": 2,
                  "data": [1, 0, 0, 0]
                }
              ]
            }
          ]
        }"##;
        let white_tint: TiledMap =
            serde_json::from_str(white_tint_tmj).expect("parse white-tinted tmj");
        tiled_to_map_def_with_defaults(&white_tint, Some("white_tint"), None)
            .expect("identity #ffffff/#ffffffff tintcolor must be accepted");
    }

    #[test]
    fn rejects_off_grid_object_coordinates_and_dimensions() {
        let off_grid_pos_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "spawns",
              "type": "objectgroup",
              "objects": [
                { "id": 1, "name": "entry", "x": 15.0, "y": 0.0, "point": true }
              ]
            }
          ]
        }"#;
        let off_pos: TiledMap =
            serde_json::from_str(off_grid_pos_tmj).expect("parse off-grid spawn tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&off_pos, Some("off_grid_pos"), None),
                Err(TiledError::OffGridObject { ref axis, .. }) if axis == "x"
            ),
            "off-grid object position x=15.0 on 16px grid must be rejected"
        );

        let off_grid_size_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "exits",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 2,
                  "name": "door",
                  "x": 0.0,
                  "y": 0.0,
                  "width": 24.0,
                  "height": 16.0,
                  "properties": [
                    { "name": "target_map", "type": "string", "value": "other" },
                    { "name": "target_spawn", "type": "string", "value": "start" }
                  ]
                }
              ]
            }
          ]
        }"#;
        let off_size: TiledMap =
            serde_json::from_str(off_grid_size_tmj).expect("parse off-grid exit tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&off_size, Some("off_grid_size"), None),
                Err(TiledError::OffGridObject { ref axis, .. }) if axis == "width"
            ),
            "off-grid exit width=24.0 on 16px grid must be rejected"
        );

        let small_off_grid_size_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "exits",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 3,
                  "name": "narrow_door",
                  "x": 0.0,
                  "y": 0.0,
                  "width": 4.0,
                  "height": 16.0,
                  "properties": [
                    { "name": "target_map", "type": "string", "value": "other" },
                    { "name": "target_spawn", "type": "string", "value": "start" }
                  ]
                }
              ]
            }
          ]
        }"#;
        let small_off_size: TiledMap =
            serde_json::from_str(small_off_grid_size_tmj).expect("parse small off-grid exit tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&small_off_size, Some("small_off_grid"), None),
                Err(TiledError::OffGridObject { ref axis, .. }) if axis == "width"
            ),
            "off-grid exit width=4.0 on 16px grid must be rejected"
        );
    }

    #[test]
    fn rejects_huge_finite_object_coordinates_and_dimensions_without_overflow() {
        let huge_exit_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "exits",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 1,
                  "name": "huge_exit",
                  "x": 1e30,
                  "y": 0.0,
                  "width": 1e30,
                  "height": 16.0,
                  "properties": [
                    { "name": "target_map", "type": "string", "value": "other" },
                    { "name": "target_spawn", "type": "string", "value": "start" }
                  ]
                }
              ]
            }
          ]
        }"#;
        let huge_exit: TiledMap = serde_json::from_str(huge_exit_tmj).expect("parse huge exit tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&huge_exit, Some("huge_exit"), None),
            Err(TiledError::ObjectOutOfBounds { .. })
        ));

        let huge_actor_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "actors",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 2,
                  "name": "huge_actor",
                  "x": 0.0,
                  "y": 1e30,
                  "width": 16.0,
                  "height": 1e30,
                  "gid": 1,
                  "properties": [
                    { "name": "sprite", "type": "string", "value": "sprites/npc" }
                  ]
                }
              ]
            }
          ]
        }"#;
        let huge_actor: TiledMap =
            serde_json::from_str(huge_actor_tmj).expect("parse huge actor tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&huge_actor, Some("huge_actor"), None),
            Err(TiledError::ObjectOutOfBounds { .. })
        ));
    }

    #[test]
    fn rejects_unknown_objectgroup_roles() {
        let unknown_by_name_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "triggers",
              "type": "objectgroup",
              "objects": [
                { "id": 1, "name": "trap", "x": 16, "y": 16, "width": 16, "height": 16 }
              ]
            }
          ]
        }"#;
        let parsed_name: TiledMap =
            serde_json::from_str(unknown_by_name_tmj).expect("parse unknown objectgroup tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed_name, Some("unknown_og"), None),
                Err(TiledError::UnsupportedObjectGroupRole { ref role, .. }) if role == "triggers"
            ),
            "unknown objectgroup role 'triggers' must be rejected instead of silently dropped"
        );

        let unknown_by_prop_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "spawns",
              "type": "objectgroup",
              "properties": [
                { "name": "pendulum_role", "type": "string", "value": "custom_zones" }
              ],
              "objects": []
            }
          ]
        }"#;
        let parsed_prop: TiledMap =
            serde_json::from_str(unknown_by_prop_tmj).expect("parse custom role objectgroup tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed_prop, Some("unknown_og_prop"), None),
                Err(TiledError::UnsupportedObjectGroupRole { ref role, .. }) if role == "custom_zones"
            ),
            "unknown pendulum_role 'custom_zones' must be rejected"
        );
    }

    #[test]
    fn rejects_unsupported_object_shapes_and_rotation() {
        for (label, extra_field) in [
            ("ellipse", r#""ellipse": true"#),
            (
                "polygon",
                r#""polygon": [{"x": 0, "y": 0}, {"x": 16, "y": 0}, {"x": 16, "y": 16}]"#,
            ),
            (
                "polyline",
                r#""polyline": [{"x": 0, "y": 0}, {"x": 16, "y": 16}]"#,
            ),
            ("rotation", r#""rotation": 45.0"#),
            ("text", r#""text": {"text": "Door"}"#),
            ("template", r#""template": "door.tx""#),
        ] {
            let tmj = format!(
                r#"{{
                  "type": "map",
                  "version": "1.10",
                  "orientation": "orthogonal",
                  "infinite": false,
                  "width": 4,
                  "height": 4,
                  "tilewidth": 16,
                  "tileheight": 16,
                  "layers": [
                    {{
                      "id": 1,
                      "name": "exits",
                      "type": "objectgroup",
                      "objects": [
                        {{
                          "id": 1,
                          "name": "door",
                          "x": 0,
                          "y": 0,
                          "width": 16,
                          "height": 16,
                          {extra_field},
                          "properties": [
                            {{ "name": "target_map", "type": "string", "value": "other" }},
                            {{ "name": "target_spawn", "type": "string", "value": "start" }}
                          ]
                        }}
                      ]
                    }}
                  ]
                }}"#
            );
            let parsed: TiledMap = serde_json::from_str(&tmj).expect("parse unsupported shape tmj");
            assert!(
                matches!(
                    tiled_to_map_def_with_defaults(&parsed, Some("bad_shape"), None),
                    Err(TiledError::UnsupportedObjectGeometry { .. })
                ),
                "unsupported object feature '{label}' must be rejected"
            );
        }
    }

    #[test]
    fn rejects_nonzero_tileset_tileoffset_margin_spacing_and_tile_size_mismatch() {
        for (label, ts_json) in [
            (
                "tileoffset",
                r#"{ "firstgid": 1, "name": "offset_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2, "tileoffset": { "x": 4, "y": -2 } }"#,
            ),
            (
                "margin",
                r#"{ "firstgid": 1, "name": "margin_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2, "margin": 2 }"#,
            ),
            (
                "spacing",
                r#"{ "firstgid": 1, "name": "spacing_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2, "spacing": 1 }"#,
            ),
            (
                "tile_size_mismatch",
                r#"{ "firstgid": 1, "name": "big_tiles", "tilewidth": 32, "tileheight": 32, "tilecount": 4, "columns": 2 }"#,
            ),
        ] {
            let tmj = format!(
                r#"{{
                  "type": "map",
                  "version": "1.10",
                  "orientation": "orthogonal",
                  "infinite": false,
                  "width": 2,
                  "height": 2,
                  "tilewidth": 16,
                  "tileheight": 16,
                  "tilesets": [{ts_json}],
                  "layers": [
                    {{ "id": 1, "name": "bg2", "type": "tilelayer", "width": 2, "height": 2, "data": [1, 0, 0, 0] }}
                  ]
                }}"#
            );
            let parsed: TiledMap = serde_json::from_str(&tmj).expect("parse tileset variant tmj");
            assert!(
                matches!(
                    tiled_to_map_def_with_defaults(&parsed, Some("ts_off"), None),
                    Err(TiledError::InvalidMapHeader(_))
                ),
                "unsupported inline tileset '{label}' must return InvalidMapHeader"
            );
        }

        let zero_offset_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "ok_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2, "tileoffset": { "x": 0, "y": 0 }, "margin": 0, "spacing": 0 }
          ],
          "layers": [
            { "id": 1, "name": "bg2", "type": "tilelayer", "width": 2, "height": 2, "data": [1, 0, 0, 0] }
          ]
        }"#;
        let parsed_zero: TiledMap =
            serde_json::from_str(zero_offset_tmj).expect("parse zero-offset tileset tmj");
        tiled_to_map_def_with_defaults(&parsed_zero, Some("ts_ok"), None)
            .expect("zero tileoffset/margin/spacing must succeed");
    }

    #[test]
    fn rejects_nonzero_map_parallax_origin() {
        let nonzero_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "parallaxoriginx": 64.0,
          "parallaxoriginy": 0.0,
          "tilesets": [
            { "firstgid": 1, "name": "ok_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            { "id": 1, "name": "bg2", "type": "tilelayer", "parallaxx": 0.5, "width": 2, "height": 2, "data": [1, 0, 0, 0] }
          ]
        }"#;
        let parsed_nonzero: TiledMap =
            serde_json::from_str(nonzero_tmj).expect("parse nonzero parallaxorigin tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed_nonzero, Some("p_orig"), None),
                Err(TiledError::InvalidMapHeader(_))
            ),
            "nonzero map parallaxorigin must return InvalidMapHeader"
        );

        let zero_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "parallaxoriginx": 0.0,
          "parallaxoriginy": 0.0,
          "tilesets": [
            { "firstgid": 1, "name": "ok_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            { "id": 1, "name": "bg2", "type": "tilelayer", "parallaxx": 0.5, "width": 2, "height": 2, "data": [1, 0, 0, 0] }
          ]
        }"#;
        let parsed_zero: TiledMap =
            serde_json::from_str(zero_tmj).expect("parse zero parallaxorigin tmj");
        tiled_to_map_def_with_defaults(&parsed_zero, Some("p_orig_ok"), None)
            .expect("zero parallaxorigin must succeed");
    }

    #[test]
    fn propagates_directory_enumeration_entry_errors() {
        let root = temp_dir("dir-enum-err");
        let existing_json = root.join("ok.json");
        fs::write(&existing_json, "{}").unwrap();

        let err = collect_sorted_files_with_ext(
            &root,
            [
                Ok(existing_json),
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated read_dir entry failure",
                )),
            ],
            "json",
        )
        .expect_err("directory entry IO error must propagate");
        assert!(matches!(
            err,
            TiledError::Io { ref path, ref source }
                if path == &root && source.kind() == std::io::ErrorKind::PermissionDenied
        ));

        let missing_err = sorted_files_with_ext(&root.join("missing"), "json")
            .expect_err("missing directory must fail with Io error");
        assert!(matches!(missing_err, TiledError::Io { .. }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn roundtrips_visual_layers_named_collision_priority_and_priority_suffix() {
        let map = MapDef {
            id: "special_visual_names".to_string(),
            name: "Special Visual Names".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "collision".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell {
                            tile: 3,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "priority".to_string(),
                    z_order: 10,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell::default(),
                        TileCell {
                            tile: 4,
                            high_priority: true,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "bg1:priority".to_string(),
                    z_order: 20,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell::default(),
                        TileCell::default(),
                        TileCell {
                            tile: 5,
                            high_priority: true,
                            ..TileCell::default()
                        },
                    ],
                },
            ],
            collision: vec![true, false, false, false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let tiled = map_def_to_tiled(&map).expect("export special visual names map");
        let back = tiled_to_map_def(&tiled).expect("re-import special visual names map");
        assert_eq!(back, map);

        // File-based export with multi-tileset GID rebasing must also rebase visual layers named "collision".
        let root = temp_dir("visual-collision-rebase");
        let pack_dir = root.join("pack");
        let out_dir = root.join("out");
        fs::create_dir_all(pack_dir.join("maps")).unwrap();
        fs::create_dir_all(pack_dir.join("tilesets")).unwrap();

        let (_, _, main_rgba) = atlas::render_palette_atlas_rgba(16, 16, 4, None).unwrap();
        let main_png = atlas::encode_rgba_png(64, 64, &main_rgba).unwrap();
        fs::write(pack_dir.join("tilesets/main_sheet.png"), &main_png).unwrap();

        let (_, _, overlay_rgba) = atlas::render_palette_atlas_rgba(16, 4, 2, None).unwrap();
        let overlay_png = atlas::encode_rgba_png(32, 32, &overlay_rgba).unwrap();
        fs::write(pack_dir.join("tilesets/overlay_sheet.png"), &overlay_png).unwrap();

        let file_map = MapDef {
            id: "visual_collision_rebase".to_string(),
            name: "Visual Collision Rebase".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("main_sheet".to_string()),
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "bg2".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 2,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "collision".to_string(),
                    z_order: 5,
                    tileset: Some("overlay_sheet".to_string()),
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell {
                            tile: 3,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                        TileCell::default(),
                    ],
                },
            ],
            collision: vec![true, false, false, false],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let src_path = pack_dir.join("maps/visual_collision_rebase.json");
        let tmj_path = out_dir.join("visual_collision_rebase.tmj");
        write_json_pretty(&src_path, &file_map).unwrap();
        export_map_file_to_tmj(&src_path, &tmj_path)
            .expect("export multi-tileset visual collision");
        let exported: TiledMap = read_json_file(&tmj_path).expect("read exported tmj");
        let reimported = tiled_to_map_def(&exported).expect("re-import multi-tileset tmj");
        assert_eq!(reimported, file_map);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_hidden_objectgroups_hidden_ancestor_groups_and_hidden_objects() {
        let tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "spawns",
              "type": "objectgroup",
              "visible": true,
              "objects": [
                { "id": 1, "name": "ok_spawn", "x": 16, "y": 16, "point": true, "visible": true },
                { "id": 2, "name": "hidden_spawn", "x": 32, "y": 16, "point": true, "visible": false }
              ]
            },
            {
              "id": 2,
              "name": "exits",
              "type": "objectgroup",
              "visible": false,
              "objects": [
                {
                  "id": 3,
                  "name": "hidden_layer_exit",
                  "x": 0,
                  "y": 0,
                  "width": 16,
                  "height": 16,
                  "visible": true,
                  "properties": [
                    { "name": "target_map", "type": "string", "value": "other" },
                    { "name": "target_spawn", "type": "string", "value": "start" }
                  ]
                }
              ]
            },
            {
              "id": 3,
              "name": "HiddenAncestor",
              "type": "group",
              "visible": false,
              "layers": [
                {
                  "id": 4,
                  "name": "actors",
                  "type": "objectgroup",
                  "visible": true,
                  "objects": [
                    {
                      "id": 4,
                      "name": "hidden_group_actor",
                      "x": 16,
                      "y": 32,
                      "width": 16,
                      "height": 16,
                      "visible": true,
                      "properties": [
                        { "name": "sprite", "type": "string", "value": "sprites/npc" }
                      ]
                    }
                  ]
                }
              ]
            },
            {
              "id": 5,
              "name": "wind_shelters",
              "type": "objectgroup",
              "visible": true,
              "objects": [
                { "id": 5, "name": "s_vis", "x": 0, "y": 0, "width": 16, "height": 16, "visible": true },
                { "id": 6, "name": "s_hid", "x": 16, "y": 0, "width": 16, "height": 16, "visible": false }
              ]
            }
          ]
        }"#;
        let parsed: TiledMap = serde_json::from_str(tmj).expect("parse hidden objects tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("hidden_objects"), None)
            .expect("import map ignoring hidden object content");
        assert_eq!(map.spawns.len(), 1);
        assert_eq!(map.spawns[0].id, "ok_spawn");
        assert!(map.exits.is_empty(), "hidden exit layer must be skipped");
        assert!(
            map.actors.is_empty(),
            "actors inside hidden group must be skipped"
        );
        let shelters = &map
            .wind_hazard
            .expect("visible wind shelter zone should exist")
            .shelter_zones;
        assert_eq!(shelters.len(), 1);
        assert_eq!(shelters[0].id, "s_vis");
    }

    #[test]
    fn rejects_non_finite_inherited_parallax_and_offset_accumulations() {
        let inf_parallax_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "tilesets": [
            { "firstgid": 1, "name": "test_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }
          ],
          "layers": [
            {
              "id": 1,
              "name": "OuterGroup",
              "type": "group",
              "parallaxx": 1e20,
              "layers": [
                {
                  "id": 2,
                  "name": "bg2",
                  "type": "tilelayer",
                  "parallaxx": 1e20,
                  "width": 2,
                  "height": 2,
                  "data": [1, 0, 0, 0]
                }
              ]
            }
          ]
        }"#;
        let parsed_parallax: TiledMap =
            serde_json::from_str(inf_parallax_tmj).expect("parse overflowing parallax tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&parsed_parallax, Some("inf_p"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "parallax"
        ));

        let inf_offset_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 2,
          "height": 2,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "OuterOffset",
              "type": "group",
              "offsetx": 1e308,
              "layers": [
                {
                  "id": 2,
                  "name": "InnerOffset",
                  "type": "group",
                  "offsetx": 1e308,
                  "layers": []
                }
              ]
            }
          ]
        }"#;
        let parsed_offset: TiledMap =
            serde_json::from_str(inf_offset_tmj).expect("parse overflowing offset tmj");
        assert!(matches!(
            tiled_to_map_def_with_defaults(&parsed_offset, Some("inf_off"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "offsetx/offsety"
        ));
    }

    #[test]
    fn rejects_duplicate_object_ids_within_and_across_objectgroups() {
        let dup_spawn_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "spawns",
              "type": "objectgroup",
              "objects": [
                { "id": 1, "name": "entry", "x": 0, "y": 0, "point": true },
                { "id": 2, "name": "entry", "x": 16, "y": 16, "point": true }
              ]
            }
          ]
        }"#;
        let parsed_spawn: TiledMap =
            serde_json::from_str(dup_spawn_tmj).expect("parse duplicate spawn tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed_spawn, Some("dup_spawn"), None),
                Err(TiledError::DuplicateObjectId { ref role, ref id, .. })
                    if role == "spawns" && id == "entry"
            ),
            "duplicate spawn name/id must be rejected"
        );

        let dup_actor_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "actors",
              "type": "objectgroup",
              "objects": [
                {
                  "id": 1,
                  "name": "clerk",
                  "x": 0,
                  "y": 0,
                  "width": 16,
                  "height": 16,
                  "properties": [{ "name": "sprite", "type": "string", "value": "sprites/npc" }]
                }
              ]
            },
            {
              "id": 2,
              "name": "more_actors",
              "type": "objectgroup",
              "properties": [{ "name": "pendulum_role", "type": "string", "value": "actors" }],
              "objects": [
                {
                  "id": 2,
                  "name": "Display Clerk",
                  "x": 16,
                  "y": 16,
                  "width": 16,
                  "height": 16,
                  "properties": [
                    { "name": "id", "type": "string", "value": "clerk" },
                    { "name": "sprite", "type": "string", "value": "sprites/npc" }
                  ]
                }
              ]
            }
          ]
        }"#;
        let parsed_actor: TiledMap =
            serde_json::from_str(dup_actor_tmj).expect("parse duplicate actor tmj");
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&parsed_actor, Some("dup_actor"), None),
                Err(TiledError::DuplicateObjectId { ref role, ref id, .. })
                    if role == "actors" && id == "clerk"
            ),
            "duplicate actor id across objectgroups must be rejected"
        );

        let hidden_dup_tmj = r#"{
          "type": "map",
          "version": "1.10",
          "orientation": "orthogonal",
          "infinite": false,
          "width": 4,
          "height": 4,
          "tilewidth": 16,
          "tileheight": 16,
          "layers": [
            {
              "id": 1,
              "name": "spawns",
              "type": "objectgroup",
              "objects": [
                { "id": 1, "name": "entry", "x": 0, "y": 0, "point": true, "visible": false },
                { "id": 2, "name": "entry", "x": 16, "y": 16, "point": true, "visible": true }
              ]
            }
          ]
        }"#;
        let parsed_hidden: TiledMap =
            serde_json::from_str(hidden_dup_tmj).expect("parse hidden duplicate spawn tmj");
        let ok_map = tiled_to_map_def_with_defaults(&parsed_hidden, Some("hidden_dup_ok"), None)
            .expect("hidden duplicate spawn must not collide with visible spawn");
        assert_eq!(ok_map.spawns.len(), 1);
        assert_eq!((ok_map.spawns[0].tile_x, ok_map.spawns[0].tile_y), (1, 1));
    }

    #[test]
    fn rejects_mistyped_and_duplicate_metadata_properties() {
        let parse_tmj = |json: &str| -> TiledMap {
            serde_json::from_str(json).expect("parse mistyped property fixture")
        };

        // 1. Map property `mode7_json` with integer value
        let mode7_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [{ "name": "mode7_json", "type": "int", "value": 42 }],
              "layers": []
            }"#,
        );
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&mode7_tmj, Some("fallback_id"), None),
                Err(TiledError::InvalidProperty { ref context, ref property, .. })
                    if context == "map" && property == "mode7_json"
            ),
            "mistyped mode7_json must be rejected"
        );

        // 2. Map property `id` with integer value must reject rather than fall back to default_id
        let map_id_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [{ "name": "id", "type": "int", "value": 99 }],
              "layers": []
            }"#,
        );
        assert!(
            matches!(
                tiled_to_map_def_with_defaults(&map_id_tmj, Some("fallback_id"), None),
                Err(TiledError::InvalidProperty { ref context, ref property, .. })
                    if context == "map" && property == "id"
            ),
            "mistyped map id must not fall back to default_id"
        );

        // 3. Map properties `wind_hazard_json` (bool) and `hdma_json` (object)
        let wind_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [{ "name": "wind_hazard_json", "type": "bool", "value": true }],
              "layers": []
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&wind_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "wind_hazard_json"
        ));

        let hdma_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [{ "name": "hdma_json", "type": "string", "value": {} }],
              "layers": []
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&hdma_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "hdma_json"
        ));

        // 4. Tilelayer properties `pendulum_role` (1), `blend` (2), and `palettes` (false)
        for (prop_name, json_val) in [
            ("pendulum_role", "1"),
            ("blend", "2"),
            ("palettes", "false"),
        ] {
            let layer_json = format!(
                r#"{{
                  "type": "map", "version": "1.10", "orientation": "orthogonal",
                  "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
                  "tilesets": [
                    {{ "firstgid": 1, "name": "ts", "tilewidth": 16, "tileheight": 16, "tilecount": 4, "columns": 2 }}
                  ],
                  "layers": [
                    {{
                      "id": 1, "name": "bg2", "type": "tilelayer", "width": 2, "height": 2,
                      "data": [1, 0, 0, 0],
                      "properties": [{{ "name": "{prop_name}", "value": {json_val} }}]
                    }}
                  ]
                }}"#
            );
            let parsed = parse_tmj(&layer_json);
            assert!(
                matches!(
                    tiled_to_map_def_with_defaults(&parsed, Some("m"), None),
                    Err(TiledError::InvalidProperty { ref property, .. }) if property == prop_name
                ),
                "mistyped tilelayer property '{prop_name}' must be rejected"
            );
        }

        // 5. Object properties: spawn `facing` (1), actor `tint` (255), object `id` (7 with name)
        let facing_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 4, "height": 4, "tilewidth": 16, "tileheight": 16,
              "layers": [
                {
                  "id": 1, "name": "spawns", "type": "objectgroup",
                  "objects": [
                    {
                      "id": 1, "name": "entry", "x": 0, "y": 0, "point": true,
                      "properties": [{ "name": "facing", "type": "int", "value": 1 }]
                    }
                  ]
                }
              ]
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&facing_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "facing"
        ));

        let tint_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 4, "height": 4, "tilewidth": 16, "tileheight": 16,
              "layers": [
                {
                  "id": 1, "name": "actors", "type": "objectgroup",
                  "objects": [
                    {
                      "id": 1, "name": "npc", "x": 0, "y": 0, "width": 16, "height": 16,
                      "properties": [
                        { "name": "sprite", "type": "string", "value": "sprites/npc" },
                        { "name": "tint", "type": "int", "value": 255 }
                      ]
                    }
                  ]
                }
              ]
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&tint_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "tint"
        ));

        let obj_id_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 4, "height": 4, "tilewidth": 16, "tileheight": 16,
              "layers": [
                {
                  "id": 1, "name": "spawns", "type": "objectgroup",
                  "objects": [
                    {
                      "id": 1, "name": "fallback_spawn", "x": 0, "y": 0, "point": true,
                      "properties": [{ "name": "id", "type": "int", "value": 7 }]
                    }
                  ]
                }
              ]
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&obj_id_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "id"
        ));

        // 6. Duplicate map property (`era` defined twice)
        let dup_era_tmj = parse_tmj(
            r#"{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [
                { "name": "era", "type": "string", "value": "millennium_fair" },
                { "name": "era", "type": "string", "value": "end_of_time" }
              ],
              "layers": []
            }"#,
        );
        assert!(matches!(
            tiled_to_map_def_with_defaults(&dup_era_tmj, Some("m"), None),
            Err(TiledError::InvalidProperty { ref property, .. }) if property == "era"
        ));
    }

    #[test]
    fn exports_priority_overlays_after_all_normal_visual_layers() {
        let cell = |tile: u16, high_priority: bool| TileCell {
            tile,
            palette: 0,
            flip_x: false,
            flip_y: false,
            high_priority,
        };
        let make_layer = |name: &str, z_order: i16, tiles: Vec<TileCell>| MapLayer {
            name: name.to_string(),
            z_order,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles,
        };

        let top_layer = make_layer(
            "top",
            20,
            vec![
                TileCell::default(),
                TileCell::default(),
                TileCell::default(),
                cell(5, false),
            ],
        );
        let bottom_layer = make_layer(
            "bottom",
            0,
            vec![
                cell(1, true),
                cell(2, false),
                TileCell::default(),
                TileCell::default(),
            ],
        );
        let mid_layer = make_layer(
            "mid",
            10,
            vec![
                cell(3, false),
                TileCell::default(),
                cell(4, true),
                TileCell::default(),
            ],
        );

        let map = MapDef {
            id: "prio_order".to_string(),
            name: "Priority Order".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![top_layer.clone(), bottom_layer.clone(), mid_layer.clone()],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let tiled = map_def_to_tiled(&map).expect("export map with overlapping priority tiles");
        let non_collision_tilelayers: Vec<&str> = tiled
            .layers
            .iter()
            .filter(|l| l.layer_type == "tilelayer" && l.name != "collision")
            .map(|l| l.name.as_str())
            .collect();
        assert_eq!(
            non_collision_tilelayers,
            vec!["bottom", "mid", "top", "bottom:priority", "mid:priority"]
        );

        let layer_ids: Vec<u32> = tiled.layers.iter().map(|l| l.id).collect();
        let expected_ids: Vec<u32> = (1..=(tiled.layers.len() as u32)).collect();
        assert_eq!(layer_ids, expected_ids, "layer IDs must stay sequential");
        assert_eq!(tiled.nextlayerid, tiled.layers.len() as u32 + 1);

        let target_id_for = |prio_name: &str| -> Option<i64> {
            tiled
                .layers
                .iter()
                .find(|l| l.name == prio_name)
                .and_then(|l| l.properties.iter().find(|p| p.name == "target_layer_id"))
                .and_then(|p| p.value.as_i64())
        };
        assert_eq!(target_id_for("bottom:priority"), Some(1));
        assert_eq!(target_id_for("mid:priority"), Some(2));

        let reimported = tiled_to_map_def(&tiled).expect("reimport priority-ordered map");
        assert_eq!(reimported.layers, vec![bottom_layer, mid_layer, top_layer]);
    }

    #[test]
    fn exports_and_imports_tile_animations_across_tiled_tmj_roundtrip() {
        use pendulum_schema::{TileAnimationDef, TileAnimationFrame};

        let map = MapDef {
            id: "anim_tmj".to_string(),
            name: "Anim TMJ".to_string(),
            width: 2,
            height: 1,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: Some("town_main".to_string()),
            palette: None,
            music: None,
            script: None,
            tile_animations: vec![
                TileAnimationDef {
                    tile_id: 2,
                    tileset: None,
                    frames: vec![
                        TileAnimationFrame {
                            tile: 2,
                            duration_ticks: 12,
                        },
                        TileAnimationFrame {
                            tile: 5,
                            duration_ticks: 18,
                        },
                    ],
                },
                TileAnimationDef {
                    tile_id: 1,
                    tileset: Some("water_2bpp".to_string()),
                    frames: vec![
                        TileAnimationFrame {
                            tile: 1,
                            duration_ticks: 15,
                        },
                        TileAnimationFrame {
                            tile: 3,
                            duration_ticks: 15,
                        },
                    ],
                },
            ],
            tile_copy: None,
            layers: vec![
                MapLayer {
                    name: "ground".to_string(),
                    z_order: 0,
                    tileset: None,
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell {
                            tile: 2,
                            ..TileCell::default()
                        },
                        TileCell::default(),
                    ],
                },
                MapLayer {
                    name: "water".to_string(),
                    z_order: 5,
                    tileset: Some("water_2bpp".to_string()),
                    tileset_bpp: None,
                    blend: BlendMode::Normal,
                    opacity: 1.0,
                    parallax_x: 1.0,
                    parallax_y: 1.0,
                    overlay: None,
                    tiles: vec![
                        TileCell::default(),
                        TileCell {
                            tile: 1,
                            ..TileCell::default()
                        },
                    ],
                },
            ],
            collision: vec![false; 2],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let tiled = map_def_to_tiled(&map).expect("export map with tile_animations");
        assert!(tiled.tilesets[0].tilecount >= 5);
        assert_eq!(tiled.tilesets[0].tiles.len(), 1);
        assert_eq!(tiled.tilesets[0].tiles[0].id, 1);
        assert_eq!(tiled.tilesets[1].tiles.len(), 1);
        assert_eq!(tiled.tilesets[1].tiles[0].id, 0);

        let reimported = tiled_to_map_def(&tiled).expect("reimport map with tile_animations");
        assert_eq!(reimported.tile_animations, map.tile_animations);

        let mut bad = tiled.clone();
        bad.tilesets[0].tiles[0].animation[0].duration = 0;
        let err = tiled_to_map_def(&bad).expect_err("0ms tile animation frame must fail");
        assert!(matches!(err, TiledError::InvalidProperty { .. }), "{err:?}");
    }

    #[test]
    fn round_trips_spawn_anchor_and_rejects_invalid_anchor_property() {
        let map = MapDef {
            id: "spawn_anchor_map".to_string(),
            name: "Spawn Anchor Map".to_string(),
            width: 4,
            height: 4,
            tile_size: 8,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    TileCell {
                        tile: 1,
                        ..TileCell::default()
                    };
                    16
                ],
            }],
            collision: vec![false; 16],
            spawns: vec![
                MapSpawn {
                    id: "center_spawn".to_string(),
                    tile_x: 1,
                    tile_y: 1,
                    facing: "up".to_string(),
                    anchor: SpawnAnchor::Center,
                },
                MapSpawn {
                    id: "ow_vertex".to_string(),
                    tile_x: 2,
                    tile_y: 2,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Origin,
                },
            ],
            exits: Vec::new(),
            actors: Vec::new(),
        };

        let tiled = map_def_to_tiled(&map).expect("export map with origin spawn");
        let spawns_layer = tiled
            .layers
            .iter()
            .find(|l| l.name == "spawns")
            .expect("spawns layer");
        assert!(
            spawns_layer.objects[0]
                .properties
                .iter()
                .all(|p| p.name != "anchor"),
            "default center spawn should omit anchor property"
        );
        assert!(
            spawns_layer.objects[1]
                .properties
                .iter()
                .any(|p| p.name == "anchor" && p.value.as_str() == Some("origin")),
            "origin spawn must export anchor='origin'"
        );

        let reimported = tiled_to_map_def(&tiled).expect("reimport map with origin spawn");
        assert_eq!(reimported.spawns[0].anchor, SpawnAnchor::Center);
        assert_eq!(reimported.spawns[1].anchor, SpawnAnchor::Origin);

        let mut bad = tiled;
        bad.layers
            .iter_mut()
            .find(|l| l.name == "spawns")
            .expect("spawns layer")
            .objects[1]
            .properties
            .iter_mut()
            .find(|p| p.name == "anchor")
            .expect("anchor prop")
            .value = serde_json::json!("corner");
        let err = tiled_to_map_def(&bad).expect_err("invalid anchor must fail");
        assert!(
            matches!(err, TiledError::InvalidProperty { ref property, .. } if property == "anchor"),
            "{err:?}"
        );
    }

    #[test]
    fn layer_and_property_errors_preserve_the_map_context() {
        let make_layer =
            |width, height, encoding: Option<&str>, compression: Option<&str>, data| TiledLayer {
                id: 1,
                name: "bg1".to_string(),
                layer_type: "tilelayer".to_string(),
                visible: true,
                opacity: 1.0,
                tintcolor: None,
                x: 0,
                y: 0,
                offsetx: 0.0,
                offsety: 0.0,
                width,
                height,
                parallaxx: None,
                parallaxy: None,
                encoding: encoding.map(str::to_string),
                compression: compression.map(str::to_string),
                data,
                objects: Vec::new(),
                layers: Vec::new(),
                properties: Vec::new(),
            };

        let empty_enc = make_layer(
            Some(1),
            Some(1),
            Some(""),
            None,
            Some(TiledLayerData::Array(vec![1])),
        );
        assert!(matches!(
            import::check_tilelayer_data(&empty_enc, 1, 1),
            Err(TiledError::UnsupportedEncoding { ref layer, .. }) if layer == "bg1"
        ));

        let bad_comp = make_layer(
            Some(1),
            Some(1),
            Some("csv"),
            Some("zlib"),
            Some(TiledLayerData::Encoded("1".to_string())),
        );
        assert!(matches!(
            import::check_tilelayer_data(&bad_comp, 1, 1),
            Err(TiledError::UnsupportedEncoding { ref detail, .. }) if detail.contains("zlib")
        ));

        let bad_w = make_layer(
            Some(3),
            Some(2),
            None,
            None,
            Some(TiledLayerData::Array(vec![0; 4])),
        );
        assert!(matches!(
            import::check_tilelayer_data(&bad_w, 2, 2),
            Err(TiledError::DimensionMismatch {
                expected: 2,
                actual: 3,
                ..
            })
        ));

        let bad_h = make_layer(
            Some(2),
            Some(5),
            None,
            None,
            Some(TiledLayerData::Array(vec![0; 4])),
        );
        assert!(matches!(
            import::check_tilelayer_data(&bad_h, 2, 2),
            Err(TiledError::DimensionMismatch {
                expected: 2,
                actual: 5,
                ..
            })
        ));

        let missing = make_layer(Some(2), Some(2), None, None, None);
        assert!(matches!(
            import::check_tilelayer_data(&missing, 2, 2),
            Err(TiledError::DimensionMismatch {
                expected: 4,
                actual: 0,
                ..
            })
        ));

        let bad_csv = make_layer(
            Some(2),
            Some(1),
            Some("csv"),
            None,
            Some(TiledLayerData::Encoded("1,bad".to_string())),
        );
        assert!(matches!(
            import::check_tilelayer_data(&bad_csv, 2, 1),
            Err(TiledError::UnsupportedEncoding { ref detail, .. }) if detail.contains("'bad'")
        ));

        let dup = vec![prop_str("facing", "up"), prop_str("facing", "down")];
        assert!(matches!(
            props::get_string_prop(&dup, "facing", "spawn"),
            Err(TiledError::InvalidProperty { ref reason, .. }) if reason == "duplicate property"
        ));
        let wrong = vec![prop_int("solid", 1)];
        assert!(matches!(
            props::get_bool_prop(&wrong, "solid", "actor"),
            Err(TiledError::InvalidProperty { ref reason, .. }) if reason == "expected boolean value"
        ));
    }

    #[test]
    fn blend_mode_names_round_trip_including_additive_5bit() {
        for (mode, name) in [
            (BlendMode::Normal, "normal"),
            (BlendMode::Additive, "additive"),
            (BlendMode::Additive5Bit, "additive_5bit"),
            (BlendMode::Subtractive, "subtractive"),
            (BlendMode::AlphaHalf, "alpha_half"),
        ] {
            assert_eq!(blend_name(mode), name);
            assert_eq!(parse_blend(name, "layer").expect("parse blend"), mode);
        }
    }

    #[test]
    fn bottom_blank_rows_round_trips_and_validates_in_tiled() {
        let mut map = MapDef {
            id: "blanked_room".to_string(),
            name: "Blanked Room".to_string(),
            width: 2,
            height: 2,
            tile_size: 16,
            bottom_blank_rows: 0,
            kind: MapKind::Interior,
            era: None,
            mode7: None,
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: None,
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "bg1".to_string(),
                z_order: 10,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![TileCell::default(); 4],
            }],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };

        // Default zero omits the Tiled property on export and defaults to 0 on import.
        let tmj_zero = map_def_to_tiled(&map).expect("export zero blank rows");
        assert!(
            !tmj_zero
                .properties
                .iter()
                .any(|p| p.name == "bottom_blank_rows"),
            "default zero should not emit bottom_blank_rows Tiled property"
        );
        let round_zero = tiled_to_map_def(&tmj_zero).expect("import zero blank rows");
        assert_eq!(round_zero.bottom_blank_rows, 0);

        // Opt-in 13 rows round-trips cleanly through Tiled `.tmj`.
        map.bottom_blank_rows = 13;
        let tmj_blank = map_def_to_tiled(&map).expect("export 13 blank rows");
        let round_blank = tiled_to_map_def(&tmj_blank).expect("import 13 blank rows");
        assert_eq!(round_blank.bottom_blank_rows, 13);

        // Values >= 224 fail both export and import validation.
        let mut invalid_export = map.clone();
        invalid_export.bottom_blank_rows = 224;
        assert!(matches!(
            map_def_to_tiled(&invalid_export),
            Err(TiledError::MapValidation(
                ContentError::InvalidBottomBlankRows { rows: 224, .. }
            ))
        ));

        let mut invalid_tmj = tmj_zero.clone();
        invalid_tmj
            .properties
            .push(prop_int("bottom_blank_rows", 224));
        assert!(matches!(
            tiled_to_map_def(&invalid_tmj),
            Err(TiledError::MapValidation(
                ContentError::InvalidBottomBlankRows { rows: 224, .. }
            ))
        ));

        let mut negative_tmj = tmj_zero;
        negative_tmj
            .properties
            .push(prop_int("bottom_blank_rows", -1));
        assert!(matches!(
            tiled_to_map_def(&negative_tmj),
            Err(TiledError::InvalidProperty { ref property, .. })
                if property == "bottom_blank_rows"
        ));
    }

    mod tile_copy;
}
