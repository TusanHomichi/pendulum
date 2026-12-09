use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use pendulum_schema::{
    ActorSpawn, BlendMode, CharacterDef, CharacterStats, DialogueEntry, EndingDef, FlagDef,
    ItemDef, ItemKind, MapDef, MapKind, MapLayer, MapSpawn, PackManifest, PaletteCycle, PaletteDef,
    RecordEntry, RecordTable, Rgba8, TechDef, TechKind,
};
use serde::Serialize;
use thiserror::Error;

/// Options controlling [`scaffold_pack`] output layout and metadata.
#[derive(Debug, Clone)]
pub struct ScaffoldOptions {
    pub id: String,
    pub name: String,
    pub author: String,
    pub total_conversion: bool,
    pub dependency: Option<String>,
    pub schemas_rel_path: Option<String>,
}

/// Summary returned after creating a new Pendulum content pack on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldOutcome {
    pub root: PathBuf,
    pub dependencies: Vec<String>,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Error)]
pub enum ScaffoldError {
    #[error("invalid pack id '{0}': use lowercase letters, digits, '_' or '-' only")]
    InvalidPackId(String),
    #[error("pack name must not be empty")]
    EmptyPackName,
    #[error("invalid dependency pack id '{0}'")]
    InvalidDependency(String),
    #[error("--dependency cannot be combined with total_conversion")]
    DependencyOnTotalConversion,
    #[error("target directory '{}' already contains files", .0.display())]
    TargetNotEmpty(PathBuf),
    #[error("failed to write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to serialize generated pack JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Scaffolds a new Pendulum content pack (total conversion or layered addon) with VS Code schemas.
pub fn scaffold_pack(dir: &Path, opts: &ScaffoldOptions) -> Result<ScaffoldOutcome, ScaffoldError> {
    if !is_valid_id(&opts.id) {
        return Err(ScaffoldError::InvalidPackId(opts.id.clone()));
    }
    if opts.name.trim().is_empty() {
        return Err(ScaffoldError::EmptyPackName);
    }
    if opts.total_conversion && opts.dependency.is_some() {
        return Err(ScaffoldError::DependencyOnTotalConversion);
    }
    let dep = if opts.total_conversion {
        None
    } else {
        let d = opts
            .dependency
            .as_deref()
            .unwrap_or("base")
            .trim()
            .to_string();
        if !is_valid_id(&d) {
            return Err(ScaffoldError::InvalidDependency(d));
        }
        Some(d)
    };

    if dir.exists() {
        if !dir.is_dir() {
            return Err(ScaffoldError::Io {
                path: dir.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "destination path exists and is not a directory",
                ),
            });
        }
        let mut rd = fs::read_dir(dir).map_err(|source| ScaffoldError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        if rd
            .next()
            .transpose()
            .map_err(|source| ScaffoldError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .is_some()
        {
            return Err(ScaffoldError::TargetNotEmpty(dir.to_path_buf()));
        }
    }

    fs::create_dir_all(dir).map_err(|source| ScaffoldError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    let mut written = Vec::new();
    let schemas_rel = opts
        .schemas_rel_path
        .as_deref()
        .map(str::to_string)
        .unwrap_or_else(|| resolve_default_schemas_path(dir));
    write_text(
        &dir.join(".vscode/settings.json"),
        &vscode_settings_json(&schemas_rel),
        &mut written,
    )?;

    if opts.total_conversion {
        scaffold_total_conversion(dir, opts, &mut written)?;
    } else {
        scaffold_addon(dir, opts, dep.as_deref().unwrap_or("base"), &mut written)?;
    }

    Ok(ScaffoldOutcome {
        root: dir.to_path_buf(),
        dependencies: dep.into_iter().collect(),
        files: written,
    })
}

/// Derives a relative POSIX path (or fallback URL) to `schemas/*.schema.json` from `pack_dir`.
fn resolve_default_schemas_path(pack_dir: &Path) -> String {
    let Ok(canonical_dir) = fs::canonicalize(pack_dir) else {
        return "../../schemas".to_string();
    };
    let cwd_canonical = std::env::current_dir()
        .ok()
        .and_then(|dir| fs::canonicalize(dir).ok());

    let found_schemas = canonical_dir
        .ancestors()
        .chain(cwd_canonical.iter().flat_map(|dir| dir.ancestors()))
        .map(|ancestor| ancestor.join("schemas"))
        .find(|candidate| candidate.join("pack.schema.json").is_file())
        .and_then(|candidate| fs::canonicalize(candidate).ok());

    match found_schemas {
        Some(schemas_dir) => relative_posix_path(&canonical_dir, &schemas_dir),
        None => "../../schemas".to_string(),
    }
}

fn relative_posix_path(from: &Path, to: &Path) -> String {
    let from_comps: Vec<_> = from.components().collect();
    let to_comps: Vec<_> = to.components().collect();
    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return to.to_string_lossy().replace('\\', "/");
    }

    let mut segments: Vec<String> = Vec::new();
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            segments.push("..".to_string());
        }
    }
    for comp in &to_comps[common..] {
        if let Component::Normal(part) = comp {
            segments.push(part.to_string_lossy().into_owned());
        }
    }
    if segments.is_empty() {
        ".".to_string()
    } else {
        segments.join("/")
    }
}

