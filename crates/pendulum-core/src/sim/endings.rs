use std::collections::BTreeMap;

use pendulum_schema::{EndingDef, ItemKind};

use crate::battle::compute_party_vitals;

use super::rpg::validate_save_for_db;
use super::types::{EquipmentLoadout, InputFrame, SaveData, SimError, resolve_map_spawn};
use super::{WorldSim, initial_party};

#[derive(Debug, Clone)]
pub(super) struct OpeningStory {
    pub(super) flags: BTreeMap<String, bool>,
    pub(super) vars: BTreeMap<String, u16>,
}

/// Fixed 60Hz ticks spent scrolling each credits line before reaching completion.
pub const CREDITS_TICKS_PER_LINE: u32 = 45;

/// Deterministic phase of an active branching ending & credits presentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndingPhase {
    Epilogue { line_index: usize },
    Credits { scroll_ticks: u32 },
    Complete,
}

/// Active branching campaign ending state driven cleanly at 60Hz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveEnding {
    pub ending_id: String,
    pub title: String,
    pub subtitle: String,
    pub epilogue_lines: Vec<String>,
    pub credits: Vec<String>,
    pub unlocks_new_game_plus: bool,
    pub clear_count_after: u8,
    pub phase: EndingPhase,
}

impl WorldSim {
    pub fn active_ending(&self) -> Option<&ActiveEnding> {
        self.active_ending.as_ref()
    }

    pub fn clear_count(&self) -> u8 {
        self.clear_count
    }

    pub fn unlocked_endings(&self) -> &[String] {
        &self.unlocked_endings
    }

    /// Resolves the highest-priority ending whose flags, roster, and clear count match state.
    pub fn resolve_ending(&self) -> Option<(String, &EndingDef)> {
        self.db
            .endings
            .iter()
            .filter(|(_, def)| {
                self.clear_count >= def.min_clear_count
                    && def.required_flags.iter().all(|f| self.flag(f))
                    && !def.forbidden_flags.iter().any(|f| self.flag(f))
                    && def
                        .required_party
                        .iter()
                        .all(|char_id| self.roster.contains(char_id))
            })
            .max_by(|(id_a, def_a), (id_b, def_b)| {
                def_a
                    .priority
                    .cmp(&def_b.priority)
                    .then_with(|| id_b.cmp(id_a))
            })
            .map(|(id, def)| (id.clone(), def))
    }

    /// Starts either an explicit ending ID or the resolved dynamic ending.
    pub fn start_ending(&mut self, ending_id: Option<&str>) -> bool {
        let resolved = match ending_id {
            Some(id) => self
                .db
                .endings
                .get(id)
                .map(|def| (id.to_string(), def.clone())),
            None => self.resolve_ending().map(|(id, def)| (id, def.clone())),
        };
        let Some((id, def)) = resolved else {
            return false;
        };

        let epilogue_lines: Vec<String> = def
            .epilogue_lines
            .iter()
            .map(|line| self.resolve_dialogue_text(line))
            .collect();

        if !self.unlocked_endings.contains(&id) {
            self.unlocked_endings.push(id.clone());
            self.unlocked_endings.sort();
        }
        if def.unlocks_new_game_plus {
            self.clear_count = self.clear_count.saturating_add(1);
        }

        if self.active_ending.is_none() {
            self.pre_ending_music = self.active_music.clone();
        }
        if let Some(track) = &def.music {
            self.active_music = Some(track.clone());
        }

        self.active_dialogue = None;
        self.active_choice = None;
        self.active_choice_branches.clear();
        self.active_shop = None;
        self.active_special_screen = None;
        self.pending_ops.clear();
        self.wait_ticks = 0;
        self.fade_tween = None;
        self.screen_effect = super::types::ScreenEffectState::default();

        let phase = if !epilogue_lines.is_empty() {
            EndingPhase::Epilogue { line_index: 0 }
        } else if !def.credits.is_empty() {
            EndingPhase::Credits { scroll_ticks: 0 }
        } else {
            EndingPhase::Complete
        };

        self.active_ending = Some(ActiveEnding {
            ending_id: id,
            title: def.title,
            subtitle: def.subtitle,
            epilogue_lines,
            credits: def.credits,
            unlocks_new_game_plus: def.unlocks_new_game_plus,
            clear_count_after: self.clear_count,
            phase,
        });
        self.queued_sfx.push("sfx.join_chime".to_string());
        true
    }

