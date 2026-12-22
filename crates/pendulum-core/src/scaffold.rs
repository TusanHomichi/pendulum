use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use kit_pack::manifest::{MANIFEST_FILE, PackId, PackIdError, PackKind};
use pendulum_schema::{
    ActorSpawn, BlendMode, CharacterDef, CharacterStats, DialogueEntry, EndingDef, FlagDef,
    ItemDef, ItemKind, MapDef, MapKind, MapLayer, MapSpawn, ModFile, PaletteCycle, PaletteDef,
    PendulumExt, Rgba8, SpawnAnchor, TechDef, TechKind,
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
    #[error("invalid pack id '{0}': {1}")]
    InvalidPackId(String, #[source] PackIdError),
    #[error("pack name must not be empty")]
    EmptyPackName,
    #[error("invalid dependency pack id '{0}': {1}")]
    InvalidDependency(String, #[source] PackIdError),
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
    if let Err(error) = PackId::new(&opts.id) {
        return Err(ScaffoldError::InvalidPackId(opts.id.clone(), error));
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
        if let Err(error) = PackId::new(&d) {
            return Err(ScaffoldError::InvalidDependency(d, error));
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
        .find(|candidate| candidate.join("map.schema.json").is_file())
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
    // Root packs hold documents at their pack paths; overlays hold patches
    // of the same documents under `patches/`.
    let mut documents: Vec<(&str, String)> = pendulum_schema::spec::TABLES
        .iter()
        .map(|(doc, file)| (*doc, format!("/{file}")))
        .collect();
    let (dialogue, dialogue_dir) = pendulum_schema::spec::DIALOGUE;
    documents.push((dialogue, format!("/{dialogue_dir}/*.json")));
    for (doc, dir) in pendulum_schema::spec::FAMILIES {
        documents.push((doc, format!("/{dir}/*.json")));
    }
    let mut entries: Vec<serde_json::Value> = Vec::new();
    for (doc, pattern) in &documents {
        let stem = pendulum_schema::schema_stem(doc);
        entries.push(serde_json::json!({
            "fileMatch": [pattern],
            "url": format!("{base}/{stem}.schema.json")
        }));
        entries.push(serde_json::json!({
            "fileMatch": [format!("/{}{pattern}", kit_pack::content::PATCHES_DIR)],
            "url": format!("{base}/{stem}.patch.schema.json")
        }));
    }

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
    let mut manifest = ModFile::new(&opts.id, &opts.name, "0.1.0", PackKind::TotalConversion)
        .with_game(PendulumExt {
            entry_map: Some("opening_clearing".to_string()),
            entry_spawn: Some("start".to_string()),
        });
    manifest.authors = vec![opts.author.clone()];
    manifest.description = Some(format!("{} — Total Conversion campaign pack.", opts.name));
    write_json(&dir.join(MANIFEST_FILE), &manifest, written)?;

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
        reset_on_map_enter: false,
    };
    write_json(&dir.join("palettes/starter.json"), &palette, written)?;

    let mut techs = BTreeMap::new();
    techs.insert(
        "tech.ember_arc".to_string(),
        TechDef {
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
            revive: false,
            targets_allies: false,
            is_magic: true,
            steals_item: false,
            hit_count: 1,
            inflicts_status: Vec::new(),
            cures_status: Vec::new(),
            description: "Sweeping lantern spark striking one enemy.".to_string(),
        },
    );
    write_json(&dir.join("data/techs.json"), &techs, written)?;

    let mut items = BTreeMap::new();
    items.insert(
        "item.wooden_staff".to_string(),
        ItemDef {
            name: "Ashwood Staff".to_string(),
            kind: ItemKind::Weapon,
            price: 30,
            power: 5,
            magic_bonus: 2,
            equip_users: vec!["hero.voyager".to_string()],
            description: "Carved ashwood staff balanced for travel.".to_string(),
            ..ItemDef::default()
        },
    );
    items.insert(
        "item.traveler_tunic".to_string(),
        ItemDef {
            name: "Woven Cloak".to_string(),
            kind: ItemKind::Armor,
            price: 25,
            power: 4,
            defense_bonus: 1,
            description: "Lightweight wool cloak for misty evenings.".to_string(),
            ..ItemDef::default()
        },
    );
    items.insert(
        "item.meadow_tonic".to_string(),
        ItemDef {
            name: "Meadow Tonic".to_string(),
            kind: ItemKind::Consumable,
            price: 15,
            power: 50,
            description: "Restores 50 HP to one ally.".to_string(),
            ..ItemDef::default()
        },
    );
    items.insert(
        "item.beacon_crest".to_string(),
        ItemDef {
            name: "Beacon Crest".to_string(),
            kind: ItemKind::KeyItem,
            description: "Luminous stone token entrusted by the Clearing Guide.".to_string(),
            ..ItemDef::default()
        },
    );
    write_json(&dir.join("data/items.json"), &items, written)?;

    let mut chars = BTreeMap::new();
    chars.insert(
        "hero.voyager".to_string(),
        CharacterDef {
            name: "Aria".to_string(),
            sprite: "sprites/voyager".to_string(),
            portrait: None,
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
            hit: 0,
            evade: 0,
            starting_techs: vec!["tech.ember_arc".to_string()],
            learnable_techs: Vec::new(),
            starting_equipment: vec![
                "item.wooden_staff".to_string(),
                "item.traveler_tunic".to_string(),
            ],
            growth: None,
            exp_to_next: Vec::new(),
        },
    );
    write_json(&dir.join("data/characters.json"), &chars, written)?;

    let mut flags = BTreeMap::new();
    flags.insert(
        "met_guide".to_string(),
        FlagDef {
            description: "Player spoke with the Clearing Guide.".to_string(),
            default_value: false,
            legacy_address: None,
        },
    );
    flags.insert(
        "lit_shrine".to_string(),
        FlagDef {
            description: "Player ignited the opening waystone.".to_string(),
            default_value: false,
            legacy_address: None,
        },
    );
    write_json(&dir.join("data/flags.json"), &flags, written)?;

    let mut endings = BTreeMap::new();
    endings.insert(
        "ending.first_horizon".to_string(),
        EndingDef {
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
        },
    );
    write_json(&dir.join("data/endings.json"), &endings, written)?;

    let mut dialogue = BTreeMap::new();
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
        dialogue.insert(
            key.to_string(),
            DialogueEntry {
                speaker: Some(speaker.to_string()),
                portrait: None,
                lines,
            },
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
        bottom_blank_rows: 0,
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
                tiles: bg2,
            },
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
                tiles: bg1,
            },
        ],
        collision,
        spawns: vec![MapSpawn {
            id: "start".to_string(),
            tile_x: 3,
            tile_y: 7,
            facing: "right".to_string(),
            anchor: SpawnAnchor::Center,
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
    let mut manifest = ModFile::new(&opts.id, &opts.name, "0.1.0", PackKind::Overlay);
    manifest.authors = vec![opts.author.clone()];
    manifest.description = Some(format!(
        "{} — Addon mod extending '{dependency}'.",
        opts.name
    ));
    manifest
        .requires
        .insert(dependency.to_string(), "*".to_string());
    write_json(&dir.join(MANIFEST_FILE), &manifest, written)?;

    let key = key_segment(&opts.id);
    let mut items = BTreeMap::new();
    items.insert(
        format!("item.{key}_charm"),
        ItemDef {
            name: format!("{} Charm", opts.name),
            kind: ItemKind::Accessory,
            price: 100,
            power: 3,
            speed_bonus: 1,
            magic_bonus: 1,
            defense_bonus: 1,
            magic_defense_bonus: 1,
            description: format!("Original charm added by {}.", opts.name),
            ..ItemDef::default()
        },
    );
    let patches = Path::new(kit_pack::content::PATCHES_DIR);
    write_json(
        &dir.join(patches.join("data/items.json")),
        &serde_json::json!({ "$add": items }),
        written,
    )?;

    let mut dialogue = BTreeMap::new();
    dialogue.insert(
        format!("{key}.note"),
        DialogueEntry {
            speaker: Some(opts.name.clone()),
            portrait: None,
            lines: vec![format!("Sample dialogue record from addon '{}'.", opts.id)],
        },
    );
    write_json(
        &dir.join(patches.join(format!("data/dialogue/{}.json", opts.id))),
        &serde_json::json!({ "$add": dialogue }),
        written,
    )?;
    Ok(())
}

/// A record-key segment for `id`: pack ids may hold `-`, record keys may not.
fn key_segment(id: &str) -> String {
    id.replace('-', "_")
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
