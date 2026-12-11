pub mod data;
pub mod map;
pub mod pack;
pub mod palette;
pub mod settings;
pub mod sprite;

pub use data::{
    AoeGeometry, CharacterDef, CharacterGrowth, CharacterStats, DialogueEntry, DialogueTable,
    Element, ElementAffinity, EndingDef, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyAiRule,
    EnemyDef, EnemyPhaseTransition, EnemyPhaseTrigger, EnemyStatChange, EnemyStatOp,
    EnemyTargetPolicy, EraDef, FlagDef, ItemDef, ItemKind, LevelGrowthTier, MinigameDef,
    MinigameKind, Mode7RaceConfig, MultipartRole, RecordEntry, RecordTable, ShopDef, StatusEffect,
    TechDef, TechKind, TechLearnEntry, TimedReflexConfig,
};
pub use map::{
    ActorSpawn, BlendMode, HdmaEffectConfig, HdmaPreset, LandingZone, MapDef, MapExit, MapKind,
    MapLayer, MapSpawn, Mode7Config, TileAnimationDef, TileAnimationFrame, TileCell, TileZone,
    WindHazardConfig,
};
pub use pack::PackManifest;
pub use palette::{PaletteCycle, PaletteDef, PaletteKeyframeAnim, Rgba8};
pub use settings::{
    AspectMode, AudioSettings, AudioSource, ControllerGlyphs, FontStyle, FramePacing,
    GameplaySettings, GraphicsSettings, InputBindings, PLAYER_SETTINGS_VERSION, PlayerSettings,
    ScalingFilter, ShaderPreset,
};
pub use sprite::{SpriteAnimDef, SpriteClip, SpriteFrame, SpriteHitbox};

/// Returns `(filename, pretty_json)` pairs for every public mod-pack JSON Schema.
pub fn generated_schemas() -> Vec<(&'static str, String)> {
    let entries: Vec<(&'static str, schemars::Schema)> = vec![
        ("pack.schema.json", schemars::schema_for!(PackManifest)),
        ("map.schema.json", schemars::schema_for!(MapDef)),
        ("palette.schema.json", schemars::schema_for!(PaletteDef)),
        (
            "settings.schema.json",
            schemars::schema_for!(PlayerSettings),
        ),
        (
            "characters.schema.json",
            schemars::schema_for!(RecordTable<CharacterDef>),
        ),
        (
            "enemies.schema.json",
            schemars::schema_for!(RecordTable<EnemyDef>),
        ),
        (
            "enemy_ai.schema.json",
            schemars::schema_for!(RecordTable<EnemyAiDef>),
        ),
        (
            "techs.schema.json",
            schemars::schema_for!(RecordTable<TechDef>),
        ),
        (
            "items.schema.json",
            schemars::schema_for!(RecordTable<ItemDef>),
        ),
        (
            "shops.schema.json",
            schemars::schema_for!(RecordTable<ShopDef>),
        ),
        (
            "eras.schema.json",
            schemars::schema_for!(RecordTable<EraDef>),
        ),
        (
            "minigames.schema.json",
            schemars::schema_for!(RecordTable<MinigameDef>),
        ),
        (
            "endings.schema.json",
            schemars::schema_for!(RecordTable<EndingDef>),
        ),
        (
            "flags.schema.json",
            schemars::schema_for!(RecordTable<FlagDef>),
        ),
        ("dialogue.schema.json", schemars::schema_for!(DialogueTable)),
        (
            "sprite_anim.schema.json",
            schemars::schema_for!(SpriteAnimDef),
        ),
    ];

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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn committed_schemas_are_up_to_date() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("schemas");
        for (filename, expected) in generated_schemas() {
            let path = root.join(filename);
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
}