    pub(super) fn tick_ending(&mut self, input: InputFrame) {
        let Some(mut ending) = self.active_ending.take() else {
            return;
        };
        match ending.phase {
            EndingPhase::Epilogue { line_index } => {
                if input.confirm_pressed {
                    if line_index + 1 < ending.epilogue_lines.len() {
                        ending.phase = EndingPhase::Epilogue {
                            line_index: line_index + 1,
                        };
                        self.queued_sfx.push("sfx.cursor".to_string());
                    } else if !ending.credits.is_empty() {
                        ending.phase = EndingPhase::Credits { scroll_ticks: 0 };
                        self.queued_sfx.push("sfx.confirm".to_string());
                    } else {
                        ending.phase = EndingPhase::Complete;
                        self.queued_sfx.push("sfx.confirm".to_string());
                    }
                }
            }
            EndingPhase::Credits { scroll_ticks } => {
                let total_ticks = (ending.credits.len() as u32).max(1) * CREDITS_TICKS_PER_LINE;
                let next = scroll_ticks.saturating_add(1);
                if input.confirm_pressed || next >= total_ticks {
                    ending.phase = EndingPhase::Complete;
                    self.queued_sfx.push("sfx.confirm".to_string());
                } else {
                    ending.phase = EndingPhase::Credits { scroll_ticks: next };
                }
            }
            EndingPhase::Complete => {}
        }
        self.active_ending = Some(ending);
    }

    /// Closes the ending overlay and restores pre-ending field music.
    pub fn dismiss_ending(&mut self) {
        if self.active_ending.take().is_some() {
            self.active_music = self.pre_ending_music.take();
        }
    }

    /// Builds a New Game+ save payload carrying progression from `cleared` while resetting story state.
    pub fn create_new_game_plus_save(&self, cleared: &SaveData) -> Result<SaveData, SimError> {
        validate_save_for_db(cleared, &self.db)?;
        if cleared.clear_count == 0 {
            return Err(SimError::NotClearedForNewGamePlus);
        }

        let entry_map_id = self.db.entry_map.clone();
        let entry_map = self
            .db
            .maps
            .get(&entry_map_id)
            .ok_or_else(|| SimError::UnknownMap(entry_map_id.clone()))?;
        let (player_x_subpx, player_y_subpx, facing) =
            resolve_map_spawn(entry_map, self.db.entry_spawn.as_deref());

        let OpeningStory { flags, vars } =
            self.opening_story.clone().unwrap_or_else(|| OpeningStory {
                flags: self
                    .db
                    .flags
                    .iter()
                    .map(|(id, def)| (id.clone(), def.default_value))
                    .collect(),
                vars: BTreeMap::new(),
            });

        let inventory = cleared
            .inventory
            .iter()
            .filter_map(|(id, &count)| {
                let keep = count > 0
                    && self
                        .db
                        .items
                        .get(id)
                        .is_some_and(|item| item.kind != ItemKind::KeyItem);
                keep.then(|| (id.clone(), count))
            })
            .collect();

        let party = initial_party(&self.db);
        let roster = party.clone();

        let mut party_vitals = BTreeMap::new();
        for (char_id, saved_vitals) in &cleared.party_vitals {
            if let Some(def) = self.db.characters.get(char_id) {
                let mut restored = compute_party_vitals(def, Some(saved_vitals));
                restored.hp = restored.max_hp;
                restored.mp = restored.max_mp;
                party_vitals.insert(char_id.clone(), restored);
            }
        }
        for char_id in &roster {
            if !party_vitals.contains_key(char_id)
                && let Some(def) = self.db.characters.get(char_id)
            {
                party_vitals.insert(char_id.clone(), compute_party_vitals(def, None));
            }
        }

        let mut equipment = BTreeMap::new();
        for (char_id, loadout) in &cleared.equipment {
            let filter_slot = |item_id: &Option<String>| -> Option<String> {
                item_id.as_ref().and_then(|id| {
                    self.db
                        .items
                        .get(id)
                        .is_some_and(|item| item.kind != ItemKind::KeyItem)
                        .then(|| id.clone())
                })
            };
            equipment.insert(
                char_id.clone(),
                EquipmentLoadout {
                    weapon: filter_slot(&loadout.weapon),
                    armor: filter_slot(&loadout.armor),
                    helm: filter_slot(&loadout.helm),
                    accessory: filter_slot(&loadout.accessory),
                },
            );
        }

        let mut unlocked_endings = cleared.unlocked_endings.clone();
        unlocked_endings.sort();
        unlocked_endings.dedup();

        Ok(SaveData {
            pack_ids: self.db.pack_ids.clone(),
            tick: 0,
            map_tick: 0,
            overlay_cam_delta_px: (0, 0),
            map_id: entry_map_id,
            player_x_subpx,
            player_y_subpx,
            facing,
            flags,
            vars,
            inventory,
            party,
            roster,
            gold: cleared.gold,
            party_vitals,
            equipment,
            custom_names: cleared.custom_names.clone(),
            vehicle_name_override: cleared.vehicle_name_override.clone(),
            parked_vehicles: BTreeMap::new(),
            current_era: entry_map.era.clone(),
            clear_count: cleared.clear_count,
            unlocked_endings,
            map_tile_copies: Vec::new(),
        })
    }

