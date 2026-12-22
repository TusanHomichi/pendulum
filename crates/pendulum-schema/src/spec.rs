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

use std::collections::{BTreeMap, BTreeSet};

use kit_pack::content::ContentSpec;
use kit_pack::key::KeyTy;
use kit_pack::num::{FloatPolicy, FloatWidth, SAFE_INT};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, StructTy, TableSpec, Ty, UnionTy,
};
use schemars::JsonSchema;
use serde_json::{Map, Value};

use crate::{
    CharacterDef, DialogueEntry, EndingDef, EnemyAiDef, EnemyDef, EraDef, FlagDef, ItemDef, MapDef,
    MinigameDef, PaletteDef, ShopDef, SpriteAnimDef, TechDef,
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
];

/// Pack directory holding event scripts (assets: the latest pack's file is
/// used, and two overlays that do not order each other may not supply one
/// script with different bytes).
pub const SCRIPTS_DIR: &str = "scripts";

/// The document type and number policy derived from `T`'s JSON Schema.
fn derived<T: JsonSchema>() -> (Ty, FloatPolicy) {
    let schema = schemars::schema_for!(T);
    let root = schema.as_value();
    let empty = Map::new();
    let defs = root
        .get("$defs")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut cx = Derive {
        defs,
        stack: Vec::new(),
        floats: None,
    };
    let ty = cx.ty(root);
    let floats = match cx.floats {
        None => FloatPolicy::Disallow,
        Some(width) => FloatPolicy::Allow { width },
    };
    (ty, floats)
}

struct Derive<'a> {
    defs: &'a Map<String, Value>,
    /// Definitions being converted (a recursive type is opaque).
    stack: Vec<String>,
    /// Float width, once a float field was seen.
    floats: Option<FloatWidth>,
}

impl Derive<'_> {
    fn ty(&mut self, schema: &Value) -> Ty {
        let Some(obj) = schema.as_object() else {
            return Ty::Any;
        };
        if obj.get(OPAQUE) == Some(&Value::Bool(true)) {
            return Ty::Any;
        }
        if let Some(alts) = obj.get("anyOf").or_else(|| obj.get("oneOf")) {
            return alts
                .as_array()
                .map_or(Ty::Any, |alts| self.alternatives(alts));
        }
        if let Some(target) = self.target(obj)
            && !obj.contains_key("properties")
        {
            return self.with_def(target, |cx, def| cx.ty(def));
        }
        if let Some(c) = obj.get("const") {
            return closed(std::slice::from_ref(c));
        }
        if let Some(Value::Array(values)) = obj.get("enum") {
            return closed(values);
        }
        match obj.get("type") {
            Some(Value::String(t)) => self.typed(t, obj),
            Some(Value::Array(types)) => self.nullable_type(types, obj),
            _ => Ty::Any,
        }
    }

    /// The `$defs` name a `$ref` points at.
    fn target<'s>(&self, obj: &'s Map<String, Value>) -> Option<&'s str> {
        obj.get("$ref")?.as_str()?.strip_prefix("#/$defs/")
    }

    fn with_def(&mut self, name: &str, f: impl FnOnce(&mut Self, &Value) -> Ty) -> Ty {
        let Some(def) = self.defs.get(name) else {
            return Ty::Any;
        };
        if self.stack.iter().any(|n| n == name) {
            return Ty::Any;
        }
        self.stack.push(name.to_owned());
        let ty = f(self, def);
        self.stack.pop();
        ty
    }

    fn typed(&mut self, t: &str, obj: &Map<String, Value>) -> Ty {
        match t {
            "boolean" => Ty::Bool,
            "integer" => integer(obj),
            "number" => self.number(obj),
            "string" => Ty::Str {
                max_chars: u32::MAX,
                charset: None,
            },
            "array" => self.list(obj),
            "object" => self.object(obj),
            _ => Ty::Any,
        }
    }

    /// `type: [T, "null"]`.
    fn nullable_type(&mut self, types: &[Value], obj: &Map<String, Value>) -> Ty {
        let inner: Vec<&Value> = types
            .iter()
            .filter(|t| t.as_str() != Some("null"))
            .collect();
        match inner.as_slice() {
            [Value::String(t)] if types.len() == 2 => Ty::Nullable(Box::new(self.typed(t, obj))),
            _ => Ty::Any,
        }
    }

    fn number(&mut self, obj: &Map<String, Value>) -> Ty {
        let width = match obj.get("format").and_then(Value::as_str) {
            Some("float") => FloatWidth::F32,
            _ => FloatWidth::F64,
        };
        // One width per document: a single f64 field keeps every float exact.
        self.floats = Some(match (self.floats, width) {
            (Some(FloatWidth::F64), _) | (_, FloatWidth::F64) => FloatWidth::F64,
            _ => FloatWidth::F32,
        });
        let limit = match width {
            FloatWidth::F32 => f64::from(f32::MAX),
            FloatWidth::F64 => f64::MAX,
        };
        Ty::Float {
            min: obj.get("minimum").and_then(Value::as_f64).unwrap_or(-limit),
            max: obj.get("maximum").and_then(Value::as_f64).unwrap_or(limit),
        }
    }

    fn list(&mut self, obj: &Map<String, Value>) -> Ty {
        let Some(items) = obj.get("items") else {
            return Ty::Any;
        };
        if obj.contains_key("prefixItems") {
            return Ty::Any;
        }
        let max_items = obj
            .get("maxItems")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(u32::MAX);
        Ty::List {
            item: Box::new(self.ty(items)),
            max_items,
        }
    }

    fn object(&mut self, obj: &Map<String, Value>) -> Ty {
        match self.fields(obj) {
            Some(st) => Ty::Struct(st),
            None => Ty::Any,
        }
    }

    /// The fields of an object schema (its own and a `$ref`'d struct's);
    /// `None` for a string-keyed map or a non-struct reference.
    fn fields(&mut self, obj: &Map<String, Value>) -> Option<StructTy> {
        let mut props: Map<String, Value> = Map::new();
        let mut required: BTreeSet<String> = BTreeSet::new();
        if let Some(target) = self.target(obj) {
            let def = self.defs.get(target)?.as_object()?;
            collect(def, &mut props, &mut required)?;
        }
        collect(obj, &mut props, &mut required)?;
        let mut fields = BTreeMap::new();
        for (name, schema) in &props {
            let ty = self.ty(schema);
            let field = if required.contains(name) {
                FieldDef::req(ty)
            } else {
                FieldDef::opt(ty)
            };
            fields.insert(name.clone(), field);
        }
        Some(StructTy { fields })
    }

    /// `anyOf`/`oneOf`: nullable, closed string set, tagged union, or opaque.
    fn alternatives(&mut self, alts: &[Value]) -> Ty {
        let is_null = |v: &Value| v.get("type").and_then(Value::as_str) == Some("null");
        if let [a, b] = alts {
            match (is_null(a), is_null(b)) {
                (false, true) => return Ty::Nullable(Box::new(self.ty(a))),
                (true, false) => return Ty::Nullable(Box::new(self.ty(b))),
                _ => {}
            }
        }
        let consts: Option<Vec<Value>> = alts.iter().map(|a| a.get("const").cloned()).collect();
        if let Some(consts) = consts {
            return closed(&consts);
        }
        self.union(alts).map_or(Ty::Any, Ty::Union)
    }

    /// A `oneOf` of objects that all carry one constant string tag field.
    fn union(&mut self, alts: &[Value]) -> Option<UnionTy> {
        let objects: Vec<&Map<String, Value>> =
            alts.iter().map(Value::as_object).collect::<Option<_>>()?;
        let tag_of = |o: &Map<String, Value>| -> Vec<(String, String)> {
            o.get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.get("const")?.as_str()?.to_owned())))
                .collect()
        };
        let first = tag_of(objects.first()?);
        let kind_field = first
            .iter()
            .map(|(k, _)| k)
            .find(|k| {
                objects
                    .iter()
                    .all(|o| tag_of(o).iter().any(|(t, _)| t == *k))
            })?
            .clone();
        let mut variants = BTreeMap::new();
        for o in objects {
            let tag = tag_of(o).into_iter().find(|(k, _)| *k == kind_field)?.1;
            let mut st = self.fields(o)?;
            st.fields.remove(&kind_field);
            if variants.insert(tag, st).is_some() {
                return None;
            }
        }
        // Variants must agree on every field they share.
        let mut seen: BTreeMap<&String, &FieldDef> = BTreeMap::new();
        for st in variants.values() {
            for (name, field) in &st.fields {
                if seen.insert(name, field).is_some_and(|prev| prev != field) {
                    return None;
                }
            }
        }
        Some(UnionTy {
            kind_field,
            variants,
        })
    }
}