/// Renders `.vscode/settings.json` mapping pack file patterns to generated JSON Schemas.
pub fn vscode_settings_json(schemas_rel_path: &str) -> String {
    let base = schemas_rel_path.trim_end_matches(['/', '\\']);
    let mappings: &[(&str, &str)] = &[
        ("pack.schema.json", "/pack.json"),
        ("map.schema.json", "/maps/*.json"),
        ("palette.schema.json", "/assets/palettes/*.json"),
        ("sprite_anim.schema.json", "/assets/sprites/*.anim.json"),
        ("characters.schema.json", "/data/characters.json"),
        ("enemies.schema.json", "/data/enemies.json"),
        ("enemy_ai.schema.json", "/data/enemy_ai.json"),
        ("techs.schema.json", "/data/techs.json"),
        ("items.schema.json", "/data/items.json"),
        ("shops.schema.json", "/data/shops.json"),
        ("eras.schema.json", "/data/eras.json"),
        ("minigames.schema.json", "/data/minigames.json"),
        ("endings.schema.json", "/data/endings.json"),
        ("flags.schema.json", "/data/flags.json"),
        ("dialogue.schema.json", "/data/dialogue/*.json"),
    ];

    let entries: Vec<serde_json::Value> = mappings
        .iter()
        .map(|(schema, pattern)| {
            serde_json::json!({
                "fileMatch": [pattern],
                "url": format!("{base}/{schema}")
            })
        })
        .collect();

    let doc = serde_json::json!({
        "json.schemas": entries
    });
    let mut out = serde_json::to_string_pretty(&doc).expect("static json serialization succeeds");
    out.push('\n');
    out
}

