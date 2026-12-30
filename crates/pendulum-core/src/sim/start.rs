//! World initialization and initial party selection.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{
    BattleMode, Direction, GameDatabase, ScreenEffectState, SimError, WorldSim, tile_copy,
    validate_map_tile_copy,
};

impl WorldSim {
    pub fn new(db: GameDatabase) -> Result<Self, SimError> {
        // Validate once, before a scripted warp or a hazard can select a vertex
        // that leaves the player permanently blocked against a map edge.
        for map in db.maps.values() {
            if let Some(spawn) = map
                .spawns
                .iter()
                .find(|s| !s.anchor.is_center() && !s.fits(map.width, map.height))
            {
                return Err(SimError::InvalidSpawn {
                    map: map.id.clone(),
                    spawn: spawn.id.clone(),
                });
            }
            if let Err(err) = validate_map_tile_copy(map) {
                return Err(SimError::InvalidTileCopy {
                    map: map.id.clone(),
                    reason: err.to_string(),
                });
            }
        }
        let mut flags = BTreeMap::new();
        for (id, def) in &db.flags {
            flags.insert(id.clone(), def.default_value);
        }

        let party = initial_party(&db);
        let roster = party.clone();
        let entry_map = db.entry_map.clone();
        let entry_spawn = db.entry_spawn.clone();
        let mut sim = Self {
            db,
            tick: 0,
            map_tick: 0,
            map_entry_generation: 0,
            overlay_cam_delta_px: (0, 0),
            overlay_last_cam_px: (0, 0),
            map_id: String::new(),
            active_map: None,
            active_tile_canvas: None,
            map_tile_revision: 0,
            map_tile_copies: Vec::new(),
            map_tile_copy_provenance: tile_copy::TileCopyProvenance::InitOnly,
            in_init_drain: false,
            current_era: None,
            player_x_subpx: 0,
            player_y_subpx: 0,
            prev_player_x_subpx: 0,
            prev_player_y_subpx: 0,
            facing: Direction::Down,
            actors: Vec::new(),
            party,
            roster,
            followers: Vec::new(),
            trail: VecDeque::new(),
            flags,
            vars: BTreeMap::new(),
            opening_story: None,
            inventory: BTreeMap::new(),
            gold: 0,
            party_vitals: BTreeMap::new(),
            equipment: BTreeMap::new(),
            custom_names: BTreeMap::new(),
            vehicle_name_override: None,
            active_music: None,
            pre_battle_music: None,
            music_volume_scale: 1.0,
            music_volume_tween: None,
            active_dialogue: None,
            active_choice: None,
            active_choice_branches: Vec::new(),
            active_shop: None,
            active_special_screen: None,
            active_battle: None,
            active_battle_removed_slots_var: None,
            active_game_over: None,
            battle_mode: BattleMode::Active,
            pending_ops: VecDeque::new(),
            wait_ticks: 0,
            active_move: None,
            camera_override: None,
            camera_pan: None,
            screen_effect: ScreenEffectState::default(),
            fade_tween: None,
            queued_sfx: Vec::new(),
            last_touched_actor: None,
            latched_doorway_guards: BTreeSet::new(),
            suppressed_exit_ids: BTreeSet::new(),
            prev_move_x: 0,
            prev_move_y: 0,
            prev_input: super::types::InputFrame::default(),
            last_input: super::types::InputFrame::default(),
            parked_vehicles: BTreeMap::new(),
            overworld_flight: None,
            wind_hazard: None,
            active_minigame: None,
            pre_minigame_music: None,
            clear_count: 0,
            unlocked_endings: Vec::new(),
            active_ending: None,
            pre_ending_music: None,
            mod_state: kit_state::ModStateFile::empty(),
            mod_runtime: None,
        };
        sim.seed_missing_vitals();
        sim.reconcile_rom_flags_and_vars();
        for id in &sim.roster.clone() {
            sim.ensure_character_equipment(id);
        }
        sim.enter_map_inner(&entry_map, entry_spawn.as_deref(), None, true)?;
        Ok(sim)
    }
}

pub(super) fn initial_party(db: &GameDatabase) -> Vec<String> {
    if db.characters.contains_key("pc_0") {
        vec!["pc_0".to_string()]
    } else if db.characters.contains_key("hero.traveler") {
        vec!["hero.traveler".to_string()]
    } else if let Some(first) = db.characters.keys().next() {
        vec![first.clone()]
    } else {
        Vec::new()
    }
}
