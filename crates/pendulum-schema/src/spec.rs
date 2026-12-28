//! The reborn-kit type model ([`PackSpec`]) and placement ([`ContentSpec`])
//! of every Pendulum document.
//!
//! The kit types are derived from the JSON Schemas of the same serde types
//! the game decodes, so a field exists, is required, or has a range in one
//! place only. The kit then owns merging, `$add`/`$delete`, shape errors
//! with locations and patch schemas; Pendulum's own rules run on the
//! composed tables (`pendulum-core`'s `vfs_validate`).
//!
//! Conversion, by JSON Schema construct:
//!
//! - object with `properties`: a struct (required as the schema says);
//! - integer: an integer within the schema's bounds (or its format's);
//! - number: a float (the document then canonicalizes floats as `f32`);
//! - string `enum`/`const`, or a `oneOf` of string constants: a closed set;
//! - a `oneOf` of objects sharing a constant tag field: a tagged union;
//! - `anyOf [T, null]` or `type: [T, "null"]`: nullable;
//! - array: a list (written whole by patches);
//! - anything else (string-keyed maps, untagged enums, recursion) and every
//!   field marked [`OPAQUE`]: one opaque value the kit writes whole and the
//!   game's decoder checks.
//!
//! No field is a kit reference (`Ty::Ref`); links between records are
//! Pendulum's own rules on the composed tables (`pendulum-core`'s
//! `validate`, and at boot `vfs_validate` for all but a map's palette and
//! script):
//!
//! - links between record tables (a character's techs and equipment, a
//!   tech's prerequisites and participants, an enemy's drops, AI and phase
//!   targets, an AI rule's enemies and techs, a shop's items, a minigame's
//!   reward, an ending's party and flags): the kit refuses a mount whose
//!   reference dangles, so `validate` would stop at that one error, where
//!   it now goes on to report every other problem (scripts included) with
//!   a closest-match hint;
//! - links to maps and palettes (a map exit's target map and spawn, an
//!   era's overworld, a race track, a wind hazard's reset map, a map's
//!   palette): the kit keys a family member by its file stem, Pendulum by
//!   the `id` the file declares;
//! - links to scripts, which are assets rather than documents.

use std::collections::BTreeMap;

use kit_pack::content::ContentSpec;
use kit_pack::key::KeyTy;
use kit_pack::num::FloatPolicy;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, SchemaDeriveOptions, StructTy,
    TableSpec, Ty, ty_from_schema,
};
use schemars::JsonSchema;

use crate::{
    AudioCueDef, CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef,
    ItemDef, MapDef, MinigameDef, PaletteDef, RuleEntryDef, ShopDef, SpriteAnimDef, TechDef,
    WasmProviderDef,
};

/// Schema extension marking a field the kit treats as one opaque value
/// (bulk payloads such as a layer's tile grid): a patch writes it whole.
pub const OPAQUE: &str = "x-pendulum-opaque";

/// Longest record id in a record table (bytes).
pub const RECORD_ID_MAX: u8 = 64;

/// Record tables: `(document, root file)`. Each is one id-keyed table.
pub const TABLES: &[(&str, &str)] = &[
    ("characters", "data/characters.json"),
    ("enemies", "data/enemies.json"),
    ("enemy_ai", "data/enemy_ai.json"),
    ("techs", "data/techs.json"),
    ("items", "data/items.json"),
    ("shops", "data/shops.json"),
    ("eras", "data/eras.json"),
    ("minigames", "data/minigames.json"),
    ("endings", "data/endings.json"),
    ("flags", "data/flags.json"),
];

/// Dialogue: one table merged from every `data/dialogue/*.json`.
pub const DIALOGUE: (&str, &str) = ("dialogue", "data/dialogue");

/// Families: `(document, directory)`; each `*.json` file is one document,
/// and overlays may add members under `patches/<directory>/`.
pub const FAMILIES: &[(&str, &str)] = &[
    ("maps", "maps"),
    ("palettes", "palettes"),
    ("sprite_anims", "sprites"),
    ("rules", "rules"),
    ("themes", "themes"),
    ("audio_cues", "audio_cues"),
];

/// Pack directory holding event scripts (assets: the latest pack's file is
/// used, and two overlays that do not order each other may not supply one
/// script with different bytes).
pub const SCRIPTS_DIR: &str = "scripts";

/// The document type and number policy derived from `T`'s JSON Schema.
fn derived<T: JsonSchema>() -> (Ty, FloatPolicy) {
    let schema = schemars::schema_for!(T);
    let derived = ty_from_schema(
        schema.as_value(),
        &SchemaDeriveOptions::default()
            .allow_floats()
            .with_opaque_marker(OPAQUE),
    );
    (derived.ty, derived.floats)
}

/// One id-keyed record table named `name`.
fn record_table(name: &str, row: Ty) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: Some(name.to_owned()),
        key: KeyTy::str(RECORD_ID_MAX),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(row),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }))
}