fn scaffold_total_conversion(
    dir: &Path,
    opts: &ScaffoldOptions,
    written: &mut Vec<PathBuf>,
) -> Result<(), ScaffoldError> {
    let manifest = PackManifest {
        id: opts.id.clone(),
        name: opts.name.clone(),
        version: "0.1.0".to_string(),
        author: opts.author.clone(),
        description: format!("{} — Total Conversion campaign pack.", opts.name),
        schema_version: 1,
        replaces_base: true,
        dependencies: Vec::new(),
        entry_map: Some("opening_clearing".to_string()),
        entry_spawn: Some("start".to_string()),
    };
    write_json(&dir.join("pack.json"), &manifest, written)?;

    let palette = PaletteDef {
        id: "starter_grove".to_string(),
        colors: vec![
            Rgba8 {
                r: 16,
                g: 24,
                b: 32,
                a: 255,
            },
            Rgba8 {
                r: 62,
                g: 120,
                b: 74,
                a: 255,
            },
            Rgba8 {
                r: 128,
                g: 118,
                b: 96,
                a: 255,
            },
            Rgba8 {
                r: 194,
                g: 176,
                b: 140,
                a: 255,
            },
            Rgba8 {
                r: 44,
                g: 82,
                b: 56,
                a: 255,
            },
            Rgba8 {
                r: 224,
                g: 176,
                b: 76,
                a: 255,
            },
            Rgba8 {
                r: 118,
                g: 214,
                b: 244,
                a: 180,
            },
        ],
        cycles: vec![PaletteCycle {
            start_index: 5,
            end_index: 6,
            interval_ticks: 20,
            reverse: false,
        }],
        keyframes: Vec::new(),
    };
    write_json(&dir.join("assets/palettes/starter.json"), &palette, written)?;

    let mut techs = RecordTable::default();
    techs.0.insert(
        "tech.ember_arc".to_string(),
        RecordEntry::Value(TechDef {
            name: "Ember Arc".to_string(),
            kind: TechKind::Single,
            mp_cost: 2,
            participant_mp_costs: Vec::new(),
            power: 20,
            aoe: pendulum_schema::AoeGeometry::Single,
            participants: vec!["hero.voyager".to_string()],
            required_techs: Vec::new(),
            element: pendulum_schema::Element::Fire,
            is_heal: false,
            targets_allies: false,
            inflicts_status: Vec::new(),
            cures_status: Vec::new(),
            description: "Sweeping lantern spark striking one enemy.".to_string(),
        }),
    );
    write_json(&dir.join("data/techs.json"), &techs, written)?;

    let mut items = RecordTable::default();
    items.0.insert(
        "item.wooden_staff".to_string(),
        RecordEntry::Value(ItemDef {
            name: "Ashwood Staff".to_string(),
            kind: ItemKind::Weapon,
            price: 30,
            power: 5,
            mp_restore: 0,
            revive: false,
            speed_bonus: 0,
            magic_bonus: 2,
            defense_bonus: 0,
            magic_defense_bonus: 0,
            equip_users: vec!["hero.voyager".to_string()],
            cures_status: Vec::new(),
            description: "Carved ashwood staff balanced for travel.".to_string(),
        }),
    );
    items.0.insert(
        "item.traveler_tunic".to_string(),
        RecordEntry::Value(ItemDef {
            name: "Woven Cloak".to_string(),
            kind: ItemKind::Armor,
            price: 25,
            power: 4,
            mp_restore: 0,
            revive: false,
            speed_bonus: 0,
            magic_bonus: 0,
            defense_bonus: 1,
            magic_defense_bonus: 0,
            equip_users: Vec::new(),
            cures_status: Vec::new(),
            description: "Lightweight wool cloak for misty evenings.".to_string(),
        }),
    );
    items.0.insert(
        "item.meadow_tonic".to_string(),
        RecordEntry::Value(ItemDef {
            name: "Meadow Tonic".to_string(),
            kind: ItemKind::Consumable,
            price: 15,
            power: 50,
            mp_restore: 0,
            revive: false,
            speed_bonus: 0,
            magic_bonus: 0,
            defense_bonus: 0,
            magic_defense_bonus: 0,
            equip_users: Vec::new(),
            cures_status: Vec::new(),
            description: "Restores 50 HP to one ally.".to_string(),
        }),
    );
    items.0.insert(
        "item.beacon_crest".to_string(),
        RecordEntry::Value(ItemDef {
            name: "Beacon Crest".to_string(),
            kind: ItemKind::KeyItem,
            price: 0,
            power: 0,
            mp_restore: 0,
            revive: false,
            speed_bonus: 0,
            magic_bonus: 0,
            defense_bonus: 0,
            magic_defense_bonus: 0,
            equip_users: Vec::new(),
            cures_status: Vec::new(),
            description: "Luminous stone token entrusted by the Clearing Guide.".to_string(),
        }),
    );
    write_json(&dir.join("data/items.json"), &items, written)?;

    let mut chars = RecordTable::default();
    chars.0.insert(
        "hero.voyager".to_string(),
        RecordEntry::Value(CharacterDef {
            name: "Aria".to_string(),
            sprite: "sprites/voyager".to_string(),
            level: 1,
            base_stats: CharacterStats {
                hp: 90,
                mp: 16,
                power: 11,
                speed: 12,
                magic: 10,
                defense: 9,
                magic_defense: 9,
            },
            starting_techs: vec!["tech.ember_arc".to_string()],
            learnable_techs: Vec::new(),
            starting_equipment: vec![
                "item.wooden_staff".to_string(),
                "item.traveler_tunic".to_string(),
            ],
        }),
    );
    write_json(&dir.join("data/characters.json"), &chars, written)?;

    let mut flags = RecordTable::default();
    flags.0.insert(
        "met_guide".to_string(),
        RecordEntry::Value(FlagDef {
            description: "Player spoke with the Clearing Guide.".to_string(),
            default_value: false,
            legacy_address: None,
        }),
    );
    flags.0.insert(
        "lit_shrine".to_string(),
        RecordEntry::Value(FlagDef {
            description: "Player ignited the opening waystone.".to_string(),
            default_value: false,
            legacy_address: None,
        }),
    );
    write_json(&dir.join("data/flags.json"), &flags, written)?;

    let mut endings = RecordTable::default();
    endings.0.insert(
        "ending.first_horizon".to_string(),
        RecordEntry::Value(EndingDef {
            title: "Lanterns at First Light".to_string(),
            subtitle: format!("{} — Starter Finale", opts.name),
            priority: 10,
            required_flags: vec!["lit_shrine".to_string()],
            forbidden_flags: Vec::new(),
            required_party: Vec::new(),
            min_clear_count: 0,
            epilogue_lines: vec![
                "{leader} kindles the clearing waystone, sending warm lantern light beyond the trees.".to_string(),
                "This minimal campaign runs completely standalone with zero base pack files.".to_string(),
            ],
            credits: vec![
                opts.name.to_uppercase(),
                format!("Created by {}", opts.author),
            ],
            music: None,
            unlocks_new_game_plus: true,
        }),
    );
    write_json(&dir.join("data/endings.json"), &endings, written)?;

    let mut dialogue = RecordTable::default();
    for (key, speaker, lines) in [
        (
            "guide.greeting",
            "Clearing Guide",
            vec![
                format!("Welcome to {}!", opts.name),
                "Take this Beacon Crest and ignite the stone shrine to the east.".to_string(),
            ],
        ),
        (
            "guide.again",
            "Clearing Guide",
            vec![
                "Your pack is live! Edit scripts/, maps/, and data/ to expand your story."
                    .to_string(),
            ],
        ),
        (
            "shrine.locked",
            "Mossy Shrine",
            vec![
                "An unlit stone basin sits beside an ancient carving. Speak with the Guide first."
                    .to_string(),
            ],
        ),
        (
            "shrine.prompt",
            "Mossy Shrine",
            vec!["Place the Beacon Crest inside the stone basin?".to_string()],
        ),
        (
            "shrine.complete",
            "Mossy Shrine",
            vec!["A clear amber flame blossoms across the clearing!".to_string()],
        ),
    ] {
        dialogue.0.insert(
            key.to_string(),
            RecordEntry::Value(DialogueEntry {
                speaker: Some(speaker.to_string()),
                portrait: None,
                lines,
            }),
        );
    }
    write_json(&dir.join("data/dialogue/starter.json"), &dialogue, written)?;

    let (w, h) = (16usize, 12usize);
    let mut bg2 = Vec::with_capacity(w * h);
    let mut bg1 = vec![pendulum_schema::TileCell::default(); w * h];
    let mut collision = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let border = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
            let path = (3..=12).contains(&x) && (5..=8).contains(&y);
            bg2.push(pendulum_schema::TileCell {
                tile: if border {
                    4
                } else if path {
                    3
                } else {
                    1
                },
                ..Default::default()
            });
            if border {
                collision[y * w + x] = true;
            }
        }
    }
    bg1[4 * w + 11] = pendulum_schema::TileCell {
        tile: 5,
        palette: 0,
        flip_x: false,
        flip_y: false,
        high_priority: true,
    };

    let map = MapDef {
        id: "opening_clearing".to_string(),
        name: format!("{} — Clearing", opts.name),
        width: w as u16,
        height: h as u16,
        tile_size: 16,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: None,
        palette: Some("starter_grove".to_string()),
        music: None,
        script: Some("opening_clearing".to_string()),
        tile_animations: Vec::new(),
        layers: vec![
            MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles: bg2,
            },
            MapLayer {
                name: "bg1".to_string(),
                z_order: 10,
                tileset: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                tiles: bg1,
            },
        ],
        collision,
        spawns: vec![MapSpawn {
            id: "start".to_string(),
            tile_x: 3,
            tile_y: 7,
            facing: "right".to_string(),
        }],
        exits: Vec::new(),
        actors: vec![
            ActorSpawn {
                id: "guide".to_string(),
                name: "Clearing Guide".to_string(),
                sprite: "sprites/guide".to_string(),
                tile_x: 7,
                tile_y: 6,
                solid: true,
                tint: [224, 176, 76, 255],
            },
            ActorSpawn {
                id: "shrine".to_string(),
                name: "Mossy Shrine".to_string(),
                sprite: "sprites/shrine".to_string(),
                tile_x: 11,
                tile_y: 5,
                solid: true,
                tint: [118, 214, 244, 255],
            },
        ],
    };
    write_json(&dir.join("maps/opening_clearing.json"), &map, written)?;

    let script = concat!(
        "# Starter Total Conversion event script\n\n",
        "handler init(\"opening_clearing\") {\n",
        "  if flag(\"lit_shrine\") {\n",
        "    set_actor_visible(\"guide\", true)\n",
        "  }\n",
        "}\n\n",
        "handler activate(\"guide\") {\n",
        "  if flag(\"met_guide\") {\n",
        "    say(\"guide.again\")\n",
        "  } else {\n",
        "    say(\"guide.greeting\")\n",
        "    set_flag(\"met_guide\", true)\n",
        "    give_item(\"item.beacon_crest\", 1)\n",
        "  }\n",
        "}\n\n",
        "handler activate(\"shrine\") {\n",
        "  if has_item(\"item.beacon_crest\", 1) {\n",
        "    choice(\"shrine.prompt\") {\n",
        "      option(\"Kindle waystone (View Ending)\") {\n",
        "        set_flag(\"lit_shrine\", true)\n",
        "        fade_screen(80, 10, 255, 240, 200)\n",
        "        fade_screen(0, 10, 0, 0, 0)\n",
        "        say(\"shrine.complete\")\n",
        "        trigger_ending(\"ending.first_horizon\")\n",
        "      }\n",
        "      option(\"Wait a moment\") {\n",
        "        say(\"guide.again\")\n",
        "      }\n",
        "    }\n",
        "  } else {\n",
        "    say(\"shrine.locked\")\n",
        "  }\n",
        "}\n",
    );
    write_text(
        &dir.join("scripts/opening_clearing.script"),
        script,
        written,
    )?;
    Ok(())
}

