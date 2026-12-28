use std::fs;
use std::path::{Path, PathBuf};

use kit_state::{
    ModStateFile, PairedSlotPaths, StateError, StateLimits, commit_paired, erase_paired,
    read_paired_readonly, recover_paired,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::sim::{SaveData, SimError, WorldSim, validate_save_for_db};
use crate::vfs::GameDatabase;

/// Fixed number of manual save slots exposed by the JRPG Save/Load menu.
pub const SAVE_SLOT_COUNT: u8 = 3;

/// Summary metadata shown for each save slot without keeping full save payloads loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlotSummary {
    pub slot: u8,
    pub occupied: bool,
    pub compatible: bool,
    pub map_id: String,
    pub map_name: String,
    pub leader_name: String,
    pub leader_level: u8,
    pub gold: u32,
    pub play_seconds: u32,
    pub pack_ids: Vec<String>,
    #[serde(default)]
    pub clear_count: u8,
    #[serde(default)]
    pub unlocked_endings_count: usize,
}

/// Errors returned while listing, writing, or loading disk save slots.
#[derive(Debug, Error)]
pub enum SaveStoreError {
    #[error("invalid save slot {0} (expected 1..={SAVE_SLOT_COUNT})")]
    InvalidSlot(u8),
    #[error("save slot {0} is empty")]
    EmptySlot(u8),
    #[error("save slot {0} has not cleared the campaign yet; New Game+ is locked")]
    NotClearedForNewGamePlus(u8),
    #[error("save I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("corrupt save data at {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Sim(#[from] SimError),
}

/// File-backed manager reading and writing JSON save slots in a dedicated directory,
/// paired atomically with optional `kit-state` per-mod sidecar files.
#[derive(Debug, Clone)]
pub struct SaveStore {
    dir: PathBuf,
}