fn table_doc<T: JsonSchema>(name: &str, layout: Layout) -> DocSpec {
    let (row, floats) = derived::<T>();
    DocSpec {
        root: record_table(name, row),
        floats,
        layout,
        extras: Extras::Refuse,
    }
}

fn file_doc<T: JsonSchema>() -> DocSpec {
    let (root, floats) = derived::<T>();
    DocSpec {
        root,
        floats,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
}

/// Per-slot patchable `rules/*.json` document spec: `formulas`, `rule_tables`,
/// and `wasm_providers` are `MapObject` tables so overlays can add, edit, or
/// delete individual slots independently with field-level provenance and conflict
/// tracking.
fn rules_doc() -> DocSpec {
    let (rule_entry_ty, _) = derived::<RuleEntryDef>();
    let (wasm_provider_ty, _) = derived::<WasmProviderDef>();
    let formulas = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(128),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Str {
            max_chars: 16_384,
            charset: None,
        }),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    let rule_tables = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(128),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::List {
            item: Box::new(rule_entry_ty),
            max_items: 256,
        }),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    let wasm_providers = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(128),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(wasm_provider_ty),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("formulas", FieldDef::opt(formulas)),
            ("rule_tables", FieldDef::opt(rule_tables)),
            ("wasm_providers", FieldDef::opt(wasm_providers)),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
}

/// Per-token patchable `themes/*.json` presentation document spec.
fn themes_doc() -> DocSpec {
    let color_table = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(64),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Str {
            max_chars: 16,
            charset: None,
        }),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    let metric_table = || {
        Ty::Table(Box::new(TableSpec {
            name: None,
            key: KeyTy::str(64),
            encoding: Encoding::MapObject,
            rows: Rows::Uniform(Ty::Int {
                min: 0,
                max: i64::from(u16::MAX),
            }),
            add: true,
            delete: true,
            min_rows: 0,
            max_rows: None,
        }))
    };
    let font_table = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(64),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Str {
            max_chars: 256,
            charset: None,
        }),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("colors", FieldDef::opt(color_table)),
            ("spacing", FieldDef::opt(metric_table())),
            ("borders", FieldDef::opt(metric_table())),
            ("fonts", FieldDef::opt(font_table)),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
}

