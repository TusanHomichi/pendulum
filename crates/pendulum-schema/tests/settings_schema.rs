//! `schemas/settings.schema.json` describes the whole `settings.json`
//! (`format_version`, `mods`, `game`): it accepts what the game saves and
//! refuses the wrappers the game's loader (`kit_settings::load`) refuses.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::manifest::PackId;
use kit_pack::resolver::ModEntry;
use kit_settings::{MigrationContext, ModSettings, Notice, Settings, load, settings_schema};
use pendulum_schema::{AspectMode, PlayerSettings};
use serde_json::{Value, json};

fn validator() -> jsonschema::Validator {
    jsonschema::draft202012::new(&settings_schema::<PlayerSettings>()).expect("schema compiles")
}

/// A file as the game saves it, with a root, one entry and changed settings.
fn saved() -> Value {
    let mut game = PlayerSettings::default();
    game.graphics.aspect_mode = AspectMode::FourByThreeSnesCrt;
    game.audio.music_volume = 55;
    game.extra_pack_dirs = vec!["/elsewhere/my pack".to_owned()];
    let file = Settings::new(
        ModSettings {
            root: Some(PackId::new("base").expect("id")),
            entries: vec![ModEntry {
                id: PackId::new("hard_mode").expect("id"),
                enabled: false,
            }],
        },
        game,
    );
    serde_json::to_value(&file).expect("settings serialize")
}

/// How the game's loader reads `file` from disk: `Ok` with the settings it
/// uses, `Err` when it sets the file aside as damaged.
fn load_file(file: &Value) -> Result<Settings<PlayerSettings>, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "pendulum-settings-schema-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("settings.json");
    fs::write(&path, file.to_string()).expect("write settings");
    let loaded = load::<PlayerSettings>(&path, &MigrationContext::default());
    let _ = fs::remove_dir_all(&dir);
    match loaded.notices.as_slice() {
        [] if loaded.from_file => Ok(loaded.settings),
        [Notice::Damaged { damage, .. }] => Err(format!("{damage:?}")),
        other => panic!("unexpected load outcome for {file}: {other:?}"),
    }
}

/// `wire` with the member at `pointer` set to `value`.
fn with(wire: &Value, pointer: &str, value: Value) -> Value {
    let mut out = wire.clone();
    let (parent, key) = pointer.rsplit_once('/').expect("pointer");
    out.pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .unwrap_or_else(|| panic!("no object at {parent:?}"))
        .insert(key.to_owned(), value);
    out
}

#[test]
fn the_schema_is_the_committed_wrapper() {
    let committed = include_str!("../../../schemas/settings.schema.json");
    let committed: Value = serde_json::from_str(committed).expect("committed schema parses");
    assert_eq!(committed, settings_schema::<PlayerSettings>());
    let properties = committed["properties"].as_object().expect("properties");
    let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["format_version", "game", "mods"]);
    assert_eq!(committed["required"], json!(["format_version"]));
}

#[test]
fn saved_and_default_files_are_valid() {
    let schema = validator();
    let saved = saved();
    assert!(schema.is_valid(&saved), "{saved}");
    let loaded = load_file(&saved).expect("the loader reads a saved file");
    assert_eq!(serde_json::to_value(&loaded).expect("serialize"), saved);
    let default = serde_json::to_value(Settings::<PlayerSettings>::default()).expect("serialize");
    assert!(schema.is_valid(&default), "{default}");
    load_file(&default).expect("the loader reads the default file");
    // `mods` and `game` default when absent, as the loader reads them.
    let minimal = json!({"format_version": 2});
    assert!(schema.is_valid(&minimal));
    assert_eq!(
        load_file(&minimal).expect("the loader reads a minimal file"),
        Settings::default()
    );

    // An existing v2 file written before directional/turbo/gamepad bindings were added
    // remains valid and fills in the new defaults without discarding saved keys.
    let legacy_input = json!({
        "format_version": 2,
        "game": {
            "input": {
                "glyphs": "xbox",
                "confirm": "KeyJ",
                "cancel": "KeyQ",
                "menu": "KeyK",
                "settings": "KeyO"
            }
        }
    });
    assert!(schema.is_valid(&legacy_input), "{legacy_input}");
    let loaded_legacy = load_file(&legacy_input).expect("load existing v2 input block");
    assert_eq!(loaded_legacy.game.input.confirm, "KeyJ");
    assert_eq!(loaded_legacy.game.input.move_up, "ArrowUp");
    assert_eq!(loaded_legacy.game.input.turbo, "F4");
    assert_eq!(loaded_legacy.game.input.gamepad.confirm, "Auto");
    assert_eq!(loaded_legacy.game.input.gamepad.turbo, "RightTrigger2");

    // Legacy file with Confirm already bound to ArrowUp keeps Confirm=ArrowUp and picks an
    // unclaimed directional default for move_up instead of creating a duplicate primary.
    let legacy_arrow_confirm = json!({
        "format_version": 2,
        "game": {
            "input": {
                "confirm": " ArrowUp ",
                "cancel": "KeyX",
                "menu": "KeyC",
                "settings": " F4 "
            }
        }
    });
    assert!(
        schema.is_valid(&legacy_arrow_confirm),
        "{legacy_arrow_confirm}"
    );
    let loaded_arrow = load_file(&legacy_arrow_confirm).expect("load legacy arrow confirm");
    assert_eq!(loaded_arrow.game.input.confirm, " ArrowUp ");
    assert_eq!(loaded_arrow.game.input.move_up, "KeyW");
    assert_eq!(loaded_arrow.game.input.settings, " F4 ");
    assert_eq!(loaded_arrow.game.input.turbo, "KeyT");
}

#[test]
fn the_schema_names_only_the_current_version() {
    let schema = validator();
    for version in [json!(1), json!(3), json!("2")] {
        let file = with(&saved(), "/format_version", version);
        assert!(!schema.is_valid(&file), "{file}");
    }
    let mut unversioned = saved();
    unversioned
        .as_object_mut()
        .expect("object")
        .remove("format_version");
    assert!(!schema.is_valid(&unversioned), "{unversioned}");
}

/// Each edit breaks the wrapper, the shared mod list or the game block
/// (through what were `$ref`'d definitions too): the schema and the loader
/// both refuse it.
#[test]
fn invalid_wrappers_are_refused_by_schema_and_loader() {
    let schema = validator();
    let saved = saved();
    let edits = [
        ("/extra", json!(1)),
        ("/mods", json!("all")),
        ("/mods", json!([])),
        ("/mods", json!(["base"])),
        ("/mods/entries", json!([["hard_mode", false]])),
        ("/game", json!([])),
        ("/game/audio", json!([])),
        ("/game/graphics", json!([])),
        ("/mods/order", json!([])),
        ("/mods/root", json!("con")),
        ("/mods/entries", json!({"id": "a"})),
        ("/mods/entries/0/id", json!("Not An Id")),
        ("/mods/entries/0/also", json!(true)),
        ("/game/unknown", json!(true)),
        ("/game/graphics/aspect_mode", json!("stretched")),
        ("/game/audio/music_volume", json!(256)),
        ("/game/input/gamepad", json!([])),
        ("/game/input/turbo", json!(42)),
        ("/game/input/move_up", json!(null)),
        ("/game/input/turbo", json!(null)),
    ];
    for (pointer, value) in edits {
        let bad = with(&saved, pointer, value);
        assert!(!schema.is_valid(&bad), "the schema accepts {bad}");
        assert!(load_file(&bad).is_err(), "the loader accepts {bad}");
    }
}