    /// Starts a New Game+ run immediately from the current cleared simulation state.
    pub fn start_new_game_plus(&mut self) -> Result<(), SimError> {
        let current = self.to_save_data();
        let ng_plus = self.create_new_game_plus_save(&current)?;
        self.active_ending = None;
        self.pre_ending_music = None;
        self.restore_save(&ng_plus)?;
        self.reset_mod_runtime_transient_state();
        *self.mod_state_mut() = kit_state::ModStateFile::empty();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::save_store::{SaveStore, SaveStoreError};
    use crate::sim::types::tile_center_subpx;
    use crate::sim::{Direction, PartyVitals};
    use crate::vfs::{ContentStack, GameDatabase};

    use super::*;

    fn sandbox_db() -> GameDatabase {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox")
    }

    fn ending_def(
        title: &str,
        priority: i32,
        req_flags: &[&str],
        forbid_flags: &[&str],
        req_party: &[&str],
        min_clear: u8,
    ) -> EndingDef {
        EndingDef {
            title: title.to_string(),
            subtitle: format!("Sub {title}"),
            priority,
            required_flags: req_flags.iter().map(|s| (*s).to_string()).collect(),
            forbidden_flags: forbid_flags.iter().map(|s| (*s).to_string()).collect(),
            required_party: req_party.iter().map(|s| (*s).to_string()).collect(),
            min_clear_count: min_clear,
            epilogue_lines: vec!["{leader} concludes in {era} with {gold} GP.".to_string()],
            credits: vec!["Directed by Pendulum".to_string(), "FIN".to_string()],
            music: Some("square_theme".to_string()),
            unlocks_new_game_plus: true,
        }
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pendulum-ending-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn resolves_branching_endings_by_flags_party_clear_count_and_priority() {
        let mut db = sandbox_db();
        db.endings.clear();
        db.endings.insert(
            "ending.base".to_string(),
            ending_def("Base", 0, &[], &[], &[], 0),
        );
        db.endings.insert(
            "ending.win_flag".to_string(),
            ending_def("FlagWin", 50, &["sovereign_defeated"], &[], &[], 0),
        );
        db.endings.insert(
            "ending.party_win".to_string(),
            ending_def(
                "PartyWin",
                100,
                &["sovereign_defeated"],
                &["betrayed"],
                &["hero.traveler", "hero.tinkerer", "hero.warden"],
                0,
            ),
        );
        db.endings.insert(
            "ending.ng_plus".to_string(),
            ending_def("NgPlusEncore", 200, &["sovereign_defeated"], &[], &[], 1),
        );

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert_eq!(sim.resolve_ending().unwrap().0, "ending.base");

        // Set flag, party stays single-hero => FlagWin (50), not PartyWin (needs roster).
        let mut save = sim.to_save_data();
        save.flags.insert("sovereign_defeated".to_string(), true);
        sim.restore_save(&save).unwrap();
        assert_eq!(sim.resolve_ending().unwrap().0, "ending.win_flag");

        // Add all 3 heroes => PartyWin (100).
        save.party = vec![
            "hero.traveler".to_string(),
            "hero.tinkerer".to_string(),
            "hero.warden".to_string(),
        ];
        save.roster = save.party.clone();
        sim.restore_save(&save).unwrap();
        assert_eq!(sim.resolve_ending().unwrap().0, "ending.party_win");

        // Forbidden flag blocks PartyWin, falling back to FlagWin.
        save.flags.insert("betrayed".to_string(), true);
        sim.restore_save(&save).unwrap();
        assert_eq!(sim.resolve_ending().unwrap().0, "ending.win_flag");

        // Starting ending unlocks NG+ and records ending ID; subsequent resolve meets min_clear_count >= 1.
        assert!(sim.start_ending(None));
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.unlocked_endings(), &["ending.win_flag"]);
        assert_eq!(sim.resolve_ending().unwrap().0, "ending.ng_plus");
    }

    #[test]
    fn new_game_plus_carries_progression_gear_gold_and_resets_story_flags_and_key_items() {
        let mut db = sandbox_db();
        db.endings.clear();
        db.endings.insert(
            "ending.clear".to_string(),
            ending_def("Cleared", 10, &[], &[], &[], 0),
        );
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");

        let mut save = sim.to_save_data();
        save.map_id = "fairground_plaza".to_string();
        save.gold = 999;
        save.flags.insert("met_clockmaker".to_string(), true);
        save.flags.insert("tinkerer_joined".to_string(), true);
        save.inventory.insert("item.brass_key".to_string(), 1);
        save.inventory.insert("item.ether".to_string(), 7);
        save.party = vec!["hero.traveler".to_string(), "hero.tinkerer".to_string()];
        save.roster = save.party.clone();
        save.party_vitals.insert(
            "hero.traveler".to_string(),
            PartyVitals {
                level: 6,
                hp: 12,
                max_hp: 190,
                mp: 3,
                max_mp: 32,
                exp: 44,
                tech_points: 18,
            },
        );
        save.party_vitals.insert(
            "hero.tinkerer".to_string(),
            PartyVitals {
                level: 5,
                hp: 10,
                max_hp: 162,
                mp: 2,
                max_mp: 34,
                exp: 21,
                tech_points: 14,
            },
        );
        save.equipment.insert(
            "hero.traveler".to_string(),
            EquipmentLoadout {
                weapon: Some("item.clockwork_saber".to_string()),
                ..EquipmentLoadout::default()
            },
        );
        save.equipment.insert(
            "hero.tinkerer".to_string(),
            EquipmentLoadout {
                accessory: Some("item.chrono_charm".to_string()),
                ..EquipmentLoadout::default()
            },
        );
        save.parked_vehicles
            .insert("clockwork_overworld".to_string(), (320, 480));
        sim.restore_save(&save).unwrap();

        // Uncleared save cannot start New Game+.
        assert!(matches!(
            sim.start_new_game_plus(),
            Err(SimError::NotClearedForNewGamePlus)
        ));

        // Clear ending -> Epilogue -> Credits -> Complete -> Start New Game+.
        assert!(sim.start_ending(None));
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(matches!(
            sim.active_ending().unwrap().phase,
            EndingPhase::Credits { .. }
        ));
        for _ in 0..(CREDITS_TICKS_PER_LINE * 2 + 2) {
            sim.tick(InputFrame::default());
        }
        assert_eq!(sim.active_ending().unwrap().phase, EndingPhase::Complete);

        sim.start_new_game_plus().expect("start New Game+");
        assert!(sim.active_ending().is_none());
        assert_eq!(sim.current_map().id, db.entry_map);
        assert_eq!(sim.tick_count(), 0);
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.unlocked_endings(), &["ending.clear"]);
        assert_eq!(sim.gold(), 999);
        assert_eq!(sim.item_count("item.brass_key"), 0);
        assert_eq!(sim.item_count("item.ether"), 7);
        assert!(!sim.flag("met_clockmaker"));
        assert!(!sim.flag("tinkerer_joined"));
        assert_eq!(sim.party(), &["hero.traveler"]);
        let expected_traveler = compute_party_vitals(
            &db.characters["hero.traveler"],
            Some(&save.party_vitals["hero.traveler"]),
        );
        assert_eq!(sim.party_vitals("hero.traveler").unwrap().level, 6);
        assert_eq!(
            sim.party_vitals("hero.traveler").unwrap().hp,
            expected_traveler.max_hp
        );
        assert_eq!(sim.party_vitals("hero.traveler").unwrap().tech_points, 18);
        assert_eq!(
            sim.equipment("hero.traveler").weapon.as_deref(),
            Some("item.clockwork_saber")
        );

        // When Mina rejoins in NG+, her carried-over Level, TP, and gear remain intact!
        let mut rejoin_mina = sim.to_save_data();
        rejoin_mina.party.push("hero.tinkerer".to_string());
        rejoin_mina.roster.push("hero.tinkerer".to_string());
        sim.restore_save(&rejoin_mina).unwrap();
        assert_eq!(sim.party_vitals("hero.tinkerer").unwrap().level, 5);
        assert_eq!(sim.party_vitals("hero.tinkerer").unwrap().tech_points, 14);
        assert_eq!(
            sim.equipment("hero.tinkerer").accessory.as_deref(),
            Some("item.chrono_charm")
        );
    }

