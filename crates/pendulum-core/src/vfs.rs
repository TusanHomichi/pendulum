use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use pendulum_schema::{
    CharacterDef, DialogueEntry, EnemyAiAction, EnemyAiCondition, EnemyAiDef, EnemyDef, EraDef,
    FlagDef, ItemDef, MapDef, MinigameDef, MinigameKind, PackManifest, PaletteDef, RecordEntry,
    RecordTable, ShopDef, SpriteAnimDef, TechDef, TechKind,
};
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::script::{ScriptCondition, ScriptError, ScriptOp, ScriptProgram};
use crate::sim::can_character_equip;

#[derive(Debug, Error)]
pub enum ContentError {
    #[error("no content packs provided")]
    NoPacks,
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse JSON {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("pack '{pack}' depends on missing earlier pack '{dependency}'")]
    MissingDependency { pack: String, dependency: String },
    #[error("failed to parse script {path}: {source}")]
    Script {
        path: PathBuf,
        #[source]
        source: ScriptError,
    },
    #[error("entry map '{0}' was not found in any mounted pack")]
    MissingEntryMap(String),
    #[error("character '{character}' references missing tech '{tech}'")]
    MissingTech { character: String, tech: String },
    #[error("character '{character}' cannot learn tech '{tech}' via TP progression")]
    InvalidLearnableTech { character: String, tech: String },
    #[error("tech '{tech}' requires missing tech '{required}'")]
    MissingRequiredTech { tech: String, required: String },
    #[error("tech '{tech}' references missing participant '{character}'")]
    MissingTechParticipant { tech: String, character: String },
    #[error("tech '{tech}' lists duplicate participant '{character}'")]
    DuplicateTechParticipant { tech: String, character: String },
    #[error("tech '{tech}' participant_mp_costs length does not match participants length")]
    InvalidTechMpCosts { tech: String },
    #[error("character '{character}' references missing starting equipment '{item}'")]
    MissingStartingEquipment { character: String, item: String },
    #[error("character '{character}' cannot equip starting equipment '{item}'")]
    InvalidStartingEquipment { character: String, item: String },
    #[error("enemy '{enemy}' references missing item '{item}'")]
    MissingDropItem { enemy: String, item: String },
    #[error("enemy '{enemy}' references missing AI script '{ai_script}'")]
    MissingEnemyAi { enemy: String, ai_script: String },
    #[error("enemy AI '{ai_script}' has invalid rule: {reason}")]
    InvalidEnemyAi { ai_script: String, reason: String },
    #[error("shop '{shop}' references missing item '{item}'")]
    MissingShopItem { shop: String, item: String },
    #[error("script '{script}' encounter '{encounter}' references missing enemy '{enemy}'")]
    MissingEnemy {
        script: String,
        encounter: String,
        enemy: String,
    },
    #[error("script '{script}' references missing shop '{shop}'")]
    MissingShop { script: String, shop: String },
    #[error("era '{era}' references missing overworld map '{map}'")]
    MissingEraMap { era: String, map: String },
    #[error("era '{era}' references missing spawn '{spawn}' on map '{map}'")]
    MissingEraSpawn {
        era: String,
        map: String,
        spawn: String,
    },
    #[error("map '{map}' references unknown era '{era}'")]
    UnknownMapEra { map: String, era: String },
    #[error("script '{script}' references missing era '{era}'")]
    MissingEra { script: String, era: String },
    #[error("map '{map}' has invalid Mode 7 configuration: {reason}")]
    InvalidMode7Config { map: String, reason: String },
    #[error("map '{map}' has invalid wind hazard configuration: {reason}")]
    InvalidWindHazardConfig { map: String, reason: String },
    #[error("minigame '{minigame}' is invalid: {reason}")]
    InvalidMinigame { minigame: String, reason: String },
    #[error("script '{script}' references missing minigame '{minigame}'")]
    MissingMinigame { script: String, minigame: String },
}

/// One mounted pack directory with its validated manifest.
#[derive(Debug, Clone)]
pub struct MountedPack {
    pub root: PathBuf,
    pub manifest: PackManifest,
}

/// Layered Virtual File System over an ordered list of Pendulum content packs.
///
/// Later packs override earlier packs at both the file level and the record
/// level (by string ID inside `data/*.json`).
#[derive(Debug, Clone)]
pub struct ContentStack {
    packs: Vec<MountedPack>,
}

/// Merged, ready-to-simulate database produced by [`ContentStack::load_database`].
#[derive(Debug, Clone)]
pub struct GameDatabase {
    pub pack_ids: Vec<String>,
    pub entry_map: String,
    pub entry_spawn: Option<String>,
    pub characters: BTreeMap<String, CharacterDef>,
    pub enemies: BTreeMap<String, EnemyDef>,
    pub enemy_ai: BTreeMap<String, EnemyAiDef>,
    pub techs: BTreeMap<String, TechDef>,
    pub items: BTreeMap<String, ItemDef>,
    pub shops: BTreeMap<String, ShopDef>,
    pub eras: BTreeMap<String, EraDef>,
    pub minigames: BTreeMap<String, MinigameDef>,
    pub flags: BTreeMap<String, FlagDef>,
    pub dialogue: BTreeMap<String, DialogueEntry>,
    pub maps: BTreeMap<String, MapDef>,
    pub scripts: BTreeMap<String, ScriptProgram>,
    pub palettes: BTreeMap<String, PaletteDef>,
    pub sprite_anims: BTreeMap<String, SpriteAnimDef>,
}

impl ContentStack {
    /// Mounts pack directories in priority order (earliest = lowest priority).
    ///
    /// A pack with `replaces_base: true` clears any earlier packs before mounting.
    pub fn mount<I, P>(pack_dirs: I) -> Result<Self, ContentError>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut packs: Vec<MountedPack> = Vec::new();
        for dir in pack_dirs {
            let root = dir.as_ref().to_path_buf();
            let manifest_path = root.join("pack.json");
            let manifest: PackManifest = read_json(&manifest_path)?;

            if manifest.replaces_base {
                packs.clear();
            }

            for dep in &manifest.dependencies {
                if !packs.iter().any(|p| p.manifest.id == *dep) {
                    return Err(ContentError::MissingDependency {
                        pack: manifest.id,
                        dependency: dep.clone(),
                    });
                }
            }

            packs.push(MountedPack { root, manifest });
        }

        if packs.is_empty() {
            return Err(ContentError::NoPacks);
        }