impl SaveStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn slot_path(&self, slot: u8) -> Result<PathBuf, SaveStoreError> {
        Ok(self.paired_slot_paths(slot)?.primary_path())
    }

    /// Returns the paired `(primary, mod_state)` paths for `slot` (`1..=SAVE_SLOT_COUNT`).
    pub fn paired_slot_paths(&self, slot: u8) -> Result<PairedSlotPaths, SaveStoreError> {
        if !(1..=SAVE_SLOT_COUNT).contains(&slot) {
            return Err(SaveStoreError::InvalidSlot(slot));
        }
        Ok(PairedSlotPaths::for_slot(
            &self.dir,
            &format!("slot_{slot}"),
            "json",
        )?)
    }

    /// Reads lightweight summaries for all `1..=SAVE_SLOT_COUNT` slots.
    pub fn list_slots(&self, db: &GameDatabase) -> Vec<SaveSlotSummary> {
        (1..=SAVE_SLOT_COUNT)
            .map(|slot| self.read_summary(slot, db))
            .collect()
    }

    /// Atomically writes the portable save and paired `ModStateFile` sidecar
    /// into `slot` (`1..=SAVE_SLOT_COUNT`).
    pub fn save_slot(&self, slot: u8, sim: &WorldSim) -> Result<(), SaveStoreError> {
        self.save_data_and_mod_state_to_slot(slot, &sim.portable_save_data(), sim.mod_state())
    }

    /// Atomically writes `data` into `slot` (`1..=SAVE_SLOT_COUNT`) with no mod sidecar.
    pub fn save_data_to_slot(&self, slot: u8, data: &SaveData) -> Result<(), SaveStoreError> {
        self.save_data_and_mod_state_to_slot(slot, data, &ModStateFile::empty())
    }

    /// Atomically writes `data` and an optional non-empty `mod_state` sidecar
    /// into `slot` (`1..=SAVE_SLOT_COUNT`) using a `kit-state` paired transaction.
    pub fn save_data_and_mod_state_to_slot(
        &self,
        slot: u8,
        data: &SaveData,
        mod_state: &ModStateFile,
    ) -> Result<(), SaveStoreError> {
        let paths = self.paired_slot_paths(slot)?;
        fs::create_dir_all(&self.dir).map_err(|source| SaveStoreError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let primary_path = paths.primary_path();
        let json = serde_json::to_string_pretty(data).map_err(|source| SaveStoreError::Json {
            path: primary_path,
            source,
        })?;
        let sidecar = (!mod_state.is_empty()).then_some(mod_state);
        commit_paired(&paths, json.as_bytes(), sidecar, &StateLimits::default())?;
        Ok(())
    }

    /// Atomically erases both the primary save and any paired mod sidecar in `slot`.
    pub fn erase_slot(&self, slot: u8) -> Result<(), SaveStoreError> {
        let paths = self.paired_slot_paths(slot)?;
        erase_paired(&paths, &StateLimits::default())?;
        Ok(())
    }

    /// Loads `slot` (and its paired `ModStateFile` sidecar, if present) from disk
    /// and restores `sim` cleanly, resetting transient mod runtime state.
    pub fn load_slot(&self, slot: u8, sim: &mut WorldSim) -> Result<(), SaveStoreError> {
        let (data, sidecar) = self.read_slot_paired(slot)?;
        sim.restore_save(&data)?;
        sim.reset_mod_runtime_transient_state();
        *sim.mod_state_mut() = sidecar.unwrap_or_default();
        Ok(())
    }

    /// Starts New Game+ from cleared `slot`, carrying progression while resetting campaign state
    /// and transient mod runtime state.
    pub fn load_slot_new_game_plus(
        &self,
        slot: u8,
        sim: &mut WorldSim,
    ) -> Result<(), SaveStoreError> {
        let (cleared, _sidecar) = self.read_slot_paired(slot)?;
        if cleared.clear_count == 0 {
            return Err(SaveStoreError::NotClearedForNewGamePlus(slot));
        }
        let ng_plus = sim.create_new_game_plus_save(&cleared)?;
        sim.restore_save(&ng_plus)?;
        sim.reset_mod_runtime_transient_state();
        *sim.mod_state_mut() = ModStateFile::empty();
        Ok(())
    }

    fn read_slot_paired(
        &self,
        slot: u8,
    ) -> Result<(SaveData, Option<ModStateFile>), SaveStoreError> {
        let paths = self.paired_slot_paths(slot)?;
        let limits = StateLimits::default();
        let _ = recover_paired(&paths, &limits)?;
        let Some(view) = read_paired_readonly(&paths, &limits)? else {
            return Err(SaveStoreError::EmptySlot(slot));
        };
        let data =
            serde_json::from_slice(&view.primary_bytes).map_err(|source| SaveStoreError::Json {
                path: paths.primary_path(),
                source,
            })?;
        Ok((data, view.sidecar))
    }

    fn read_summary(&self, slot: u8, db: &GameDatabase) -> SaveSlotSummary {
        let empty = SaveSlotSummary {
            slot,
            occupied: false,
            compatible: false,
            map_id: String::new(),
            map_name: String::new(),
            leader_name: String::new(),
            leader_level: 0,
            gold: 0,
            play_seconds: 0,
            pack_ids: Vec::new(),
            clear_count: 0,
            unlocked_endings_count: 0,
        };
        let Ok(paths) = self.paired_slot_paths(slot) else {
            return empty;
        };
        let Ok(Some(view)) = read_paired_readonly(&paths, &StateLimits::default()) else {
            return empty;
        };
        let Ok(data) = serde_json::from_slice::<SaveData>(&view.primary_bytes) else {
            return empty;
        };
        let compatible = validate_save_for_db(&data, db).is_ok();
        let map_name = db
            .maps
            .get(&data.map_id)
            .map_or_else(|| data.map_id.clone(), |m| m.name.clone());
        let leader_id = data.party.first().map(String::as_str);
        let leader_name = leader_id
            .and_then(|id| {
                data.custom_names
                    .get(id)
                    .cloned()
                    .or_else(|| db.characters.get(id).map(|c| c.name.clone()))
            })
            .unwrap_or_else(|| "---".to_string());
        let leader_level = leader_id
            .and_then(|id| data.party_vitals.get(id))
            .map_or(1, |v| v.level);

        SaveSlotSummary {
            slot,
            occupied: true,
            compatible,
            map_id: data.map_id,
            map_name,
            leader_name,
            leader_level,
            gold: data.gold,
            play_seconds: (data.tick / 60) as u32,
            pack_ids: data.pack_ids,
            clear_count: data.clear_count,
            unlocked_endings_count: data.unlocked_endings.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::sim::InputFrame;
    use crate::vfs::ContentStack;

    use super::*;

    fn temp_save_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("pendulum-saves-{label}-{nanos}"))
    }

    #[test]
    fn saves_lists_and_loads_multiple_slots_cleanly() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");

        for _ in 0..120 {
            sim.tick(InputFrame::default());
        }
        sim.open_shop("shop.clockwork_armory").ok();

        let dir = temp_save_dir("multi");
        let store = SaveStore::new(&dir);

        assert!(matches!(
            store.load_slot(0, &mut sim),
            Err(SaveStoreError::InvalidSlot(0))
        ));
        assert!(matches!(
            store.load_slot(2, &mut sim),
            Err(SaveStoreError::EmptySlot(2))
        ));

        store.save_slot(1, &sim).expect("save slot 1");
        // Deleting an unused character in a pack update must not strand the slot.
        let mut edited = db.clone();
        assert!(edited.characters.remove("hero.warden").is_some());
        assert!(sim.party_vitals("hero.warden").is_some());
        let mut updated = WorldSim::new(edited).unwrap();
        store.load_slot(1, &mut updated).unwrap();
        assert_eq!(updated.tick_count(), sim.tick_count());
        assert_eq!(updated.party(), sim.party());
        assert!(updated.party_vitals("hero.warden").is_none());
        let slots = store.list_slots(&db);
        assert_eq!(slots.len(), usize::from(SAVE_SLOT_COUNT));
        assert!(slots[0].occupied);
        assert!(slots[0].compatible);
        assert!(!slots[1].occupied);
        assert!(!slots[1].compatible);
        assert_eq!(slots[0].map_id, "clockwork_square");
        assert_eq!(slots[0].play_seconds, 2);

        // Corrupt slot 2 and unknown-map slot 3 do not clobber active sim state.
        fs::write(store.slot_path(2).unwrap(), "{not valid json").unwrap();
        let listed = store.list_slots(&db);
        assert!(!listed[1].occupied);
        assert!(matches!(
            store.load_slot(2, &mut sim),
            Err(SaveStoreError::Json { .. })
        ));

        let mut bad_save = sim.to_save_data();
        bad_save.map_id = "nonexistent_map".to_string();
        fs::write(
            store.slot_path(3).unwrap(),
            serde_json::to_string(&bad_save).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            store.load_slot(3, &mut sim),
            Err(SaveStoreError::Sim(SimError::UnknownMap(_)))
        ));
        assert_eq!(sim.current_map().id, "clockwork_square");

        // Fresh sim restores cleanly from slot 1.
        let mut fresh = WorldSim::new(db).expect("boot fresh sim");
        store.load_slot(1, &mut fresh).expect("load slot 1");
        assert_eq!(fresh.tick_count(), 120);
        assert_eq!(fresh.current_map().id, "clockwork_square");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_incompatible_pack_or_missing_character_save_without_mutating_sim() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");
        let baseline_party = sim.party().to_vec();
        let baseline_roster = sim.roster().to_vec();
        let baseline_gold = sim.gold();

        let dir = temp_save_dir("compat");
        let store = SaveStore::new(&dir);

        // Slot 1: save created with an extra pack that is no longer loaded.
        let mut removed_pack_save = sim.to_save_data();
        removed_pack_save.pack_ids = vec!["sandbox".to_string(), "removed_mod".to_string()];
        removed_pack_save.gold = 777;
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            store.slot_path(1).unwrap(),
            serde_json::to_string(&removed_pack_save).unwrap(),
        )
        .unwrap();

        let err = store
            .load_slot(1, &mut sim)
            .expect_err("missing required pack must be rejected before restore");
        assert!(matches!(
            err,
            SaveStoreError::Sim(SimError::IncompatiblePacks { ref missing, .. })
            if missing == &["removed_mod".to_string()]
        ));
        assert_eq!(sim.gold(), baseline_gold);
        assert_eq!(sim.party(), baseline_party.as_slice());

        // Slot 2: pack_ids matches loaded database, but references a missing modded hero.
        let mut missing_char_save = sim.to_save_data();
        missing_char_save
            .party
            .push("hero.removed_mod_ally".to_string());
        missing_char_save
            .roster
            .push("hero.removed_mod_ally".to_string());
        fs::write(
            store.slot_path(2).unwrap(),
            serde_json::to_string(&missing_char_save).unwrap(),
        )
        .unwrap();

        let err = store
            .load_slot(2, &mut sim)
            .expect_err("missing saved character must be rejected before restore");
        assert!(matches!(
            err,
            SaveStoreError::Sim(SimError::UnknownCharacter(ref id))
            if id == "hero.removed_mod_ally"
        ));
        assert_eq!(sim.party(), baseline_party.as_slice());
        assert_eq!(sim.roster(), baseline_roster.as_slice());

        // Additive packs still load base saves cleanly.
        let listed = store.list_slots(&db);
        assert!(listed[0].occupied && !listed[0].compatible);
        assert!(listed[1].occupied && !listed[1].compatible);

        let mut additive_db = db;
        additive_db.pack_ids.push("extra_music".to_string());
        let additive_listed = store.list_slots(&additive_db);
        let mut additive_sim = WorldSim::new(additive_db).expect("boot additive sim");
        let base_save = sim.to_save_data();
        fs::write(
            store.slot_path(3).unwrap(),
            serde_json::to_string(&base_save).unwrap(),
        )
        .unwrap();
        assert!(!additive_listed[2].occupied);
        store
            .load_slot(3, &mut additive_sim)
            .expect("base save should load into additive pack stack");
        assert!(store.list_slots(additive_sim.db())[2].compatible);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_save_with_missing_or_invalid_items_without_mutating_sim() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db.clone()).expect("boot sim");
        let baseline_gold = sim.gold();
        let baseline_equip = sim.equipment("hero.traveler");

        let dir = temp_save_dir("item-compat");
        let store = SaveStore::new(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Case A: removed inventory item in save.
        let mut missing_inv_save = sim.to_save_data();
        missing_inv_save
            .inventory
            .insert("item.removed_relic".to_string(), 2);
        missing_inv_save.gold = 999;
        fs::write(
            store.slot_path(1).unwrap(),
            serde_json::to_string(&missing_inv_save).unwrap(),
        )
        .unwrap();
        let err = store
            .load_slot(1, &mut sim)
            .expect_err("missing inventory item must be rejected before restore");
        assert!(matches!(
            err,
            SaveStoreError::Sim(SimError::UnknownItem(ref id)) if id == "item.removed_relic"
        ));
        assert!(!store.list_slots(&db)[0].compatible);
        assert_eq!(sim.gold(), baseline_gold);
        assert_eq!(sim.item_count("item.removed_relic"), 0);

        // Case B: removed equipped item in save.
        let mut missing_equip_save = sim.to_save_data();
        missing_equip_save
            .equipment
            .get_mut("hero.traveler")
            .expect("traveler equipment")
            .weapon = Some("item.removed_blade".to_string());
        fs::write(
            store.slot_path(2).unwrap(),
            serde_json::to_string(&missing_equip_save).unwrap(),
        )
        .unwrap();
        let err = store
            .load_slot(2, &mut sim)
            .expect_err("missing equipped item must be rejected before restore");
        assert!(matches!(
            err,
            SaveStoreError::Sim(SimError::UnknownItem(ref id)) if id == "item.removed_blade"
        ));
        assert!(!store.list_slots(&db)[1].compatible);
        assert_eq!(sim.equipment("hero.traveler"), baseline_equip);

        // Case C: equipped item restricted to another character.
        let mut invalid_equip_save = sim.to_save_data();
        invalid_equip_save
            .equipment
            .get_mut("hero.traveler")
            .expect("traveler equipment")
            .weapon = Some("item.spark_wrench".to_string());
        fs::write(
            store.slot_path(3).unwrap(),
            serde_json::to_string(&invalid_equip_save).unwrap(),
        )
        .unwrap();
        let err = store
            .load_slot(3, &mut sim)
            .expect_err("user-restricted equipped item must be rejected before restore");
        assert!(matches!(
            err,
            SaveStoreError::Sim(SimError::InvalidEquipment {
                ref character,
                ref item,
                slot: "Weapon",
            }) if character == "hero.traveler" && item == "item.spark_wrench"
        ));
        assert!(!store.list_slots(&db)[2].compatible);
        assert_eq!(sim.equipment("hero.traveler"), baseline_equip);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn paired_mod_state_sidecar_commits_restores_and_erases_atomically() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let dir = temp_save_dir("paired-sidecar");
        let store = SaveStore::new(&dir);

        // Vanilla save with empty mod_state writes primary only (no sidecar file).
        let vanilla_sim = WorldSim::new(db.clone()).expect("boot vanilla sim");
        store.save_slot(2, &vanilla_sim).expect("save vanilla slot");
        let vanilla_paths = store.paired_slot_paths(2).unwrap();
        assert!(vanilla_paths.primary_path().exists());
        assert!(!vanilla_paths.sidecar_path().exists());

        // Modded save writes BOTH primary save and paired `mod_state.json` sidecar.
        let mut modded_sim = WorldSim::new(db.clone()).expect("boot modded sim");
        modded_sim.mod_state_mut().set_flag(
            &kit_state::StateKey::parse("mod_a:field_ticked").unwrap(),
            true,
        );
        modded_sim
            .mod_state_mut()
            .set_var(&kit_state::StateKey::parse("mod_a:coro_val").unwrap(), 77);
        store.save_slot(1, &modded_sim).expect("save modded slot");
        let mod_paths = store.paired_slot_paths(1).unwrap();
        assert!(mod_paths.primary_path().exists());
        assert!(mod_paths.sidecar_path().exists());

        // Loading into a fresh sim restores BOTH primary save and mod sidecar.
        let mut restored = WorldSim::new(db).expect("fresh sim");
        store.load_slot(1, &mut restored).expect("load modded slot");
        assert!(
            restored
                .mod_state()
                .flag(&kit_state::StateKey::parse("mod_a:field_ticked").unwrap())
        );
        assert_eq!(
            restored
                .mod_state()
                .var(&kit_state::StateKey::parse("mod_a:coro_val").unwrap()),
            77
        );

        // Overwriting slot 1 with vanilla empty mod_state removes stale sidecar atomically.
        store
            .save_slot(1, &vanilla_sim)
            .expect("overwrite with vanilla");
        assert!(mod_paths.primary_path().exists());
        assert!(!mod_paths.sidecar_path().exists());

        // Re-save modded state and verify `erase_slot` removes both files cleanly.
        store.save_slot(1, &modded_sim).expect("re-save modded");
        assert!(mod_paths.sidecar_path().exists());
        store.erase_slot(1).expect("erase slot 1");
        assert!(!mod_paths.primary_path().exists());
        assert!(!mod_paths.sidecar_path().exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