    #[test]
    fn save_store_rejects_ng_plus_on_uncleared_slot_and_loads_ng_plus_on_cleared_slot() {
        let mut db = sandbox_db();
        db.endings.clear();
        db.endings.insert(
            "ending.clear".to_string(),
            ending_def("Cleared", 10, &[], &[], &[], 0),
        );
        let mut sim = WorldSim::new(db).expect("boot sim");
        let dir = temp_dir("ng-plus-slot");
        let store = SaveStore::new(&dir);

        // Legacy save payload lacking `clear_count` and `unlocked_endings` deserializes cleanly.
        let mut save = sim.to_save_data();
        save.gold = 250;
        let mut raw_val = serde_json::to_value(&save).unwrap();
        raw_val.as_object_mut().unwrap().remove("clear_count");
        raw_val.as_object_mut().unwrap().remove("unlocked_endings");
        let legacy: SaveData = serde_json::from_value(raw_val).expect("legacy deserialization");
        assert_eq!(legacy.clear_count, 0);
        assert!(legacy.unlocked_endings.is_empty());

        store.save_data_to_slot(1, &legacy).expect("save legacy");
        let summary_uncleared = &store.list_slots(sim.db())[0];
        assert_eq!(summary_uncleared.clear_count, 0);
        assert!(matches!(
            store.load_slot_new_game_plus(1, &mut sim),
            Err(SaveStoreError::NotClearedForNewGamePlus(1))
        ));

        // Save cleared campaign in Slot 2 and launch NG+ from Slot 2.
        let mut save_cleared = sim.to_save_data();
        save_cleared.gold = 777;
        save_cleared
            .flags
            .insert("met_clockmaker".to_string(), true);
        sim.restore_save(&save_cleared).unwrap();
        assert!(sim.start_ending(Some("ending.clear")));
        store.save_slot(2, &sim).expect("save cleared slot");

        let summary_cleared = &store.list_slots(sim.db())[1];
        assert_eq!(summary_cleared.clear_count, 1);
        assert_eq!(summary_cleared.unlocked_endings_count, 1);

        store
            .load_slot_new_game_plus(2, &mut sim)
            .expect("load NG+ from cleared slot");
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.gold(), 777);
        assert!(!sim.flag("met_clockmaker"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_branching_endings_credits_and_new_game_plus_encore_flow() {
        let db = sandbox_db();
        assert_eq!(db.endings.len(), 4);
        let mut sim = WorldSim::new(db.clone()).expect("boot sandbox");
        let dir = temp_dir("sandbox-branching-endings");
        let store = SaveStore::new(&dir);

        // 1) With only inspected_monument set, activating pendulum_monument resolves ending.quiet_clockwork.
        let mut save = sim.to_save_data();
        save.player_x_subpx = tile_center_subpx(7, 16);
        save.player_y_subpx = tile_center_subpx(7, 16);
        save.facing = Direction::Left;
        save.flags.insert("inspected_monument".to_string(), true);
        sim.restore_save(&save).expect("restore near monument");

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_choice().expect("finale choice").dialogue_id,
            "monument.finale_choice"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_dialogue().expect("finale line").dialogue_id,
            "monument.finale"
        );
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });

