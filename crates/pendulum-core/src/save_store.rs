use std::fs;
use std::path::{Path, PathBuf};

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
    Sim(#[from] SimError),
}

/// File-backed manager reading and writing JSON save slots in a dedicated directory.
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
        if !(1..=SAVE_SLOT_COUNT).contains(&slot) {
            return Err(SaveStoreError::InvalidSlot(slot));
        }
        Ok(self.dir.join(format!("slot_{slot}.json")))
    }

    /// Reads lightweight summaries for all `1..=SAVE_SLOT_COUNT` slots.
    pub fn list_slots(&self, db: &GameDatabase) -> Vec<SaveSlotSummary> {
        (1..=SAVE_SLOT_COUNT)
            .map(|slot| self.read_summary(slot, db))
            .collect()
    }

    /// Atomically writes the portable save into `slot` (`1..=SAVE_SLOT_COUNT`).
    pub fn save_slot(&self, slot: u8, sim: &WorldSim) -> Result<(), SaveStoreError> {
        self.save_data_to_slot(slot, &sim.portable_save_data())
    }

    /// Atomically writes `data` into `slot` (`1..=SAVE_SLOT_COUNT`).
    pub fn save_data_to_slot(&self, slot: u8, data: &SaveData) -> Result<(), SaveStoreError> {
        let path = self.slot_path(slot)?;
        fs::create_dir_all(&self.dir).map_err(|source| SaveStoreError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let json = serde_json::to_string_pretty(data).map_err(|source| SaveStoreError::Json {
            path: path.clone(),
            source,
        })?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|source| SaveStoreError::Io {
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, &path).map_err(|source| SaveStoreError::Io { path, source })?;
        Ok(())
    }

    /// Loads `slot` from disk and restores `sim` cleanly.
    pub fn load_slot(&self, slot: u8, sim: &mut WorldSim) -> Result<(), SaveStoreError> {
        let data = self.read_slot_data(slot)?;
        sim.restore_save(&data)?;
        Ok(())
    }

    /// Starts New Game+ from cleared `slot`, carrying progression while resetting campaign state.
    pub fn load_slot_new_game_plus(
        &self,
        slot: u8,
        sim: &mut WorldSim,
    ) -> Result<(), SaveStoreError> {
        let cleared = self.read_slot_data(slot)?;
        if cleared.clear_count == 0 {
            return Err(SaveStoreError::NotClearedForNewGamePlus(slot));
        }
        let ng_plus = sim.create_new_game_plus_save(&cleared)?;
        sim.restore_save(&ng_plus)?;
        Ok(())
    }

    fn read_slot_data(&self, slot: u8) -> Result<SaveData, SaveStoreError> {
        let path = self.slot_path(slot)?;
        let raw = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(SaveStoreError::EmptySlot(slot));
            }
            Err(source) => return Err(SaveStoreError::Io { path, source }),
        };
        serde_json::from_str(&raw).map_err(|source| SaveStoreError::Json { path, source })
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
        let Ok(path) = self.slot_path(slot) else {
            return empty;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return empty;
        };
        let Ok(data) = serde_json::from_str::<SaveData>(&raw) else {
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
}
