pub mod data;
pub mod map;
pub mod pack;
pub mod palette;
pub mod settings;
pub mod settings_migrate;
pub mod spec;
pub mod sprite;

use std::collections::{BTreeMap, BTreeSet};

pub use data::{
    AoeGeometry, CharacterDef, CharacterGrowth, CharacterStats, DialogueEntry, DialogueTable,
    Element, ElementAffinity, EndingDef, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule,
    EnemyDef, EnemyPhaseTransition, EnemyPhaseTrigger, EnemyStatChange, EnemyStatOp,
    EnemyTargetPolicy, EraDef, FlagDef, ItemDef, ItemKind, LevelGrowthTier, MinigameDef,
    MinigameKind, Mode7RaceConfig, MultipartRole, ShopDef, StatusEffect, TechDef, TechKind,
    TechLearnEntry, TimedReflexConfig,
};
pub use map::{
    ActorSpawn, BlendMode, HdmaEffectConfig, HdmaPreset, LandingZone, LayerDriftClock,
    LayerOverlaySpec, LayerScrollOrigin, MAX_TILE_COPY_CANVAS_TILES, MAX_TILE_COPY_PATCH_TILES,
    MAX_TILE_COPY_PATCHES, MapDef, MapExit, MapKind, MapLayer, MapSpawn, Mode7Config, SpawnAnchor,
    TILE_COPY_MASK_ALL, TILE_COPY_MASK_BG1, TILE_COPY_MASK_BG2, TILE_COPY_MASK_BG3,
    TILE_COPY_MASK_COLLISION, TileAnimationDef, TileAnimationFrame, TileCell, TileCopyConfig,
    TileCopyLayerPatch, TileCopyPatch, TileZone, WindHazardConfig,
};
pub use pack::{ModFile, PackManifest, PendulumExt};
pub use palette::{PaletteCycle, PaletteDef, PaletteKeyframeAnim, Rgba8};
pub use settings::{
    AspectMode, AudioSettings, AudioSource, ControllerGlyphs, FontStyle, FramePacing,
    GameplaySettings, GraphicsSettings, InputBindings, PlayerSettings, ScalingFilter, ShaderPreset,
};
pub use sprite::{SpriteAnimDef, SpriteClip, SpriteFrame, SpriteHitbox};

/// Returns `(filename, pretty_json)` pairs for every public JSON Schema: one
/// `<doc>.schema.json` per root-pack file (the serde types' own schemas), one
/// `<doc>.patch.schema.json` per overlay patch of it (the pack engine's
/// patch language over the same types), and `settings.schema.json` for the
/// whole `settings.json` (reborn-kit's file around [`PlayerSettings`]).
pub fn generated_schemas() -> Vec<(String, String)> {
    let mut entries: Vec<(String, serde_json::Value)> = vec![
        root::<MapDef>("map"),
        root::<PaletteDef>("palette"),
        root::<SpriteAnimDef>("sprite_anim"),
        (
            "settings.schema.json".to_owned(),
            kit_settings::settings_schema::<PlayerSettings>(),
        ),
        root::<BTreeMap<String, CharacterDef>>("characters"),
        root::<BTreeMap<String, EnemyDef>>("enemies"),
        root::<BTreeMap<String, EnemyAiDef>>("enemy_ai"),
        root::<BTreeMap<String, TechDef>>("techs"),
        root::<BTreeMap<String, ItemDef>>("items"),
        root::<BTreeMap<String, ShopDef>>("shops"),
        root::<BTreeMap<String, EraDef>>("eras"),
        root::<BTreeMap<String, MinigameDef>>("minigames"),
        root::<BTreeMap<String, EndingDef>>("endings"),
        root::<BTreeMap<String, FlagDef>>("flags"),
        root::<DialogueTable>("dialogue"),
    ];
    let no_caps = BTreeSet::new();
    for (doc, spec) in &spec::pack_spec().docs {
        entries.push((
            format!("{}.patch.schema.json", schema_stem(doc)),
            kit_pack::schema::patch_schema(spec, &no_caps),
        ));
    }
    entries
        .into_iter()
        .map(|(name, schema)| {
            let mut text =
                serde_json::to_string_pretty(&schema).expect("schema serialization cannot fail");
            text.push('\n');
            (name, text)
        })
        .collect()
}

/// The schema file stem of a document (families are named per member).
pub fn schema_stem(doc: &str) -> &str {
    match doc {
        "maps" => "map",
        "palettes" => "palette",
        "sprite_anims" => "sprite_anim",
        other => other,
    }
}