/// Adds an object schema's `properties` and `required` (`None` for a map).
fn collect(
    obj: &Map<String, Value>,
    props: &mut Map<String, Value>,
    required: &mut BTreeSet<String>,
) -> Option<()> {
    if obj
        .get("additionalProperties")
        .is_some_and(|a| a.is_object() || a == &Value::Bool(true))
        && !obj.contains_key("properties")
    {
        return None;
    }
    if let Some(p) = obj.get("properties") {
        props.extend(p.as_object()?.clone());
    }
    if let Some(r) = obj.get("required") {
        required.extend(
            r.as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    Some(())
}

/// A closed set of string constants (opaque if any value is not a string).
fn closed(values: &[Value]) -> Ty {
    let names: Option<BTreeSet<String>> = values
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect();
    names.map_or(Ty::Any, |n| Ty::Enum(n.into_iter().collect()))
}

/// An integer within the schema's bounds, else its format's, within the
/// kit's exact range.
fn integer(obj: &Map<String, Value>) -> Ty {
    let (fmin, fmax) = match obj.get("format").and_then(Value::as_str) {
        Some("int8") => (i64::from(i8::MIN), i64::from(i8::MAX)),
        Some("uint8") => (0, i64::from(u8::MAX)),
        Some("int16") => (i64::from(i16::MIN), i64::from(i16::MAX)),
        Some("uint16") => (0, i64::from(u16::MAX)),
        Some("int32") => (i64::from(i32::MIN), i64::from(i32::MAX)),
        Some("uint32") => (0, i64::from(u32::MAX)),
        Some(f) if f.starts_with("uint") => (0, SAFE_INT),
        _ => (-SAFE_INT, SAFE_INT),
    };
    let bound = |key: &str, default: i64| {
        obj.get(key)
            .and_then(Value::as_i64)
            .unwrap_or(default)
            .clamp(-SAFE_INT, SAFE_INT)
    };
    Ty::Int {
        min: bound("minimum", fmin),
        max: bound("maximum", fmax),
    }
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
    // Keep maps eager (strict mount-time diagnostics) without retaining full
    // base/composed `Node` trees for every map in memory.
    builder = builder.compact("maps");
    builder.build().expect("Pendulum's content spec is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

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