fn scaffold_addon(
    dir: &Path,
    opts: &ScaffoldOptions,
    dependency: &str,
    written: &mut Vec<PathBuf>,
) -> Result<(), ScaffoldError> {
    let manifest = PackManifest {
        id: opts.id.clone(),
        name: opts.name.clone(),
        version: "0.1.0".to_string(),
        author: opts.author.clone(),
        description: format!("{} — Addon mod extending '{dependency}'.", opts.name),
        schema_version: 1,
        replaces_base: false,
        dependencies: vec![dependency.to_string()],
        entry_map: None,
        entry_spawn: None,
    };
    write_json(&dir.join("pack.json"), &manifest, written)?;

    let mut items = RecordTable::default();
    items.0.insert(
        format!("item.{}_charm", opts.id),
        RecordEntry::Value(ItemDef {
            name: format!("{} Charm", opts.name),
            kind: ItemKind::Accessory,
            price: 100,
            power: 3,
            mp_restore: 0,
            revive: false,
            speed_bonus: 1,
            magic_bonus: 1,
            defense_bonus: 1,
            magic_defense_bonus: 1,
            equip_users: Vec::new(),
            cures_status: Vec::new(),
            description: format!("Original charm added by {}.", opts.name),
        }),
    );
    write_json(&dir.join("data/items.json"), &items, written)?;

    let mut dialogue = RecordTable::default();
    let mut entries = BTreeMap::new();
    entries.insert(
        format!("{}.note", opts.id),
        RecordEntry::Value(DialogueEntry {
            speaker: Some(opts.name.clone()),
            portrait: None,
            lines: vec![format!("Sample dialogue record from addon '{}'.", opts.id)],
        }),
    );
    dialogue.0 = entries;
    write_json(
        &dir.join(format!("data/dialogue/{}.json", opts.id)),
        &dialogue,
        written,
    )?;
    Ok(())
}

fn is_valid_id(id: &str) -> bool {
    if id.is_empty()
        || id.starts_with('-')
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return false;
    }
    let mut comps = Path::new(id).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn write_json<T: Serialize>(
    path: &Path,
    value: &T,
    written: &mut Vec<PathBuf>,
) -> Result<(), ScaffoldError> {
    let mut json = serde_json::to_string_pretty(value)?;
    json.push('\n');
    write_text(path, &json, written)
}

fn write_text(path: &Path, content: &str, written: &mut Vec<PathBuf>) -> Result<(), ScaffoldError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| ScaffoldError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::write(path, content).map_err(|source| ScaffoldError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    written.push(path.to_path_buf());
    Ok(())
}