fn root<T: schemars::JsonSchema>(stem: &str) -> (String, serde_json::Value) {
    (
        format!("{stem}.schema.json"),
        schemars::schema_for!(T).to_value(),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn committed_schemas_are_up_to_date() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("schemas");
        let generated = generated_schemas();
        let mut committed: Vec<String> = std::fs::read_dir(&root)
            .expect("schemas/ exists")
            .map(|e| {
                e.expect("list schemas/")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        committed.sort();
        let mut expected_names: Vec<String> = generated.iter().map(|(n, _)| n.clone()).collect();
        expected_names.sort();
        assert_eq!(
            committed, expected_names,
            "schemas/ holds a stale or missing file; run `cargo run -p pendulum-schema --bin gen-schemas`"
        );
        for (filename, expected) in generated {
            let path = root.join(&filename);
            let actual = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                panic!(
                    "missing schema {} ({err}); run `cargo run -p pendulum-schema --bin gen-schemas`",
                    path.display()
                )
            });
            assert_eq!(
                actual, expected,
                "schema {} is stale; run `cargo run -p pendulum-schema --bin gen-schemas`",
                filename
            );
        }
    }

    #[test]
    fn map_spawn_anchor_defaults_and_round_trips() {
        let legacy_json = r#"{"id":"start","tile_x":55,"tile_y":35,"facing":"down"}"#;
        let legacy: MapSpawn = serde_json::from_str(legacy_json).expect("parse legacy spawn");
        assert_eq!(legacy.anchor, SpawnAnchor::Center);
        let serialized_center = serde_json::to_value(&legacy).expect("serialize center spawn");
        assert!(
            serialized_center.get("anchor").is_none(),
            "center anchor should be omitted for backwards-compatible JSON"
        );

        let explicit_center: MapSpawn =
            serde_json::from_str(r#"{"id":"start","tile_x":55,"tile_y":35,"anchor":"center"}"#)
                .expect("parse explicit center");
        assert_eq!(explicit_center, legacy);

        let origin = MapSpawn {
            id: "from_loc_001_00".to_string(),
            tile_x: 55,
            tile_y: 35,
            facing: "down".to_string(),
            anchor: SpawnAnchor::Origin,
        };
        let origin_json = serde_json::to_string(&origin).expect("serialize origin spawn");
        assert_eq!(serde_json::to_value(&origin).unwrap()["anchor"], "origin");
        let round_tripped: MapSpawn =
            serde_json::from_str(&origin_json).expect("round-trip origin spawn");
        assert_eq!(round_tripped, origin);
    }

    #[test]
    fn map_tile_copy_is_optional_and_round_trips() {
        let legacy_json = r#"{
            "id": "room",
            "name": "Room",
            "width": 2,
            "height": 2,
            "layers": [],
            "collision": [false, false, false, false]
        }"#;
        let legacy: MapDef = serde_json::from_str(legacy_json).expect("parse legacy map");
        assert!(legacy.tile_copy.is_none());
        let val = serde_json::to_value(&legacy).expect("serialize legacy map");
        assert!(
            val.get("tile_copy").is_none(),
            "tile_copy=None should be omitted for old-pack compatibility"
        );

        let mut with_copy = legacy;
        with_copy.tile_copy = Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 4,
            canvas_height: 4,
            crop_origin_x: 1,
            crop_origin_y: 1,
            patches: vec![TileCopyPatch {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                layers: vec![TileCopyLayerPatch {
                    name: "bg1".to_string(),
                    tiles: vec![
                        TileCell {
                            tile: 7,
                            ..TileCell::default()
                        };
                        4
                    ],
                }],
                collision: vec![true, false, false, true],
            }],
        });
        let encoded = serde_json::to_string(&with_copy).expect("serialize map with tile_copy");
        let decoded: MapDef =
            serde_json::from_str(&encoded).expect("round-trip map with tile_copy");
        assert_eq!(decoded, with_copy);
    }

    #[test]
    fn map_bottom_blank_rows_defaults_to_zero_and_round_trips() {
        let legacy_json = r#"{
            "id": "room",
            "name": "Room",
            "width": 2,
            "height": 2,
            "layers": [],
            "collision": [false, false, false, false]
        }"#;
        let legacy: MapDef = serde_json::from_str(legacy_json).expect("parse legacy map");
        assert_eq!(legacy.bottom_blank_rows, 0);
        let serialized_zero = serde_json::to_value(&legacy).expect("serialize zero blank rows");
        assert!(
            serialized_zero.get("bottom_blank_rows").is_none(),
            "bottom_blank_rows=0 should be omitted for backwards-compatible JSON"
        );

        let mut blanked = legacy;
        blanked.bottom_blank_rows = 13;
        let serialized_nonzero =
            serde_json::to_value(&blanked).expect("serialize nonzero blank rows");
        assert_eq!(serialized_nonzero["bottom_blank_rows"], 13);
        let encoded = serde_json::to_string(&blanked).expect("encode map");
        let decoded: MapDef = serde_json::from_str(&encoded).expect("round-trip blanked map");
        assert_eq!(decoded, blanked);
    }

    #[test]
    fn blend_mode_additive_5bit_round_trips_and_preserves_existing_variants() {
        for (mode, expected) in [
            (BlendMode::Normal, "\"normal\""),
            (BlendMode::Additive, "\"additive\""),
            (BlendMode::Additive5Bit, "\"additive_5bit\""),
            (BlendMode::Subtractive, "\"subtractive\""),
            (BlendMode::AlphaHalf, "\"alpha_half\""),
        ] {
            let encoded = serde_json::to_string(&mode).expect("serialize blend mode");
            assert_eq!(encoded, expected);
            let decoded: BlendMode =
                serde_json::from_str(&encoded).expect("deserialize blend mode");
            assert_eq!(decoded, mode);
        }

        let spec = spec::pack_spec();
        let kit_pack::ty::Ty::Struct(map) = &spec.docs["maps"].root else {
            panic!("maps root is a struct");
        };
        let kit_pack::ty::Ty::List { item, .. } = &map.fields["layers"].ty else {
            panic!("layers is a list");
        };
        let kit_pack::ty::Ty::Struct(layer) = item.as_ref() else {
            panic!("layer is a struct");
        };
        assert_eq!(
            layer.fields["blend"].ty,
            kit_pack::ty::Ty::Enum(vec![
                "additive".to_owned(),
                "additive_5bit".to_owned(),
                "alpha_half".to_owned(),
                "normal".to_owned(),
                "subtractive".to_owned(),
            ])
        );
    }

    #[test]
    fn palette_keyframe_timing_fields_default_and_round_trip() {
        let legacy_json = r#"{
            "id": "pal_legacy",
            "colors": [{"r": 10, "g": 20, "b": 30}],
            "keyframes": [{
                "start_index": 0,
                "interval_ticks": 8,
                "frames": [[{"r": 1, "g": 2, "b": 3}]]
            }]
        }"#;
        let legacy: PaletteDef =
            serde_json::from_str(legacy_json).expect("parse legacy palette def");
        assert!(!legacy.reset_on_map_enter);
        assert_eq!(legacy.keyframes[0].initial_delay_ticks, 0);
        let serialized_legacy = serde_json::to_value(&legacy).expect("serialize legacy palette");
        assert!(serialized_legacy.get("reset_on_map_enter").is_none());
        assert!(
            serialized_legacy["keyframes"][0]
                .get("initial_delay_ticks")
                .is_none()
        );

        let mut opt_in = legacy;
        opt_in.reset_on_map_enter = true;
        opt_in.keyframes[0].initial_delay_ticks = 10;
        let serialized_opt_in = serde_json::to_value(&opt_in).expect("serialize opt-in palette");
        assert_eq!(serialized_opt_in["reset_on_map_enter"], true);
        assert_eq!(serialized_opt_in["keyframes"][0]["initial_delay_ticks"], 10);
        let encoded = serde_json::to_string(&opt_in).expect("encode opt-in palette");
        let decoded: PaletteDef =
            serde_json::from_str(&encoded).expect("round-trip opt-in palette");
        assert_eq!(decoded, opt_in);
    }

    #[test]
    fn map_layer_overlay_and_tileset_bpp_default_and_round_trip() {
        let legacy_json = r#"{
            "name": "bg1",
            "z_order": 0,
            "tiles": []
        }"#;
        let legacy: MapLayer = serde_json::from_str(legacy_json).expect("parse legacy layer");
        assert!(legacy.overlay.is_none());
        assert!(legacy.tileset_bpp.is_none());
        let legacy_val = serde_json::to_value(&legacy).expect("serialize legacy layer");
        assert!(legacy_val.get("overlay").is_none());
        assert!(legacy_val.get("tileset_bpp").is_none());

        let interval_overlay = LayerOverlaySpec {
            width_tiles: 64,
            height_tiles: 32,
            wrap: true,
            scroll_origin: LayerScrollOrigin::MapEntryCamera,
            reset_on_map_enter: true,
            high_priority_over_obj: true,
            drift: Some(LayerDriftClock::IntervalStep {
                step_x_px: -1,
                period_x_ticks: 4,
                step_y_px: 1,
                period_y_ticks: 8,
            }),
        };
        let fp_overlay = LayerOverlaySpec {
            width_tiles: 64,
            height_tiles: 32,
            wrap: true,
            scroll_origin: LayerScrollOrigin::World,
            reset_on_map_enter: false,
            high_priority_over_obj: false,
            drift: Some(LayerDriftClock::FixedPoint16_16 {
                vel_x_subpx: -227_023,
                vel_y_subpx: 131_072,
            }),
        };

        for spec in [interval_overlay, fp_overlay] {
            let mut layer = legacy.clone();
            layer.tileset = Some("custom_clouds".to_owned());
            layer.tileset_bpp = Some(2);
            layer.blend = BlendMode::AlphaHalf;
            layer.overlay = Some(spec);

            let encoded = serde_json::to_string(&layer).expect("serialize overlay layer");
            let decoded: MapLayer = serde_json::from_str(&encoded).expect("round-trip overlay");
            assert_eq!(decoded, layer);
        }

        // Minimal overlay JSON defaults wrap=true, scroll_origin=world, reset_on_map_enter=true,
        // high_priority_over_obj=false, drift=None.
        let minimal: LayerOverlaySpec =
            serde_json::from_str(r#"{"width_tiles":64,"height_tiles":32}"#)
                .expect("parse minimal overlay spec");
        assert!(minimal.wrap);
        assert_eq!(minimal.scroll_origin, LayerScrollOrigin::World);
        assert!(minimal.reset_on_map_enter);
        assert!(!minimal.high_priority_over_obj);
        assert!(minimal.drift.is_none());
    }
}