/// Per-cue patchable `audio_cues/*.json` presentation document spec.
fn audio_cues_doc() -> DocSpec {
    let (cue_ty, _) = derived::<AudioCueDef>();
    let cues = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(64),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(cue_ty),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    DocSpec {
        root: Ty::Struct(StructTy::of(vec![("cues", FieldDef::opt(cues))])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
}

/// Builds one table document's type model.
type TableDoc = fn(&str, Layout) -> DocSpec;

/// The type model of every document.
#[must_use]
pub fn pack_spec() -> PackSpec {
    let tables: [(&str, TableDoc); 10] = [
        ("characters", table_doc::<CharacterDef>),
        ("enemies", table_doc::<EnemyDef>),
        ("enemy_ai", table_doc::<EnemyAiDef>),
        ("techs", table_doc::<TechDef>),
        ("items", table_doc::<ItemDef>),
        ("shops", table_doc::<ShopDef>),
        ("eras", table_doc::<EraDef>),
        ("minigames", table_doc::<MinigameDef>),
        ("endings", table_doc::<EndingDef>),
        ("flags", table_doc::<FlagDef>),
    ];
    let mut docs: BTreeMap<String, DocSpec> = tables
        .iter()
        .map(|(name, doc)| ((*name).to_owned(), doc(name, Layout::File)))
        .collect();
    docs.insert(
        DIALOGUE.0.to_owned(),
        table_doc::<DialogueEntry>(DIALOGUE.0, Layout::Dir),
    );
    docs.insert("maps".to_owned(), file_doc::<MapDef>());
    docs.insert("palettes".to_owned(), file_doc::<PaletteDef>());
    docs.insert("sprite_anims".to_owned(), file_doc::<SpriteAnimDef>());
    docs.insert("rules".to_owned(), rules_doc());
    docs.insert("themes".to_owned(), themes_doc());
    docs.insert("audio_cues".to_owned(), audio_cues_doc());
    PackSpec {
        docs,
        budgets: Vec::new(),
    }
}

/// Where every document lives in a pack.
///
/// # Panics
///
/// Never: the spec is fixed, and a test builds it.
#[must_use]
pub fn content_spec() -> ContentSpec {
    let mut builder = ContentSpec::builder(pack_spec());
    for (doc, file) in TABLES {
        builder = builder.file(doc, file).optional(doc);
    }
    builder = builder
        .merged_dir(DIALOGUE.0, DIALOGUE.1, "json")
        .optional(DIALOGUE.0);
    for (doc, dir) in FAMILIES {
        builder = builder.each_file(doc, dir, "json").open_family(doc);
    }
    // Pure presentation document families preserve `SaveScope::Vanilla`.
    builder = builder
        .presentation_only("themes")
        .presentation_only("audio_cues");
    // Keep maps eager (strict mount-time diagnostics) without retaining full
    // base/composed `Node` trees for every map in memory.
    builder = builder.compact("maps");
    builder.build().expect("Pendulum's content spec is valid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_pack::num::FloatWidth;
    use kit_pack::ty::StructTy;

    #[test]
    fn content_spec_builds() {
        let spec = content_spec();
        assert_eq!(spec.docs().len(), TABLES.len() + 1 + FAMILIES.len());
        assert_eq!(spec.docs()["maps"].load, kit_pack::content::Load::Eager);
        assert!(spec.is_compact("maps"));
        assert!(!spec.is_compact("items"));
        assert!(!spec.is_compact("palettes"));
        assert!(!spec.is_compact("sprite_anims"));
    }

    fn row(doc: &str) -> StructTy {
        let spec = pack_spec();
        let Ty::Table(t) = &spec.docs[doc].root else {
            panic!("{doc} is a table");
        };
        let Rows::Uniform(Ty::Struct(st)) = &t.rows else {
            panic!("{doc} rows are structs");
        };
        st.clone()
    }

    #[test]
    fn record_fields_keep_their_serde_shape() {
        let item = row("items");
        assert!(item.fields["name"].required);
        assert!(!item.fields["price"].required);
        assert_eq!(
            item.fields["price"].ty,
            Ty::Int {
                min: 0,
                max: i64::from(u32::MAX)
            }
        );
        assert!(matches!(item.fields["kind"].ty, Ty::Enum(_)));
        let spec = pack_spec();
        assert_eq!(spec.docs["items"].floats, FloatPolicy::Disallow);
        assert_eq!(
            spec.docs["maps"].floats,
            FloatPolicy::Allow {
                width: FloatWidth::F32
            }
        );
    }

    #[test]
    fn bulk_map_grids_are_opaque() {
        let spec = pack_spec();
        let Ty::Struct(map) = &spec.docs["maps"].root else {
            panic!("a map is a struct");
        };
        assert_eq!(map.fields["collision"].ty, Ty::Any);
        let Ty::Nullable(mode7) = &map.fields["mode7"].ty else {
            panic!("mode7 is nullable");
        };
        let Ty::Struct(mode7) = &**mode7 else {
            panic!("mode7 is a struct");
        };
        assert!(!mode7.fields["landable"].required);
        assert_eq!(mode7.fields["landable"].ty, Ty::Any);
        let Ty::List { item, .. } = &map.fields["layers"].ty else {
            panic!("layers is a list");
        };
        let Ty::Struct(layer) = &**item else {
            panic!("a layer is a struct");
        };
        assert_eq!(layer.fields["tiles"].ty, Ty::Any);
    }

    #[test]
    fn map_spawn_anchor_is_optional_enum_in_pack_spec() {
        let spec = pack_spec();
        let Ty::Struct(map) = &spec.docs["maps"].root else {
            panic!("a map is a struct");
        };
        let Ty::List { item, .. } = &map.fields["spawns"].ty else {
            panic!("spawns is a list");
        };
        let Ty::Struct(spawn) = &**item else {
            panic!("a spawn is a struct");
        };
        let anchor = &spawn.fields["anchor"];
        assert!(!anchor.required, "anchor must stay optional for old packs");
        assert_eq!(
            anchor.ty,
            Ty::Enum(vec!["center".to_owned(), "origin".to_owned()])
        );
    }

    #[test]
    fn map_tile_copy_is_optional_with_opaque_bulk_patch_grids() {
        let spec = pack_spec();
        let Ty::Struct(map) = &spec.docs["maps"].root else {
            panic!("a map is a struct");
        };
        let tile_copy = &map.fields["tile_copy"];
        assert!(
            !tile_copy.required,
            "tile_copy must stay optional for old packs"
        );
        let Ty::Nullable(inner) = &tile_copy.ty else {
            panic!("tile_copy should be nullable");
        };
        let Ty::Struct(cfg) = inner.as_ref() else {
            panic!("tile_copy inner should be a struct");
        };
        let Ty::List { item: patch_ty, .. } = &cfg.fields["patches"].ty else {
            panic!("patches should be a list");
        };
        let Ty::Struct(patch) = patch_ty.as_ref() else {
            panic!("patch should be a struct");
        };
        assert_eq!(patch.fields["collision"].ty, Ty::Any);
        let Ty::List { item: layer_ty, .. } = &patch.fields["layers"].ty else {
            panic!("patch layers should be a list");
        };
        let Ty::Struct(layer) = layer_ty.as_ref() else {
            panic!("patch layer should be a struct");
        };
        assert_eq!(layer.fields["tiles"].ty, Ty::Any);
    }
}