        let ending = sim.active_ending().expect("quiet_clockwork active");
        assert_eq!(ending.ending_id, "ending.quiet_clockwork");
        assert!(matches!(
            ending.phase,
            EndingPhase::Epilogue { line_index: 0 }
        ));
        // Advance both epilogue lines -> Credits -> Complete via confirm + tick.
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert!(matches!(
            sim.active_ending().unwrap().phase,
            EndingPhase::Credits { .. }
        ));
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(sim.active_ending().unwrap().phase, EndingPhase::Complete);
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.unlocked_endings(), &["ending.quiet_clockwork"]);
        sim.dismiss_ending();

        // 2) Fulfill True Resonance conditions -> clear campaign -> save -> start New Game+ via SaveStore.
        let mut tr_save = sim.to_save_data();
        tr_save.clear_count = 0;
        tr_save.gold = 888;
        tr_save.flags.insert("inspected_monument".to_string(), true);
        tr_save.flags.insert("sovereign_defeated".to_string(), true);
        tr_save.flags.insert("gale_ridge_calmed".to_string(), true);
        tr_save
            .flags
            .insert("visited_skyward_isle".to_string(), true);
        tr_save.inventory.insert("item.brass_key".to_string(), 1);
        tr_save.inventory.insert("item.ether".to_string(), 5);
        tr_save.party = vec![
            "hero.traveler".to_string(),
            "hero.tinkerer".to_string(),
            "hero.warden".to_string(),
        ];
        tr_save.roster = tr_save.party.clone();
        let rowan_lv6 = compute_party_vitals(
            &db.characters["hero.traveler"],
            Some(&PartyVitals {
                level: 6,
                hp: 100,
                max_hp: 100,
                mp: 10,
                max_mp: 10,
                exp: 25,
                tech_points: 16,
            }),
        );
        let mina_lv5 = compute_party_vitals(
            &db.characters["hero.tinkerer"],
            Some(&PartyVitals {
                level: 5,
                hp: 90,
                max_hp: 90,
                mp: 10,
                max_mp: 10,
                exp: 12,
                tech_points: 14,
            }),
        );
        tr_save
            .party_vitals
            .insert("hero.traveler".to_string(), rowan_lv6.clone());
        tr_save
            .party_vitals
            .insert("hero.tinkerer".to_string(), mina_lv5.clone());
        tr_save.equipment.insert(
            "hero.tinkerer".to_string(),
            EquipmentLoadout {
                accessory: Some("item.chrono_charm".to_string()),
                ..EquipmentLoadout::default()
            },
        );
        sim.restore_save(&tr_save)
            .expect("restore true resonance prep");

        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_ending().expect("true_resonance").ending_id,
            "ending.true_resonance"
        );
        store.save_slot(1, &sim).expect("save cleared slot 1");
        store
            .load_slot_new_game_plus(1, &mut sim)
            .expect("launch NG+ from slot 1");

        assert_eq!(sim.current_map().id, "clockwork_square");
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.gold(), 888);
        assert_eq!(sim.item_count("item.brass_key"), 0);
        assert_eq!(sim.item_count("item.ether"), 5);
        assert!(!sim.flag("sovereign_defeated"));
        assert!(!sim.flag("inspected_monument"));
        assert_eq!(sim.party(), &["hero.traveler"]);
        assert_eq!(sim.party_vitals("hero.traveler").unwrap().level, 6);
        assert_eq!(
            sim.party_vitals("hero.traveler").unwrap().hp,
            rowan_lv6.max_hp
        );

        // Re-recruit Mina via Fairground Plaza script and confirm carried Lv.5, TP, and gear persist!
        let mut ng_fairground = sim.to_save_data();
        ng_fairground.map_id = "fairground_plaza".to_string();
        ng_fairground.player_x_subpx = tile_center_subpx(10, 16);
        ng_fairground.player_y_subpx = tile_center_subpx(7, 16);
        ng_fairground.facing = Direction::Right;
        sim.restore_save(&ng_fairground).expect("warp near mina");
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..45 {
            if !sim.is_script_busy() {
                break;
            }
            sim.tick(InputFrame::default());
        }
        assert!(sim.party().contains(&"hero.tinkerer".to_string()));
        assert_eq!(sim.party_vitals("hero.tinkerer").unwrap().level, 5);
        assert_eq!(sim.party_vitals("hero.tinkerer").unwrap().tech_points, 14);
        assert_eq!(
            sim.equipment("hero.tinkerer").accessory.as_deref(),
            Some("item.chrono_charm")
        );

        // 3) In NG+ (clear_count == 1), defeating Sovereign unlocks NG+-exclusive ending.chronokeeper_encore.
        let mut encore_save = sim.to_save_data();
        encore_save.map_id = "clockwork_square".to_string();
        encore_save.player_x_subpx = tile_center_subpx(7, 16);
        encore_save.player_y_subpx = tile_center_subpx(7, 16);
        encore_save.facing = Direction::Left;
        encore_save
            .flags
            .insert("inspected_monument".to_string(), true);
        encore_save
            .flags
            .insert("sovereign_defeated".to_string(), true);
        sim.restore_save(&encore_save).expect("restore NG+ encore");
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        assert_eq!(
            sim.active_ending().expect("encore ending").ending_id,
            "ending.chronokeeper_encore"
        );
        assert_eq!(sim.clear_count(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dismiss_ending_restores_silent_and_active_pre_ending_music() {
        // Silent map case: pre-ending music is None, ending replaces it with square_theme,
        // and dismissing restores None.
        let mut silent_db = sandbox_db();
        let entry_map = silent_db.entry_map.clone();
        let map = silent_db.maps.get_mut(&entry_map).expect("entry map");
        map.music = None;
        map.script = None;
        silent_db.endings.insert(
            "ending.silent_test".to_string(),
            ending_def("Silent Map Ending", 0, &[], &[], &[], 0),
        );
        let mut silent_sim = WorldSim::new(silent_db).expect("boot silent sim");
        assert_eq!(silent_sim.active_music(), None);
        assert!(silent_sim.start_ending(Some("ending.silent_test")));
        assert_eq!(silent_sim.active_music(), Some("square_theme"));
        silent_sim.dismiss_ending();
        assert_eq!(silent_sim.active_music(), None);

        // Active music + idempotent double-dismiss case.
        let mut music_db = sandbox_db();
        let mut custom = ending_def("Custom Music Ending", 0, &[], &[], &[], 0);
        custom.music = Some("fairground_theme".to_string());
        music_db
            .endings
            .insert("ending.custom_music".to_string(), custom);
        let mut music_sim = WorldSim::new(music_db).expect("boot music sim");
        assert_eq!(music_sim.active_music(), Some("square_theme"));
        assert!(music_sim.start_ending(Some("ending.custom_music")));
        assert_eq!(music_sim.active_music(), Some("fairground_theme"));
        music_sim.dismiss_ending();
        assert_eq!(music_sim.active_music(), Some("square_theme"));
        // Calling dismiss_ending again with no active ending must remain idempotent.
        music_sim.dismiss_ending();
        assert_eq!(music_sim.active_music(), Some("square_theme"));
    }

    #[test]
    fn new_game_plus_save_honors_entry_spawn_origin_anchor() {
        let mut db = sandbox_db();
        let entry_map = db.entry_map.clone();
        let tile_size = {
            let map = db.maps.get_mut(&entry_map).expect("entry map");
            let sp = map.spawns.first_mut().expect("entry spawn");
            sp.tile_x = 6;
            sp.tile_y = 5;
            sp.anchor = pendulum_schema::SpawnAnchor::Origin;
            map.tile_size
        };
        let sim = WorldSim::new(db).expect("boot ng+ origin sim");
        let mut cleared = sim.to_save_data();
        cleared.clear_count = 1;
        let ng_plus = sim
            .create_new_game_plus_save(&cleared)
            .expect("create ng+ save");
        assert_eq!(
            ng_plus.player_x_subpx,
            6 * i32::from(tile_size) * crate::sim::SUBPIXELS_PER_PIXEL
        );
        assert_eq!(
            ng_plus.player_y_subpx,
            5 * i32::from(tile_size) * crate::sim::SUBPIXELS_PER_PIXEL
        );
    }
}