        Ok(Self { packs })
    }

    pub fn packs(&self) -> &[MountedPack] {
        &self.packs
    }

    /// Resolves a relative path from the highest-priority pack that contains it.
    pub fn resolve_file(&self, rel_path: impl AsRef<Path>) -> Option<PathBuf> {
        let rel = rel_path.as_ref();
        self.packs
            .iter()
            .rev()
            .map(|pack| pack.root.join(rel))
            .find(|candidate| candidate.is_file())
    }

    /// Collects the highest-priority file path for every file under `rel_dir`
    /// matching `extension` across all mounted packs.
    pub fn collect_dir_files(
        &self,
        rel_dir: impl AsRef<Path>,
        extension: &str,
    ) -> Result<BTreeMap<String, PathBuf>, ContentError> {
        let mut files = BTreeMap::new();
        for pack in &self.packs {
            let dir = pack.root.join(rel_dir.as_ref());
            if !dir.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&dir).map_err(|source| ContentError::Io {
                path: dir.clone(),
                source,
            })? {
                let entry = entry.map_err(|source| ContentError::Io {
                    path: dir.clone(),
                    source,
                })?;
                let path = entry.path();
                if path.is_file()
                    && path.extension().and_then(|s| s.to_str()) == Some(extension)
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                {
                    files.insert(stem.to_string(), path);
                }
            }
        }
        Ok(files)
    }

    /// Loads and merges all tables, maps, scripts, and palettes across the stack.
    pub fn load_database(&self) -> Result<GameDatabase, ContentError> {
        let characters: BTreeMap<String, CharacterDef> =
            self.merge_table("data/characters.json")?;
        let enemies: BTreeMap<String, EnemyDef> = self.merge_table("data/enemies.json")?;
        let enemy_ai: BTreeMap<String, EnemyAiDef> = self.merge_table("data/enemy_ai.json")?;
        let techs: BTreeMap<String, TechDef> = self.merge_table("data/techs.json")?;
        let items: BTreeMap<String, ItemDef> = self.merge_table("data/items.json")?;
        let shops: BTreeMap<String, ShopDef> = self.merge_table("data/shops.json")?;
        let eras: BTreeMap<String, EraDef> = self.merge_table("data/eras.json")?;
        let minigames: BTreeMap<String, MinigameDef> = self.merge_table("data/minigames.json")?;
        let flags = self.merge_table("data/flags.json")?;
        let dialogue = self.merge_dialogue_dir("data/dialogue")?;

        validate_database_tables(&characters, &enemies, &enemy_ai, &techs, &items, &shops)?;

        let mut maps = BTreeMap::new();
        for (_stem, path) in self.collect_dir_files("maps", "json")? {
            let map: MapDef = read_json(&path)?;
            validate_map_mode7(&map)?;
            validate_map_wind_hazard(&map)?;
            maps.insert(map.id.clone(), map);
        }
        validate_eras_and_maps(&eras, &maps)?;
        validate_map_wind_hazard_targets(&maps)?;
        validate_minigames(&minigames, &items, &maps)?;

        let mut scripts = BTreeMap::new();
        for (stem, path) in self.collect_dir_files("scripts", "script")? {
            let src = fs::read_to_string(&path).map_err(|source| ContentError::Io {
                path: path.clone(),
                source,
            })?;
            let program = ScriptProgram::parse(&src)
                .map_err(|source| ContentError::Script { path, source })?;
            scripts.insert(stem, program);
        }
        for (script_id, program) in &scripts {
            for ops in program.handlers().values() {
                validate_script_references(
                    script_id, ops, &enemies, &shops, &eras, &minigames, &maps,
                )?;
            }
        }

        let mut palettes = BTreeMap::new();
        for (_stem, path) in self.collect_dir_files("assets/palettes", "json")? {
            let palette: PaletteDef = read_json(&path)?;
            palettes.insert(palette.id.clone(), palette);
        }

        let mut sprite_anims = BTreeMap::new();
        for (stem, path) in self.collect_dir_files("assets/sprites", "json")? {
            if !stem.ends_with(".anim") {
                continue;
            }
            let anim: SpriteAnimDef = read_json(&path)?;
            sprite_anims.insert(anim.id.clone(), anim);
        }

        let entry_map = self
            .packs
            .iter()
            .rev()
            .find_map(|p| p.manifest.entry_map.clone())
            .or_else(|| maps.keys().next().cloned())
            .ok_or_else(|| ContentError::MissingEntryMap("<none>".to_string()))?;

        if !maps.contains_key(&entry_map) {
            return Err(ContentError::MissingEntryMap(entry_map));
        }

        let entry_spawn = self
            .packs
            .iter()
            .rev()
            .find_map(|p| p.manifest.entry_spawn.clone());

        Ok(GameDatabase {
            pack_ids: self.packs.iter().map(|p| p.manifest.id.clone()).collect(),
            entry_map,
            entry_spawn,
            characters,
            enemies,
            enemy_ai,
            techs,
            items,
            shops,
            eras,
            minigames,
            flags,
            dialogue,
            maps,
            scripts,
            palettes,
            sprite_anims,
        })
    }

    fn merge_table<T: DeserializeOwned>(
        &self,
        rel_path: &str,
    ) -> Result<BTreeMap<String, T>, ContentError> {
        let mut merged = BTreeMap::new();
        for pack in &self.packs {
            let path = pack.root.join(rel_path);
            if !path.is_file() {
                continue;
            }
            let table: RecordTable<T> = read_json(&path)?;
            apply_record_table(&mut merged, table);
        }
        Ok(merged)
    }

    fn merge_dialogue_dir(
        &self,
        rel_dir: &str,
    ) -> Result<BTreeMap<String, DialogueEntry>, ContentError> {
        let mut merged = BTreeMap::new();
        for pack in &self.packs {
            let dir = pack.root.join(rel_dir);
            if !dir.is_dir() {
                continue;
            }
            let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
                .map_err(|source| ContentError::Io {
                    path: dir.clone(),
                    source,
                })?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
                .collect();
            entries.sort();
            for path in entries {
                let table: RecordTable<DialogueEntry> = read_json(&path)?;
                apply_record_table(&mut merged, table);
            }
        }
        Ok(merged)
    }
}

fn apply_record_table<T>(target: &mut BTreeMap<String, T>, table: RecordTable<T>) {
    for (id, entry) in table.0 {
        match entry {
            RecordEntry::Delete { delete: true } => {
                target.remove(&id);
            }
            RecordEntry::Delete { delete: false } => {}
            RecordEntry::Value(val) => {
                target.insert(id, val);
            }
        }
    }
}

fn validate_eras_and_maps(
    eras: &BTreeMap<String, EraDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for (era_id, era) in eras {
        let Some(map) = maps.get(&era.overworld_map) else {
            return Err(ContentError::MissingEraMap {
                era: era_id.clone(),
                map: era.overworld_map.clone(),
            });
        };
        if let Some(spawn_id) = &era.default_spawn
            && !map.spawns.iter().any(|sp| sp.id == *spawn_id)
        {
            return Err(ContentError::MissingEraSpawn {
                era: era_id.clone(),
                map: era.overworld_map.clone(),
                spawn: spawn_id.clone(),
            });
        }
    }
    for map in maps.values() {
        if let Some(era_id) = &map.era
            && !eras.contains_key(era_id)
        {
            return Err(ContentError::UnknownMapEra {
                map: map.id.clone(),
                era: era_id.clone(),
            });
        }
    }
    Ok(())
}

fn validate_script_references(
    script_id: &str,
    ops: &[ScriptOp],
    enemies: &BTreeMap<String, EnemyDef>,
    shops: &BTreeMap<String, ShopDef>,
    eras: &BTreeMap<String, EraDef>,
    minigames: &BTreeMap<String, MinigameDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for op in ops {
        match op {
            ScriptOp::StartBattle {
                encounter_id,
                enemies: encounter_enemies,
            } => {
                for enemy_id in encounter_enemies {
                    if !enemies.contains_key(enemy_id) {
                        return Err(ContentError::MissingEnemy {
                            script: script_id.to_string(),
                            encounter: encounter_id.clone(),
                            enemy: enemy_id.clone(),
                        });
                    }
                }
            }
            ScriptOp::StartMinigame { minigame_id } => {
                if !minigames.contains_key(minigame_id) {
                    return Err(ContentError::MissingMinigame {
                        script: script_id.to_string(),
                        minigame: minigame_id.clone(),
                    });
                }
            }
            ScriptOp::OpenShop { shop_id } => {
                if !shops.contains_key(shop_id) {
                    return Err(ContentError::MissingShop {
                        script: script_id.to_string(),
                        shop: shop_id.clone(),
                    });
                }
            }
            ScriptOp::SetEra { era_id } => {
                if !eras.contains_key(era_id) {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                }
            }
            ScriptOp::TravelEra { era_id, spawn_id } => {
                let Some(era) = eras.get(era_id) else {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                };
                if let Some(sid) = spawn_id
                    && let Some(map) = maps.get(&era.overworld_map)
                    && !map.spawns.iter().any(|sp| sp.id == *sid)
                {
                    return Err(ContentError::MissingEraSpawn {
                        era: era_id.clone(),
                        map: era.overworld_map.clone(),
                        spawn: sid.clone(),
                    });
                }
            }
            ScriptOp::If {
                condition,
                then_ops,
                else_ops,
                ..
            } => {
                if let ScriptCondition::Era(era_id) = condition
                    && !eras.contains_key(era_id)
                {
                    return Err(ContentError::MissingEra {
                        script: script_id.to_string(),
                        era: era_id.clone(),
                    });
                }
                validate_script_references(
                    script_id, then_ops, enemies, shops, eras, minigames, maps,
                )?;
                validate_script_references(
                    script_id, else_ops, enemies, shops, eras, minigames, maps,
                )?;
            }
            ScriptOp::Choice { options, .. } => {
                for option in options {
                    validate_script_references(
                        script_id,
                        &option.ops,
                        enemies,
                        shops,
                        eras,
                        minigames,
                        maps,
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_database_tables(
    characters: &BTreeMap<String, CharacterDef>,
    enemies: &BTreeMap<String, EnemyDef>,
    enemy_ai: &BTreeMap<String, EnemyAiDef>,
    techs: &BTreeMap<String, TechDef>,
    items: &BTreeMap<String, ItemDef>,
    shops: &BTreeMap<String, ShopDef>,
) -> Result<(), ContentError> {
    for (char_id, character) in characters {
        for tech_id in &character.starting_techs {
            if !techs.contains_key(tech_id) {
                return Err(ContentError::MissingTech {
                    character: char_id.clone(),
                    tech: tech_id.clone(),
                });
            }
        }
        for entry in &character.learnable_techs {
            let Some(tech) = techs.get(&entry.tech_id) else {
                return Err(ContentError::MissingTech {
                    character: char_id.clone(),
                    tech: entry.tech_id.clone(),
                });
            };
            if tech.kind != TechKind::Single
                || (!tech.participants.is_empty()
                    && !tech.participants.iter().any(|p| p == char_id))
            {
                return Err(ContentError::InvalidLearnableTech {
                    character: char_id.clone(),
                    tech: entry.tech_id.clone(),
                });
            }
        }
        for item_id in &character.starting_equipment {
            let Some(item) = items.get(item_id) else {
                return Err(ContentError::MissingStartingEquipment {
                    character: char_id.clone(),
                    item: item_id.clone(),
                });
            };
            if !can_character_equip(item, char_id) {
                return Err(ContentError::InvalidStartingEquipment {
                    character: char_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
    }
    for (tech_id, tech) in techs {
        for req_id in &tech.required_techs {
            if !techs.contains_key(req_id) {
                return Err(ContentError::MissingRequiredTech {
                    tech: tech_id.clone(),
                    required: req_id.clone(),
                });
            }
        }
        let mut seen_participants = Vec::with_capacity(tech.participants.len());
        for participant in &tech.participants {
            if !characters.contains_key(participant) {
                return Err(ContentError::MissingTechParticipant {
                    tech: tech_id.clone(),
                    character: participant.clone(),
                });
            }
            if seen_participants.contains(&participant) {
                return Err(ContentError::DuplicateTechParticipant {
                    tech: tech_id.clone(),
                    character: participant.clone(),
                });
            }
            seen_participants.push(participant);
        }
        if !tech.participant_mp_costs.is_empty()
            && tech.participant_mp_costs.len() != tech.participants.len()
        {
            return Err(ContentError::InvalidTechMpCosts {
                tech: tech_id.clone(),
            });
        }
    }
    for (enemy_id, enemy) in enemies {
        for item_id in [&enemy.drop_item, &enemy.charm_item].into_iter().flatten() {
            if !items.contains_key(item_id) {
                return Err(ContentError::MissingDropItem {
                    enemy: enemy_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
        if let Some(ai_id) = &enemy.ai_script
            && !enemy_ai.contains_key(ai_id)
        {
            return Err(ContentError::MissingEnemyAi {
                enemy: enemy_id.clone(),
                ai_script: ai_id.clone(),
            });
        }
    }
    for (ai_id, ai_def) in enemy_ai {
        for rule in ai_def.turn_rules.iter().chain(ai_def.counter_rules.iter()) {
            match rule.condition {
                EnemyAiCondition::TurnModulo { every: 0, .. } => {
                    return Err(ContentError::InvalidEnemyAi {
                        ai_script: ai_id.clone(),
                        reason: "turn_modulo.every must be >= 1".to_string(),
                    });
                }
                EnemyAiCondition::HpBelowPct { pct } | EnemyAiCondition::HpAtOrAbovePct { pct }
                    if pct > 100 =>
                {
                    return Err(ContentError::InvalidEnemyAi {
                        ai_script: ai_id.clone(),
                        reason: format!("HP percentage {pct} exceeds 100"),
                    });
                }
                _ => {}
            }
            if let EnemyAiAction::ReviveMultipartPart { hp_pct, .. } = rule.action
                && (hp_pct == 0 || hp_pct > 100)
            {
                return Err(ContentError::InvalidEnemyAi {
                    ai_script: ai_id.clone(),
                    reason: format!("revive_multipart_part hp_pct {hp_pct} must be in 1..=100"),
                });
            }
        }
    }
    for (shop_id, shop) in shops {
        for item_id in &shop.items {
            if !items.contains_key(item_id) {
                return Err(ContentError::MissingShopItem {
                    shop: shop_id.clone(),
                    item: item_id.clone(),
                });
            }
        }
    }
    Ok(())
}

fn validate_map_mode7(map: &MapDef) -> Result<(), ContentError> {
    let Some(cfg) = &map.mode7 else {
        return Ok(());
    };
    let err = |reason: String| ContentError::InvalidMode7Config {
        map: map.id.clone(),
        reason,
    };
    if !cfg.horizon_fraction.is_finite() || !(0.05..=0.75).contains(&cfg.horizon_fraction) {
        return Err(err(format!(
            "horizon_fraction {} must be in 0.05..=0.75",
            cfg.horizon_fraction
        )));
    }
    if !cfg.focal_length.is_finite() || cfg.focal_length <= 0.0 {
        return Err(err(format!(
            "focal_length {} must be positive and finite",
            cfg.focal_length
        )));
    }
    if !cfg.cruise_altitude_px.is_finite() || cfg.cruise_altitude_px <= 0.0 {
        return Err(err(format!(
            "cruise_altitude_px {} must be positive and finite",
            cfg.cruise_altitude_px
        )));
    }
    if !cfg.fog_strength.is_finite() || !(0.0..=1.0).contains(&cfg.fog_strength) {
        return Err(err(format!(
            "fog_strength {} must be in 0.0..=1.0",
            cfg.fog_strength
        )));
    }
    if let Some([vx, vy]) = cfg.vehicle_spawn
        && (vx >= map.width || vy >= map.height)
    {
        return Err(err(format!(
            "vehicle_spawn [{vx}, {vy}] exceeds map bounds {}x{}",
            map.width, map.height
        )));
    }
    for zone in &cfg.landing_zones {
        if zone.width == 0
            || zone.height == 0
            || u32::from(zone.tile_x) + u32::from(zone.width) > u32::from(map.width)
            || u32::from(zone.tile_y) + u32::from(zone.height) > u32::from(map.height)
        {
            return Err(err(format!(
                "landing zone '{}' at ({}, {}) {}x{} exceeds map bounds {}x{}",
                zone.id, zone.tile_x, zone.tile_y, zone.width, zone.height, map.width, map.height
            )));
        }
    }
    Ok(())
}

fn validate_map_wind_hazard(map: &MapDef) -> Result<(), ContentError> {
    let Some(cfg) = &map.wind_hazard else {
        return Ok(());
    };
    let err = |reason: String| ContentError::InvalidWindHazardConfig {
        map: map.id.clone(),
        reason,
    };
    if cfg.gust_ticks == 0 {
        return Err(err("gust_ticks must be >= 1".to_string()));
    }
    if cfg.push_x_subpx == 0 && cfg.push_y_subpx == 0 {
        return Err(err(
            "push_x_subpx and push_y_subpx cannot both be zero".to_string()
        ));
    }
    for (label, zone) in cfg
        .shelter_zones
        .iter()
        .map(|z| ("shelter_zone", z))
        .chain(cfg.slip_zones.iter().map(|z| ("slip_zone", z)))
    {
        if zone.width == 0
            || zone.height == 0
            || u32::from(zone.tile_x) + u32::from(zone.width) > u32::from(map.width)
            || u32::from(zone.tile_y) + u32::from(zone.height) > u32::from(map.height)
        {
            return Err(err(format!(
                "{label} '{}' at ({}, {}) {}x{} exceeds map bounds {}x{}",
                zone.id, zone.tile_x, zone.tile_y, zone.width, zone.height, map.width, map.height
            )));
        }
    }
    if !cfg.slip_zones.is_empty() && cfg.slip_reset_spawn.is_none() {
        return Err(err(
            "slip_zones requires slip_reset_spawn to be specified".to_string()
        ));
    }
    Ok(())
}

fn validate_map_wind_hazard_targets(maps: &BTreeMap<String, MapDef>) -> Result<(), ContentError> {
    for map in maps.values() {
        let Some(cfg) = &map.wind_hazard else {
            continue;
        };
        let err = |reason: String| ContentError::InvalidWindHazardConfig {
            map: map.id.clone(),
            reason,
        };
        let target_map = match &cfg.slip_reset_map {
            Some(target_id) => maps.get(target_id).ok_or_else(|| {
                err(format!(
                    "slip_reset_map '{target_id}' does not exist in loaded maps"
                ))
            })?,
            None => map,
        };
        if let Some(spawn_id) = &cfg.slip_reset_spawn
            && !target_map.spawns.iter().any(|sp| sp.id == *spawn_id)
        {
            return Err(err(format!(
                "slip_reset_spawn '{spawn_id}' not found on map '{}'",
                target_map.id
            )));
        }
    }
    Ok(())
}

fn validate_minigames(
    minigames: &BTreeMap<String, MinigameDef>,
    items: &BTreeMap<String, ItemDef>,
    maps: &BTreeMap<String, MapDef>,
) -> Result<(), ContentError> {
    for (id, mg) in minigames {
        let err = |reason: String| ContentError::InvalidMinigame {
            minigame: id.clone(),
            reason,
        };
        if let Some(item_id) = &mg.reward_item {
            if !items.contains_key(item_id) {
                return Err(err(format!("reward_item '{item_id}' does not exist")));
            }
            if mg.reward_item_count == 0 {
                return Err(err("reward_item_count must be >= 1".to_string()));
            }
        }
        if mg.first_win_only_item && mg.win_flag.is_none() {
            return Err(err(
                "first_win_only_item requires win_flag to be set".to_string()
            ));
        }

        match &mg.kind {
            MinigameKind::Mode7Race(cfg) => {
                let Some(track) = maps.get(&cfg.track_map) else {
                    return Err(err(format!("track_map '{}' does not exist", cfg.track_map)));
                };
                if track.mode7.is_none() {
                    return Err(err(format!(
                        "track_map '{}' must define mode7 settings",
                        cfg.track_map
                    )));
                }
                if cfg.start_tile_x >= track.width || cfg.start_tile_y >= track.height {
                    return Err(err(format!(
                        "start_tile ({}, {}) exceeds track_map '{}' bounds {}x{}",
                        cfg.start_tile_x,
                        cfg.start_tile_y,
                        cfg.track_map,
                        track.width,
                        track.height
                    )));
                }
                if cfg.road_half_width_px < 16 {
                    return Err(err("road_half_width_px must be >= 16".to_string()));
                }
                if cfg.course_length_px < 64 {
                    return Err(err("course_length_px must be >= 64".to_string()));
                }
                if cfg.base_speed_subpx == 0
                    || cfg.boost_speed_subpx < cfg.base_speed_subpx
                    || cfg.steer_speed_subpx == 0
                    || cfg.rival_speed_subpx == 0
                {
                    return Err(err(
                        "race speeds and steer_speed_subpx must be positive (and boost >= base)"
                            .to_string(),
                    ));
                }
                if cfg.time_limit_ticks < 60 {
                    return Err(err("time_limit_ticks must be >= 60".to_string()));
                }
                if cfg.boost_charges > 0 && cfg.boost_duration_ticks == 0 {
                    return Err(err(
                        "boost_duration_ticks must be >= 1 when boost_charges > 0".to_string(),
                    ));
                }
            }
            MinigameKind::TimedReflex(cfg) => {
                if cfg.rounds == 0 {
                    return Err(err("rounds must be >= 1".to_string()));
                }
                if cfg.cursor_speed == 0 || cfg.cursor_speed > 500 {
                    return Err(err("cursor_speed must be in 1..=500".to_string()));
                }
                if cfg.perfect_half_width > cfg.good_half_width || cfg.good_half_width > 500 {
                    return Err(err(
                        "sweet spot widths must satisfy perfect <= good <= 500".to_string()
                    ));
                }
                if cfg.round_time_ticks < 30 {
                    return Err(err("round_time_ticks must be >= 30".to_string()));
                }
                if cfg.good_points == 0 || cfg.perfect_points < cfg.good_points {
                    return Err(err(
                        "good_points must be > 0 and perfect_points >= good_points".to_string(),
                    ));
                }
                let max_score = u32::from(cfg.rounds).saturating_mul(cfg.perfect_points);
                if cfg.target_score == 0 || cfg.target_score > max_score {
                    return Err(err(format!(
                        "target_score {} must be in 1..={max_score}",
                        cfg.target_score
                    )));
                }
            }
        }
    }
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, ContentError> {
    let text = fs::read_to_string(path).map_err(|source| ContentError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| ContentError::Json {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-vfs-{label}-{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn record_merge_and_tombstone_override_work() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mod_dir = temp_dir("mod");
        fs::create_dir_all(mod_dir.join("data")).unwrap();

        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "balance_mod",
              "name": "Balance Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/items.json"),
            r#"{
              "item.tonic": { "_delete": true },
              "item.chronoglass": {
                "name": "Chronoglass",
                "kind": "key_item",
                "price": 0,
                "power": 0,
                "description": "Added by mod."
              }
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/shops.json"),
            r#"{
              "shop.clockwork_armory": {
                "name": "Clockwork Armory & Apothecary",
                "items": ["item.ether"]
              },
              "shop.square": {
                "name": "Square Merchant",
                "items": ["item.chronoglass"]
              },
              "shop.removed": { "_delete": true }
            }"#,
        )
        .unwrap();

        fs::create_dir_all(mod_dir.join("assets/sprites")).unwrap();
        fs::write(
            mod_dir.join("assets/sprites/pc_0.anim.json"),
            r#"{
              "id": "pc_0",
              "sheet": "assets/sprites/pc_0.png",
              "palette": "spr_000",
              "clips": {}
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let db = stack.load_database().expect("load merged db");

        assert!(!db.items.contains_key("item.tonic"));
        assert!(db.items.contains_key("item.brass_key"));
        assert!(db.items.contains_key("item.chronoglass"));
        assert_eq!(db.shops.len(), 2);
        assert!(db.shops.contains_key("shop.clockwork_armory"));
        assert_eq!(db.shops["shop.square"].items, vec!["item.chronoglass"]);
        assert_eq!(db.sprite_anims["pc_0"].sheet, "assets/sprites/pc_0.png");

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_character_with_missing_starting_tech() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mod_dir = temp_dir("missing-tech");
        fs::create_dir_all(mod_dir.join("data")).unwrap();

        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "broken_tech_mod",
              "name": "Broken Tech Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/techs.json"),
            r#"{
              "tech.whirlwind": { "_delete": true }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("deleting a referenced starting_tech must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingTech {
                    ref character,
                    ref tech
                } if character == "hero.traveler" && tech == "tech.whirlwind"
            ),
            "unexpected error: {err:?}"
        );

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_enemy_with_missing_drop_item() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mod_dir = temp_dir("missing-drop");
        fs::create_dir_all(mod_dir.join("data")).unwrap();

        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "broken_drop_mod",
              "name": "Broken Drop Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/items.json"),
            r#"{
              "item.tonic": { "_delete": true }
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/enemies.json"),
            r#"{
              "enemy.clockwork_beetle": {
                "name": "Clockwork Beetle",
                "sprite": "sprites/beetle",
                "stats": {
                  "hp": 42,
                  "mp": 0,
                  "power": 9,
                  "speed": 8,
                  "magic": 4,
                  "defense": 7,
                  "magic_defense": 5
                },
                "exp": 12,
                "gold": 25,
                "tech_points": 2,
                "drop_item": "item.tonic"
              }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("enemy drop_item deleted by mod must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingDropItem {
                    ref enemy,
                    ref item
                } if enemy == "enemy.clockwork_beetle" && item == "item.tonic"
            ),
            "unexpected error: {err:?}"
        );

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_script_start_battle_with_missing_enemy() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mod_dir = temp_dir("missing-enemy");
        fs::create_dir_all(mod_dir.join("data")).unwrap();

        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "broken_enemy_mod",
              "name": "Broken Enemy Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("data/enemies.json"),
            r#"{
              "enemy.clockwork_beetle": { "_delete": true }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("deleting a script-referenced enemy must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingEnemy {
                    ref script,
                    ref encounter,
                    ref enemy
                } if script == "fairground_plaza"
                    && encounter == "fairground_beetles"
                    && enemy == "enemy.clockwork_beetle"
            ),
            "unexpected error: {err:?}"
        );

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_script_open_shop_with_missing_shop() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mod_dir = temp_dir("missing-shop");
        fs::create_dir_all(mod_dir.join("scripts")).unwrap();

        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "broken_shop_mod",
              "name": "Broken Shop Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();

        fs::write(
            mod_dir.join("scripts/clockwork_square.script"),
            r#"
              handler activate("clockmaker") {
                open_shop("shop.missing")
              }
            "#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("script opening a missing shop must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingShop {
                    ref script,
                    ref shop
                } if script == "clockwork_square" && shop == "shop.missing"
            ),
            "unexpected error: {err:?}"
        );

        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_character_with_missing_or_non_equippable_starting_equipment() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let mod_missing = temp_dir("missing-start-equip");
        fs::create_dir_all(mod_missing.join("data")).unwrap();
        fs::write(
            mod_missing.join("pack.json"),
            r#"{
              "id": "broken_start_equip_mod",
              "name": "Broken Start Equip Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();
        fs::write(
            mod_missing.join("data/items.json"),
            r#"{
              "item.iron_blade": { "_delete": true }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_missing]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("deleting starting_equipment item must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingStartingEquipment {
                    ref character,
                    ref item
                } if character == "hero.traveler" && item == "item.iron_blade"
            ),
            "unexpected error: {err:?}"
        );
        let _ = fs::remove_dir_all(&mod_missing);

        let mod_invalid = temp_dir("invalid-start-equip");
        fs::create_dir_all(mod_invalid.join("data")).unwrap();
        fs::write(
            mod_invalid.join("pack.json"),
            r#"{
              "id": "invalid_start_equip_mod",
              "name": "Invalid Start Equip Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();
        fs::write(
            mod_invalid.join("data/characters.json"),
            r#"{
              "hero.traveler": {
                "name": "Rowan",
                "sprite": "sprites/traveler",
                "base_stats": {
                  "hp": 96,
                  "mp": 14,
                  "power": 12,
                  "speed": 12,
                  "magic": 8,
                  "defense": 10,
                  "magic_defense": 8
                },
                "starting_techs": ["tech.whirlwind"],
                "starting_equipment": ["item.tonic"]
              }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_invalid]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("non-equippable starting_equipment item must fail database load");
        assert!(
            matches!(
                err,
                ContentError::InvalidStartingEquipment {
                    ref character,
                    ref item
                } if character == "hero.traveler" && item == "item.tonic"
            ),
            "unexpected error: {err:?}"
        );
        let _ = fs::remove_dir_all(&mod_invalid);
    }

    #[test]
    fn rejects_character_with_user_restricted_starting_equipment() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let mod_dir = temp_dir("restricted-start-equip");
        fs::create_dir_all(mod_dir.join("data")).unwrap();
        fs::write(
            mod_dir.join("pack.json"),
            r#"{
              "id": "restricted_start_equip_mod",
              "name": "Restricted Start Equip Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();
        fs::write(
            mod_dir.join("data/characters.json"),
            r#"{
              "hero.traveler": {
                "name": "Rowan",
                "sprite": "sprites/traveler",
                "base_stats": {
                  "hp": 96,
                  "mp": 14,
                  "power": 12,
                  "speed": 12,
                  "magic": 8,
                  "defense": 10,
                  "magic_defense": 8
                },
                "starting_techs": ["tech.whirlwind"],
                "starting_equipment": ["item.spark_wrench"]
              }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("user-restricted starting_equipment must fail database load");
        assert!(
            matches!(
                err,
                ContentError::InvalidStartingEquipment {
                    ref character,
                    ref item
                } if character == "hero.traveler" && item == "item.spark_wrench"
            ),
            "unexpected error: {err:?}"
        );
        let _ = fs::remove_dir_all(&mod_dir);
    }

    #[test]
    fn rejects_shop_with_missing_item() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let mod_deleted = temp_dir("missing-shop-item-deleted");
        fs::create_dir_all(mod_deleted.join("data")).unwrap();
        fs::write(
            mod_deleted.join("pack.json"),
            r#"{
              "id": "broken_shop_deleted_item_mod",
              "name": "Broken Shop Deleted Item Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();
        fs::write(
            mod_deleted.join("data/items.json"),
            r#"{
              "item.ether": { "_delete": true }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_deleted]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("shop stocking deleted item must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingShopItem {
                    ref shop,
                    ref item
                } if shop == "shop.clockwork_armory" && item == "item.ether"
            ),
            "unexpected error: {err:?}"
        );
        let _ = fs::remove_dir_all(&mod_deleted);

        let mod_unknown = temp_dir("missing-shop-item-unknown");
        fs::create_dir_all(mod_unknown.join("data")).unwrap();
        fs::write(
            mod_unknown.join("pack.json"),
            r#"{
              "id": "broken_shop_unknown_item_mod",
              "name": "Broken Shop Unknown Item Mod",
              "version": "0.1.0",
              "author": "Test",
              "dependencies": ["sandbox"]
            }"#,
        )
        .unwrap();
        fs::write(
            mod_unknown.join("data/shops.json"),
            r#"{
              "shop.bad": {
                "name": "Broken Shop",
                "items": ["item.missing"]
              }
            }"#,
        )
        .unwrap();

        let stack = ContentStack::mount([&base_dir, &mod_unknown]).expect("mount stack");
        let err = stack
            .load_database()
            .expect_err("shop stocking unknown item must fail database load");
        assert!(
            matches!(
                err,
                ContentError::MissingShopItem {
                    ref shop,
                    ref item
                } if shop == "shop.bad" && item == "item.missing"
            ),
            "unexpected error: {err:?}"
        );
        let _ = fs::remove_dir_all(&mod_unknown);
    }

    #[test]
    fn rejects_invalid_learnable_tech_combo_refs_and_enemy_ai_rules() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let check_err =
            |label: &str, rel_path: &str, json: &str, pred: &dyn Fn(&ContentError) -> bool| {
                let mod_dir = temp_dir(label);
                fs::create_dir_all(mod_dir.join("data")).unwrap();
                fs::write(
                    mod_dir.join("pack.json"),
                    r#"{
                  "id": "invalid_mod",
                  "name": "Invalid Mod",
                  "version": "0.1.0",
                  "author": "Test",
                  "dependencies": ["sandbox"]
                }"#,
                )
                .unwrap();
                fs::write(mod_dir.join(rel_path), json).unwrap();
                let err = ContentStack::mount([&base_dir, &mod_dir])
                    .expect("mount")
                    .load_database()
                    .expect_err("invalid mod must fail database load");
                let _ = fs::remove_dir_all(&mod_dir);
                assert!(pred(&err), "{label} produced unexpected error: {err:?}");
            };

        check_err(
            "invalid-learnable-dual",
            "data/characters.json",
            r#"{
              "hero.traveler": {
                "name": "Rowan",
                "sprite": "sprites/traveler",
                "base_stats": {
                  "hp": 96, "mp": 14, "power": 12, "speed": 12,
                  "magic": 8, "defense": 10, "magic_defense": 8
                },
                "starting_techs": ["tech.whirlwind"],
                "learnable_techs": [{ "tech_id": "tech.volt_cyclone", "tp_required": 4 }],
                "starting_equipment": ["item.iron_blade"]
              }
            }"#,
            &|e| matches!(e, ContentError::InvalidLearnableTech { character, tech } if character == "hero.traveler" && tech == "tech.volt_cyclone"),
        );

        check_err(
            "missing-required-tech",
            "data/techs.json",
            r#"{
              "tech.bad_combo": {
                "name": "Bad Combo",
                "kind": "dual",
                "mp_cost": 4,
                "power": 20,
                "aoe": { "shape": "single" },
                "participants": ["hero.traveler", "hero.tinkerer"],
                "required_techs": ["tech.nonexistent"]
              }
            }"#,
            &|e| matches!(e, ContentError::MissingRequiredTech { tech, required } if tech == "tech.bad_combo" && required == "tech.nonexistent"),
        );

        check_err(
            "missing-participant",
            "data/techs.json",
            r#"{
              "tech.bad_combo": {
                "name": "Bad Combo",
                "kind": "dual",
                "mp_cost": 4,
                "power": 20,
                "aoe": { "shape": "single" },
                "participants": ["hero.traveler", "hero.nobody"]
              }
            }"#,
            &|e| matches!(e, ContentError::MissingTechParticipant { tech, character } if tech == "tech.bad_combo" && character == "hero.nobody"),
        );

        check_err(
            "duplicate-participant",
            "data/techs.json",
            r#"{
              "tech.bad_combo": {
                "name": "Bad Combo",
                "kind": "dual",
                "mp_cost": 4,
                "power": 20,
                "aoe": { "shape": "single" },
                "participants": ["hero.traveler", "hero.traveler"]
              }
            }"#,
            &|e| matches!(e, ContentError::DuplicateTechParticipant { tech, character } if tech == "tech.bad_combo" && character == "hero.traveler"),
        );

        check_err(
            "invalid-mp-costs",
            "data/techs.json",
            r#"{
              "tech.bad_combo": {
                "name": "Bad Combo",
                "kind": "dual",
                "mp_cost": 4,
                "participant_mp_costs": [2],
                "power": 20,
                "aoe": { "shape": "single" },
                "participants": ["hero.traveler", "hero.tinkerer"]
              }
            }"#,
            &|e| matches!(e, ContentError::InvalidTechMpCosts { tech } if tech == "tech.bad_combo"),
        );

        check_err(
            "missing-enemy-ai",
            "data/enemies.json",
            r#"{
              "enemy.bad": {
                "name": "Bad",
                "sprite": "sprites/beetle",
                "stats": { "hp": 20, "mp": 0, "power": 5, "speed": 5, "magic": 2, "defense": 3, "magic_defense": 3 },
                "exp": 1,
                "gold": 1,
                "tech_points": 1,
                "ai_script": "ai.nonexistent"
              }
            }"#,
            &|e| matches!(e, ContentError::MissingEnemyAi { enemy, ai_script } if enemy == "enemy.bad" && ai_script == "ai.nonexistent"),
        );

        check_err(
            "invalid-enemy-ai-modulo",
            "data/enemy_ai.json",
            r#"{
              "ai.bad": {
                "turn_rules": [
                  {
                    "condition": { "kind": "turn_modulo", "every": 0, "offset": 0 },
                    "action": { "kind": "attack" }
                  }
                ]
              }
            }"#,
            &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
        );

        check_err(
            "invalid-enemy-ai-pct",
            "data/enemy_ai.json",
            r#"{
              "ai.bad": {
                "turn_rules": [
                  {
                    "condition": { "kind": "hp_below_pct", "pct": 120 },
                    "action": { "kind": "attack" }
                  }
                ]
              }
            }"#,
            &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
        );

        check_err(
            "invalid-enemy-ai-revive-pct",
            "data/enemy_ai.json",
            r#"{
              "ai.bad": {
                "turn_rules": [
                  {
                    "condition": { "kind": "always" },
                    "action": { "kind": "revive_multipart_part", "label": "Fix", "hp_pct": 0 }
                  }
                ]
              }
            }"#,
            &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
        );
    }

    #[test]
    fn rejects_invalid_mode7_map_configs() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let check_map_err = |label: &str, mode7_json: &str| {
            let mod_dir = temp_dir(label);
            fs::create_dir_all(mod_dir.join("maps")).unwrap();
            fs::write(
                mod_dir.join("pack.json"),
                format!(
                    r#"{{
                      "id": "{label}",
                      "name": "{label}",
                      "version": "0.1.0",
                      "author": "Test",
                      "dependencies": ["sandbox"]
                    }}"#
                ),
            )
            .unwrap();
            fs::write(
                mod_dir.join("maps/bad_overworld.json"),
                format!(
                    r#"{{
                      "id": "bad_overworld",
                      "name": "Bad Overworld",
                      "width": 8,
                      "height": 8,
                      "tile_size": 16,
                      "kind": "overworld",
                      "mode7": {mode7_json},
                      "layers": [],
                      "collision": [{}]
                    }}"#,
                    vec!["false"; 64].join(",")
                ),
            )
            .unwrap();

            let stack = ContentStack::mount([&base_dir, &mod_dir]).expect("mount");
            let err = stack.load_database().expect_err("expected invalid mode7");
            let _ = fs::remove_dir_all(&mod_dir);
            assert!(
                matches!(err, ContentError::InvalidMode7Config { ref map, .. } if map == "bad_overworld"),
                "unexpected error for {label}: {err}"
            );
        };

        check_map_err("mode7-bad-horizon", r#"{"horizon_fraction": 0.9}"#);
        check_map_err("mode7-bad-spawn", r#"{"vehicle_spawn": [8, 2]}"#);
        check_map_err(
            "mode7-bad-zone",
            r#"{"landing_zones": [{"id": "z", "tile_x": 6, "tile_y": 6, "width": 3, "height": 1}]}"#,
        );
    }

    #[test]
    fn rejects_invalid_era_definitions_and_nested_choice_references() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let run_mod = |label: &str, files: &[(&str, &str)]| -> ContentError {
            let mod_dir = temp_dir(label);
            fs::create_dir_all(mod_dir.join("data")).unwrap();
            fs::write(
                mod_dir.join("pack.json"),
                format!(
                    r#"{{
                      "id": "{label}",
                      "name": "{label}",
                      "version": "0.1.0",
                      "author": "Test",
                      "dependencies": ["sandbox"]
                    }}"#
                ),
            )
            .unwrap();
            for (rel, body) in files {
                let p = mod_dir.join(rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, body).unwrap();
            }
            let err = ContentStack::mount([&base_dir, &mod_dir])
                .expect("mount")
                .load_database()
                .expect_err("expected validation failure");
            let _ = fs::remove_dir_all(&mod_dir);
            err
        };

        let missing_map_err = run_mod(
            "era-missing-map",
            &[(
                "data/eras.json",
                r#"{"era.bad":{"name":"Bad","overworld_map":"missing_map"}}"#,
            )],
        );
        assert!(matches!(
            missing_map_err,
            ContentError::MissingEraMap { ref era, ref map } if era == "era.bad" && map == "missing_map"
        ));

        let missing_spawn_err = run_mod(
            "era-missing-spawn",
            &[(
                "data/eras.json",
                r#"{"era.bad":{"name":"Bad","overworld_map":"clockwork_square","default_spawn":"no_spawn"}}"#,
            )],
        );
        assert!(matches!(
            missing_spawn_err,
            ContentError::MissingEraSpawn { ref era, ref map, ref spawn }
                if era == "era.bad" && map == "clockwork_square" && spawn == "no_spawn"
        ));

        let unknown_map_era_err = run_mod(
            "map-unknown-era",
            &[(
                "maps/bad_era_map.json",
                &format!(
                    r#"{{"id":"bad_era_map","name":"Bad Era Map","width":2,"height":2,"era":"era.nope","layers":[],"collision":[{}]}}"#,
                    ["false"; 4].join(",")
                ),
            )],
        );
        assert!(matches!(
            unknown_map_era_err,
            ContentError::UnknownMapEra { ref map, ref era } if map == "bad_era_map" && era == "era.nope"
        ));

        let missing_script_era_err = run_mod(
            "script-missing-era",
            &[(
                "scripts/clockwork_square.script",
                r#"
                  handler activate("clockmaker") {
                    choice("clockmaker.again") {
                      option("Jump") {
                        travel_era("era.unknown")
                      }
                      option("Stay") {
                        say("clockmaker.again")
                      }
                    }
                  }
                "#,
            )],
        );
        assert!(matches!(
            missing_script_era_err,
            ContentError::MissingEra { ref script, ref era } if script == "clockwork_square" && era == "era.unknown"
        ));

        let nested_shop_err = run_mod(
            "choice-missing-shop",
            &[(
                "scripts/clockwork_square.script",
                r#"
                  handler activate("clockmaker") {
                    choice("clockmaker.again") {
                      option("Shop") {
                        open_shop("shop.missing")
                      }
                      option("Bye") {
                        say("clockmaker.again")
                      }
                    }
                  }
                "#,
            )],
        );
        assert!(matches!(
            nested_shop_err,
            ContentError::MissingShop { ref script, ref shop } if script == "clockwork_square" && shop == "shop.missing"
        ));

        let nested_enemy_err = run_mod(
            "choice-missing-enemy",
            &[(
                "scripts/clockwork_square.script",
                r#"
                  handler activate("clockmaker") {
                    choice("clockmaker.again") {
                      option("Fight") {
                        start_battle("ambush", "enemy.missing")
                      }
                      option("Flee") {
                        say("clockmaker.again")
                      }
                    }
                  }
                "#,
            )],
        );
        assert!(matches!(
            nested_enemy_err,
            ContentError::MissingEnemy { ref script, ref enemy, .. } if script == "clockwork_square" && enemy == "enemy.missing"
        ));
    }

    #[test]
    fn validates_wind_hazards_minigames_and_script_references() {
        let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");

        let run_mod = |label: &str, files: &[(&str, &str)]| -> Result<GameDatabase, ContentError> {
            let dir = temp_dir(label);
            fs::write(
                dir.join("pack.json"),
                r#"{"id":"test_mod","name":"Test Mod","version":"0.1.0","author":"Test"}"#,
            )
            .unwrap();
            for (rel, body) in files {
                let path = dir.join(rel);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(path, body).unwrap();
            }
            let stack = ContentStack::mount([&base_dir, &dir]).expect("mount mod");
            let res = stack.load_database();
            let _ = fs::remove_dir_all(&dir);
            res
        };

        let bad_wind = run_mod(
            "bad-wind-gust",
            &[(
                "maps/bad_wind.json",
                r#"{
                    "id":"bad_wind",
                    "name":"Bad Wind",
                    "width":4,
                    "height":4,
                    "layers":[],
                    "collision":[false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false],
                    "wind_hazard":{"gust_ticks":0,"push_y_subpx":20}
                }"#,
            )],
        )
        .expect_err("reject zero gust_ticks");
        assert!(matches!(
            bad_wind,
            ContentError::InvalidWindHazardConfig { ref map, .. } if map == "bad_wind"
        ));

        let missing_slip_spawn = run_mod(
            "bad-wind-slip",
            &[(
                "maps/bad_slip.json",
                r#"{
                    "id":"bad_slip",
                    "name":"Bad Slip",
                    "width":4,
                    "height":4,
                    "layers":[],
                    "collision":[false,false,false,false,false,false,false,false,false,false,false,false,false,false,false,false],
                    "spawns":[{"id":"entry","tile_x":1,"tile_y":1}],
                    "wind_hazard":{
                        "slip_zones":[{"id":"drop","tile_x":0,"tile_y":3,"width":4,"height":1}],
                        "slip_reset_spawn":"missing_spawn"
                    }
                }"#,
            )],
        )
        .expect_err("reject missing slip_reset_spawn");
        assert!(matches!(
            missing_slip_spawn,
            ContentError::InvalidWindHazardConfig { ref map, .. } if map == "bad_slip"
        ));

        let bad_mg = run_mod(
            "bad-mg-track",
            &[(
                "data/minigames.json",
                r#"{
                    "minigame.bad_race": {
                        "name": "Bad Race",
                        "kind": {
                            "type": "mode7_race",
                            "track_map": "clockwork_square",
                            "start_tile_x": 1,
                            "start_tile_y": 1
                        }
                    }
                }"#,
            )],
        )
        .expect_err("reject non-mode7 track map");
        assert!(matches!(
            bad_mg,
            ContentError::InvalidMinigame { ref minigame, .. } if minigame == "minigame.bad_race"
        ));

        let unreachable_target = run_mod(
            "bad-mg-target",
            &[(
                "data/minigames.json",
                r#"{
                    "minigame.bad_bell": {
                        "name": "Unreachable Bell",
                        "kind": {
                            "type": "timed_reflex",
                            "rounds": 2,
                            "target_score": 500,
                            "perfect_points": 100
                        }
                    }
                }"#,
            )],
        )
        .expect_err("reject unreachable target_score");
        assert!(matches!(
            unreachable_target,
            ContentError::InvalidMinigame { ref minigame, .. } if minigame == "minigame.bad_bell"
        ));

        let missing_script_mg = run_mod(
            "missing-script-mg",
            &[(
                "scripts/clockwork_square.script",
                r#"
                  handler activate("clockmaker") {
                    choice("clockmaker.again") {
                      option("Race") {
                        start_minigame("minigame.does_not_exist")
                      }
                      option("Bye") {
                        say("clockmaker.again")
                      }
                    }
                  }
                "#,
            )],
        )
        .expect_err("reject unknown start_minigame reference inside choice");
        assert!(matches!(
            missing_script_mg,
            ContentError::MissingMinigame { ref script, ref minigame }
                if script == "clockwork_square" && minigame == "minigame.does_not_exist"
        ));

        let good_db = run_mod(
            "good-mg-merge",
            &[(
                "data/minigames.json",
                r#"{
                    "minigame.mod_bell": {
                        "name": "Modded Chime",
                        "win_flag": "met_clockmaker",
                        "reward_gold": 25,
                        "reward_item": "item.tonic",
                        "first_win_only_item": true,
                        "kind": {
                            "type": "timed_reflex",
                            "rounds": 2,
                            "target_score": 120
                        }
                    }
                }"#,
            )],
        )
        .expect("load valid minigame table override");
        assert!(good_db.minigames.contains_key("minigame.mod_bell"));
    }
}
