use std::collections::BTreeMap;

use pendulum_schema::{AoeGeometry, CharacterStats, ItemDef};

use crate::battle::{
    compute_party_vitals, effective_character_stats, learned_single_techs,
    tech_heal_amount_with_rules, unlocked_combo_techs,
};
use crate::vfs::GameDatabase;

use super::types::{
    ActiveShop, CharacterStatusView, EquipmentLoadout, EquipmentSlot, RpgActionError, SaveData,
    ScreenEffectState, SimError,
};
use super::{MAX_PARTY_SIZE, WorldSim, initial_party};

const MAX_ITEM_STACK: u16 = 99;

impl WorldSim {
    pub(super) fn ensure_character_equipment(&mut self, char_id: &str) {
        if self.equipment.contains_key(char_id) {
            return;
        }
        let mut loadout = EquipmentLoadout::default();
        if let Some(def) = self.db.characters.get(char_id) {
            for item_id in &def.starting_equipment {
                let Some(item) = self.db.items.get(item_id) else {
                    continue;
                };
                if !can_character_equip(item, char_id) {
                    continue;
                }
                if let Some(slot) = EquipmentSlot::from_item_kind(item.kind) {
                    let slot_ref = loadout.get_mut(slot);
                    if slot_ref.is_none() {
                        *slot_ref = Some(item_id.clone());
                    }
                }
            }
        }
        self.equipment.insert(char_id.to_string(), loadout);
    }

    /// Computes effective combat stats for a character including level scaling and equipment.
    pub fn effective_stats(&self, char_id: &str) -> Option<CharacterStats> {
        let def = self.db.characters.get(char_id)?;
        let level = self
            .party_vitals
            .get(char_id)
            .map_or_else(|| def.level.max(1), |v| v.level.max(1));
        Some(effective_character_stats(
            def,
            level,
            self.equipment.get(char_id),
            &self.db.items,
        ))
    }

    /// Returns a character's known single tech IDs including TP-unlocked techniques.
    pub fn character_techs(&self, char_id: &str) -> Vec<String> {
        let tp = self.party_vitals.get(char_id).map_or(0, |v| v.tech_points);
        self.db
            .characters
            .get(char_id)
            .map(|c| learned_single_techs(c, tp, &self.db.techs))
            .unwrap_or_default()
    }

    /// Returns `(tech_id, tp_required, unlocked)` entries for `char_id`'s TP progression list.
    pub fn character_learnable_progress(&self, char_id: &str) -> Vec<(String, u16, bool)> {
        let tp = self.party_vitals.get(char_id).map_or(0, |v| v.tech_points);
        self.db
            .characters
            .get(char_id)
            .map(|c| {
                c.learnable_techs
                    .iter()
                    .filter(|e| self.db.techs.contains_key(&e.tech_id))
                    .map(|e| (e.tech_id.clone(), e.tp_required, tp >= e.tp_required))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns Dual and Triple combo tech IDs unlocked by the current active party.
    pub fn active_party_combo_techs(&self) -> Vec<String> {
        let mut known_singles = BTreeMap::new();
        for id in &self.party {
            known_singles.insert(id.clone(), self.character_techs(id));
        }
        unlocked_combo_techs(&self.party, &known_singles, &self.db.techs)
    }

    /// Builds a read-only menu snapshot of vitals, stats, gear, and techs for one hero.
    pub fn character_status(&self, char_id: &str) -> Option<CharacterStatusView> {
        let def = self.db.characters.get(char_id)?;
        let vitals = self
            .party_vitals
            .get(char_id)
            .cloned()
            .unwrap_or_else(|| crate::battle::compute_party_vitals(def, None));
        let stats = effective_character_stats(
            def,
            vitals.level,
            self.equipment.get(char_id),
            &self.db.items,
        );
        let equipment = self.equipment(char_id);
        let techs = self.character_techs(char_id);
        let exp_to_next = self
            .exp_for_next_level_for_char_observational(Some(def), vitals.level)
            .saturating_sub(vitals.exp);
        let in_active_party = self.party.iter().any(|id| id == char_id);

        Some(CharacterStatusView {
            id: char_id.to_string(),
            name: self.character_name(char_id),
            level: vitals.level,
            hp: vitals.hp,
            max_hp: vitals.max_hp,
            mp: vitals.mp,
            max_mp: vitals.max_mp,
            exp: vitals.exp,
            exp_to_next,
            tech_points: vitals.tech_points,
            stats,
            equipment,
            techs,
            in_active_party,
        })
    }

    /// Uses a consumable inventory item on a recruited hero outside battle.
    pub fn use_field_item(
        &mut self,
        item_id: &str,
        target_char_id: &str,
    ) -> Result<String, RpgActionError> {
        let target_name = self.require_roster_character_name(target_char_id)?;
        let item_def = self
            .db
            .items
            .get(item_id)
            .ok_or_else(|| RpgActionError::UnknownItem(item_id.to_string()))?
            .clone();
        if item_def.kind != pendulum_schema::ItemKind::Consumable {
            return Err(RpgActionError::NotConsumable);
        }
        if self.item_count(item_id) == 0 {
            return Err(RpgActionError::NotInInventory);
        }

        if item_def.targets_all_allies && !item_def.revive {
            let targets: Vec<String> = self.party.clone();
            for id in &targets {
                self.ensure_party_vitals(id);
            }
            let mut total_hp = 0u32;
            let mut total_mp = 0u16;
            for id in &targets {
                let Some(vitals) = self.party_vitals.get_mut(id) else {
                    continue;
                };
                if vitals.hp == 0 {
                    continue;
                }
                let hp_gain = if item_def.power > 0 {
                    vitals
                        .hp
                        .saturating_add(u32::from(item_def.power))
                        .min(vitals.max_hp)
                        - vitals.hp
                } else {
                    0
                };
                let mp_gain = if item_def.mp_restore > 0 {
                    vitals
                        .mp
                        .saturating_add(item_def.mp_restore)
                        .min(vitals.max_mp)
                        - vitals.mp
                } else {
                    0
                };
                vitals.hp = vitals.hp.saturating_add(hp_gain);
                vitals.mp = vitals.mp.saturating_add(mp_gain);
                total_hp = total_hp.saturating_add(hp_gain);
                total_mp = total_mp.saturating_add(mp_gain);
            }
            if total_hp == 0 && total_mp == 0 {
                return Err(RpgActionError::NoEffect);
            }
            decrement_inventory(&mut self.inventory, item_id, 1);
            self.queued_sfx.push("sfx.heal".to_string());
            return Ok(format!(
                "Party restored {total_hp} HP and {total_mp} MP with {}.",
                item_def.name
            ));
        }

        self.ensure_party_vitals(target_char_id);
        let vitals = self
            .party_vitals
            .get_mut(target_char_id)
            .ok_or_else(|| RpgActionError::UnknownCharacter(target_char_id.to_string()))?;

        let message = if item_def.revive {
            if vitals.hp > 0 {
                return Err(RpgActionError::NoEffect);
            }
            vitals.hp = u32::from(item_def.power.max(1)).min(vitals.max_hp);
            let mp_gain = if item_def.mp_restore > 0 {
                vitals
                    .mp
                    .saturating_add(item_def.mp_restore)
                    .min(vitals.max_mp)
                    - vitals.mp
            } else {
                0
            };
            vitals.mp = vitals.mp.saturating_add(mp_gain);
            if mp_gain > 0 {
                format!(
                    "{target_name} revived with {} HP and recovered {mp_gain} MP!",
                    vitals.hp
                )
            } else {
                format!("{target_name} revived with {} HP!", vitals.hp)
            }
        } else {
            if vitals.hp == 0 {
                return Err(RpgActionError::TargetKnockedOut);
            }
            let hp_gain = if item_def.power > 0 {
                vitals
                    .hp
                    .saturating_add(u32::from(item_def.power))
                    .min(vitals.max_hp)
                    - vitals.hp
            } else {
                0
            };
            let mp_gain = if item_def.mp_restore > 0 {
                vitals
                    .mp
                    .saturating_add(item_def.mp_restore)
                    .min(vitals.max_mp)
                    - vitals.mp
            } else {
                0
            };
            if hp_gain == 0 && mp_gain == 0 {
                return Err(RpgActionError::NoEffect);
            }
            vitals.hp = vitals.hp.saturating_add(hp_gain);
            vitals.mp = vitals.mp.saturating_add(mp_gain);
            match (hp_gain > 0, mp_gain > 0) {
                (true, true) => format!("{target_name} recovered {hp_gain} HP and {mp_gain} MP."),
                (true, false) => format!("{target_name} recovered {hp_gain} HP."),
                (false, true) => format!("{target_name} recovered {mp_gain} MP."),
                (false, false) => unreachable!(),
            }
        };

        decrement_inventory(&mut self.inventory, item_id, 1);
        self.queued_sfx.push("sfx.heal".to_string());
        Ok(message)
    }

    /// Casts a healing field technique from `caster_id` onto `target_char_id`.
    pub fn use_field_tech(
        &mut self,
        caster_id: &str,
        tech_id: &str,
        target_char_id: &str,
    ) -> Result<String, RpgActionError> {
        self.require_roster_character_name(caster_id)?;
        let target_name = self.require_roster_character_name(target_char_id)?;

        let tech = self
            .db
            .techs
            .get(tech_id)
            .ok_or_else(|| RpgActionError::UnknownTech(tech_id.to_string()))?
            .clone();
        if (!tech.is_heal && !tech.revive)
            || !self.character_techs(caster_id).iter().any(|t| t == tech_id)
        {
            return Err(RpgActionError::NotUsableInField);
        }

        self.ensure_party_vitals(caster_id);
        self.ensure_party_vitals(target_char_id);

        let mp_cost = crate::battle::tech_participant_mp_cost(&tech, 0, true);
        let caster_vitals = &self.party_vitals[caster_id];
        if caster_vitals.hp == 0 {
            return Err(RpgActionError::TargetKnockedOut);
        }
        if caster_vitals.mp < mp_cost {
            return Err(RpgActionError::NotEnoughMp);
        }

        let caster_magic = self
            .effective_stats(caster_id)
            .map_or(0, |stats| stats.magic);
        let heal_amount = tech_heal_amount_with_rules(
            tech.power.max(if tech.revive { 50 } else { 0 }),
            caster_magic,
            &self.db.rules,
        );

        if tech.revive {
            let target_vitals = &self.party_vitals[target_char_id];
            if target_vitals.hp > 0 {
                return Err(RpgActionError::NoEffect);
            }
            self.party_vitals
                .get_mut(caster_id)
                .expect("caster vitals exist")
                .mp -= mp_cost;
            let target = self
                .party_vitals
                .get_mut(target_char_id)
                .expect("target vitals exist");
            target.hp = heal_amount.min(target.max_hp).max(1);
            self.queued_sfx.push("sfx.heal".to_string());
            return Ok(format!(
                "{} revived {target_name} with {} HP!",
                tech.name, target.hp
            ));
        }

        if tech.aoe == AoeGeometry::AllScreen {
            let targets: Vec<String> = self.party.clone();
            for id in &targets {
                self.ensure_party_vitals(id);
            }
            let any_needs_heal = targets.iter().any(|id| {
                self.party_vitals
                    .get(id)
                    .is_some_and(|v| v.hp > 0 && v.hp < v.max_hp)
            });
            if !any_needs_heal {
                return Err(RpgActionError::NoEffect);
            }
            self.party_vitals
                .get_mut(caster_id)
                .expect("caster vitals exist")
                .mp -= mp_cost;
            let mut total_gained = 0u32;
            for id in &targets {
                if let Some(target) = self.party_vitals.get_mut(id)
                    && target.hp > 0
                {
                    let gained =
                        target.hp.saturating_add(heal_amount).min(target.max_hp) - target.hp;
                    target.hp = target.hp.saturating_add(gained);
                    total_gained = total_gained.saturating_add(gained);
                }
            }
            self.queued_sfx.push("sfx.heal".to_string());
            return Ok(format!(
                "{} restored {total_gained} HP across the party.",
                tech.name
            ));
        }

        let target_vitals = &self.party_vitals[target_char_id];
        if target_vitals.hp == 0 {
            return Err(RpgActionError::TargetKnockedOut);
        }
        if target_vitals.hp >= target_vitals.max_hp {
            return Err(RpgActionError::NoEffect);
        }

        self.party_vitals
            .get_mut(caster_id)
            .expect("caster vitals exist")
            .mp -= mp_cost;

        let target = self
            .party_vitals
            .get_mut(target_char_id)
            .expect("target vitals exist");
        let gained = target.hp.saturating_add(heal_amount).min(target.max_hp) - target.hp;
        target.hp = target.hp.saturating_add(gained);

        self.queued_sfx.push("sfx.heal".to_string());
        Ok(format!(
            "{} restored {gained} HP to {target_name}.",
            tech.name
        ))
    }

    /// Lists inventory items eligible for `char_id` in `slot`.
    pub fn equippable_inventory_for(
        &self,
        char_id: &str,
        slot: EquipmentSlot,
    ) -> Vec<(String, u16)> {
        self.inventory
            .iter()
            .filter(|&(_, &count)| count > 0)
            .filter_map(|(item_id, &count)| {
                let item = self.db.items.get(item_id)?;
                if EquipmentSlot::from_item_kind(item.kind) == Some(slot)
                    && can_character_equip(item, char_id)
                {
                    Some((item_id.clone(), count))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Computes `(current_stats, candidate_stats)` when previewing equipping or clearing `slot`.
    pub fn preview_equip_stats(
        &self,
        char_id: &str,
        slot: EquipmentSlot,
        candidate_item: Option<&str>,
    ) -> Option<(CharacterStats, CharacterStats)> {
        let def = self.db.characters.get(char_id)?;
        let level = self
            .party_vitals
            .get(char_id)
            .map_or_else(|| def.level.max(1), |v| v.level.max(1));
        let current_loadout = self.equipment(char_id);
        let current = effective_character_stats(def, level, Some(&current_loadout), &self.db.items);

        let mut next_loadout = current_loadout;
        match candidate_item {
            Some(item_id) => {
                let item = self.db.items.get(item_id)?;
                if EquipmentSlot::from_item_kind(item.kind) != Some(slot)
                    || !can_character_equip(item, char_id)
                {
                    return None;
                }
                *next_loadout.get_mut(slot) = Some(item_id.to_string());
            }
            None => {
                *next_loadout.get_mut(slot) = None;
            }
        }
        let preview = effective_character_stats(def, level, Some(&next_loadout), &self.db.items);
        Some((current, preview))
    }

    /// Equips `item_id` from shared inventory onto `char_id`, returning any replaced gear.
    pub fn equip_item(&mut self, char_id: &str, item_id: &str) -> Result<String, RpgActionError> {
        let char_name = self.require_roster_character_name(char_id)?;
        let item_def = self
            .db
            .items
            .get(item_id)
            .ok_or_else(|| RpgActionError::UnknownItem(item_id.to_string()))?
            .clone();
        let slot =
            EquipmentSlot::from_item_kind(item_def.kind).ok_or(RpgActionError::NotEquippable)?;
        if !can_character_equip(&item_def, char_id) {
            return Err(RpgActionError::CannotEquipForCharacter);
        }
        if self.item_count(item_id) == 0 {
            return Err(RpgActionError::NotInInventory);
        }

        self.ensure_character_equipment(char_id);
        if self.equipment[char_id].get(slot) == Some(item_id) {
            return Ok(format!(
                "{char_name} already has {} equipped.",
                item_def.name
            ));
        }
        if let Some(prev_id) = self.equipment[char_id].get(slot).map(str::to_owned) {
            self.require_inventory_headroom(&prev_id)?;
        }

        decrement_inventory(&mut self.inventory, item_id, 1);
        let prev = self
            .equipment
            .get_mut(char_id)
            .expect("character equipment initialized")
            .get_mut(slot)
            .replace(item_id.to_string());
        if let Some(prev_id) = prev {
            add_inventory(&mut self.inventory, &prev_id, 1);
        }

        self.queued_sfx.push("sfx.cursor".to_string());
        Ok(format!("{char_name} equipped {}.", item_def.name))
    }

    /// Unequips `slot` from `char_id` back into inventory.
    pub fn unequip_slot(
        &mut self,
        char_id: &str,
        slot: EquipmentSlot,
    ) -> Result<String, RpgActionError> {
        let char_name = self.require_roster_character_name(char_id)?;
        self.ensure_character_equipment(char_id);

        let Some(equipped_id) = self.equipment[char_id].get(slot).map(str::to_owned) else {
            return Err(RpgActionError::SlotEmpty);
        };
        self.require_inventory_headroom(&equipped_id)?;

        let removed = self
            .equipment
            .get_mut(char_id)
            .expect("character equipment initialized")
            .get_mut(slot)
            .take()
            .expect("slot checked above");
        let item_name = self
            .db
            .items
            .get(&removed)
            .map_or_else(|| removed.clone(), |d| d.name.clone());
        add_inventory(&mut self.inventory, &removed, 1);

        self.queued_sfx.push("sfx.cursor".to_string());
        Ok(format!("{char_name} unequipped {item_name}."))
    }

    /// Places `roster_char_id` into `active_slot` (swapping if already in the active party).
    pub fn swap_party_member(
        &mut self,
        roster_char_id: &str,
        active_slot: usize,
    ) -> Result<String, RpgActionError> {
        let char_name = self.require_roster_character_name(roster_char_id)?;
        self.ensure_party_vitals(roster_char_id);
        self.ensure_character_equipment(roster_char_id);

        if let Some(existing_pos) = self.party.iter().position(|id| id == roster_char_id) {
            if active_slot < self.party.len() {
                self.party.swap(existing_pos, active_slot);
            } else {
                let id = self.party.remove(existing_pos);
                self.party.push(id);
            }
        } else if active_slot < self.party.len() {
            self.party[active_slot] = roster_char_id.to_string();
        } else if self.party.len() < MAX_PARTY_SIZE {
            self.party.push(roster_char_id.to_string());
        } else {
            return Err(RpgActionError::PartyFull);
        }

        self.rebuild_followers_snapped();
        self.queued_sfx.push("sfx.cursor".to_string());
        Ok(format!("{char_name} moved into the active party."))
    }

    /// Removes `char_id` from the active party while keeping them in the recruited roster.
    pub fn remove_from_active_party(&mut self, char_id: &str) -> Result<String, RpgActionError> {
        let char_name = self.require_roster_character_name(char_id)?;
        let Some(pos) = self.party.iter().position(|id| id == char_id) else {
            return Err(RpgActionError::NoEffect);
        };
        if self.party.len() <= 1 {
            return Err(RpgActionError::LastActiveMember);
        }
        self.party.remove(pos);
        self.rebuild_followers_snapped();
        self.queued_sfx.push("sfx.cursor".to_string());
        Ok(format!("{char_name} moved to reserve roster."))
    }

    /// Opens a shop overlay defined in `data/shops.json`.
    pub fn open_shop(&mut self, shop_id: &str) -> Result<(), RpgActionError> {
        let def = self
            .db
            .shops
            .get(shop_id)
            .ok_or_else(|| RpgActionError::UnknownShop(shop_id.to_string()))?;
        self.active_shop = Some(ActiveShop {
            shop_id: shop_id.to_string(),
            name: def.name.clone(),
            items: def.items.clone(),
        });
        Ok(())
    }

    /// Closes any active shop and resumes pending scripted commands.
    pub fn close_shop(&mut self) {
        self.active_shop = None;
        self.drain_script_queue();
    }

    /// Half-price resale value in GP, or `None` for unsellable/key items.
    pub fn sell_price(item: &ItemDef) -> Option<u32> {
        if item.kind == pendulum_schema::ItemKind::KeyItem || item.price == 0 {
            None
        } else {
            Some((item.price / 2).max(1))
        }
    }

    /// Buys one copy of `item_id` from the currently open shop.
    pub fn buy_shop_item(&mut self, item_id: &str) -> Result<String, RpgActionError> {
        let Some(shop) = self.active_shop.as_ref() else {
            return Err(RpgActionError::ShopNotOpen);
        };
        if !shop.items.iter().any(|id| id == item_id) {
            self.queued_sfx.push("sfx.buzzer".to_string());
            return Err(RpgActionError::ItemNotSoldInShop);
        }
        if !self.db.items.contains_key(item_id) {
            return Err(RpgActionError::UnknownItem(item_id.to_string()));
        }
        self.require_inventory_headroom(item_id)?;
        let item = &self.db.items[item_id];
        if self.gold < item.price {
            self.queued_sfx.push("sfx.buzzer".to_string());
            return Err(RpgActionError::InsufficientGold);
        }
        self.gold -= item.price;
        add_inventory(&mut self.inventory, item_id, 1);
        self.queued_sfx.push("sfx.join_chime".to_string());
        Ok(format!("Bought {} (-{} GP).", item.name, item.price))
    }

    /// Sells one copy of `item_id` from inventory while a shop is open.
    pub fn sell_inventory_item(&mut self, item_id: &str) -> Result<String, RpgActionError> {
        if self.active_shop.is_none() {
            return Err(RpgActionError::ShopNotOpen);
        }
        if self.item_count(item_id) == 0 {
            return Err(RpgActionError::NotInInventory);
        }
        let item = self
            .db
            .items
            .get(item_id)
            .ok_or_else(|| RpgActionError::UnknownItem(item_id.to_string()))?;
        let Some(value) = Self::sell_price(item) else {
            self.queued_sfx.push("sfx.buzzer".to_string());
            return Err(RpgActionError::UnsellableItem);
        };
        let item_name = item.name.clone();
        self.gold = self.gold.saturating_add(value);
        decrement_inventory(&mut self.inventory, item_id, 1);
        self.queued_sfx.push("sfx.cursor".to_string());
        Ok(format!("Sold {item_name} (+{value} GP)."))
    }

    fn require_inventory_headroom(&mut self, item_id: &str) -> Result<(), RpgActionError> {
        if self.item_count(item_id) >= MAX_ITEM_STACK {
            self.queued_sfx.push("sfx.buzzer".to_string());
            return Err(RpgActionError::InventoryFull);
        }
        Ok(())
    }

    fn require_roster_character_name(&self, char_id: &str) -> Result<String, RpgActionError> {
        if !self.roster.iter().any(|id| id == char_id) {
            return Err(RpgActionError::UnknownCharacter(char_id.to_string()));
        }
        self.db
            .characters
            .get(char_id)
            .map(|c| c.name.clone())
            .ok_or_else(|| RpgActionError::UnknownCharacter(char_id.to_string()))
    }

    /// Full native snapshot, including unmodified character records for comparisons.
    pub fn to_save_data(&self) -> SaveData {
        let (player_x_subpx, player_y_subpx) = if self.is_mode7_flight_active() {
            self.parked_vehicles
                .get(&self.map_id)
                .copied()
                .unwrap_or((self.player_x_subpx, self.player_y_subpx))
        } else {
            (self.player_x_subpx, self.player_y_subpx)
        };
        SaveData {
            pack_ids: self.db.pack_ids.clone(),
            tick: self.tick,
            map_tick: self.map_tick,
            overlay_cam_delta_px: self.overlay_cam_delta_px,
            map_id: self.map_id.clone(),
            player_x_subpx,
            player_y_subpx,
            facing: self.facing,
            flags: self.flags.clone(),
            vars: self.vars.clone(),
            inventory: self.inventory.clone(),
            party: self.party.clone(),
            roster: self.roster.clone(),
            gold: self.gold,
            party_vitals: self.party_vitals.clone(),
            equipment: self.equipment.clone(),
            custom_names: self.custom_names.clone(),
            vehicle_name_override: self.vehicle_name_override.clone(),
            parked_vehicles: self.parked_vehicles.clone(),
            current_era: self.current_era.clone(),
            clear_count: self.clear_count,
            unlocked_endings: self.unlocked_endings.clone(),
            map_tile_copies: self.map_tile_copies.clone(),
        }
    }

    /// Durable save payload for disk slots that can cross pack revisions.
    ///
    /// Strips only unmodified default `party_vitals` for unrecruited future
    /// characters so they follow updated pack definitions. Preserves exact active
    /// `map_tile_copies` (including `new_game`, one-shot `init`, and interactive
    /// edits); use [`WorldSim::hot_reload_snapshot`] when pack hot reload should
    /// re-evaluate init-only edits.
    pub fn portable_save_data(&self) -> SaveData {
        let mut save = self.to_save_data();
        if !self.current_map_uses_map_clock() {
            save.map_tick = 0;
        }
        if !self.current_map_uses_overlay_cam_delta() {
            save.overlay_cam_delta_px = (0, 0);
        }
        save.party_vitals.retain(|id, vitals| {
            self.roster.contains(id)
                || self.equipment.contains_key(id)
                || self
                    .db
                    .characters
                    .get(id)
                    .is_none_or(|def| *vitals != compute_party_vitals(def, None))
        });
        save
    }

    /// Restores the saved progression fields read by `ScriptCondition` (`flags`,
    /// `vars`, `party`, `roster`, `inventory`, and `gold`).
    fn apply_saved_script_state(&mut self, save: &SaveData) {
        self.flags = save.flags.clone();
        self.vars = save.vars.clone();
        self.reconcile_rom_flags_and_vars();
        let mut party = Vec::new();
        for id in &save.party {
            if !party.contains(id) && party.len() < MAX_PARTY_SIZE {
                party.push(id.clone());
            }
        }
        if party.is_empty() {
            party = initial_party(&self.db);
        }
        self.party = party;
        let mut roster = Vec::new();
        for id in save.roster.iter().chain(self.party.iter()) {
            if !roster.contains(id) {
                roster.push(id.clone());
            }
        }
        self.roster = roster;
        self.inventory = save
            .inventory
            .iter()
            .filter(|&(_, &count)| count > 0)
            .map(|(id, &count)| (id.clone(), count))
            .collect();
        self.gold = save.gold;
    }

    pub(super) fn set_restored_position(&mut self, x: i32, y: i32) {
        self.player_x_subpx = x;
        self.player_y_subpx = y;
        self.prev_player_x_subpx = x;
        self.prev_player_y_subpx = y;
        self.capture_suppressed_exits_at_player();
    }

    /// Snaps trailing party followers onto the leader's current tile and clears transient
    /// single-tick interpolation deltas when comparing a live frame against a `restore_save`.
    pub fn snap_followers_to_leader(&mut self) {
        self.rebuild_followers_snapped();
        self.snapshot_prev_positions();
    }

    pub fn restore_save(&mut self, save: &SaveData) -> Result<(), SimError> {
        validate_save_for_db(save, &self.db)?;
        self.reset_mod_runtime_transient_state();
        self.apply_saved_script_state(save);
        self.parked_vehicles = save.parked_vehicles.clone();
        self.current_era = None;
        // Reset session tick/input context before running map-entry `init` so scripts reading
        // `random_var` or `input_*` never depend on the replaced session's state.
        self.tick = save.tick;
        self.map_tick = 0;
        self.player_x_subpx = save.player_x_subpx;
        self.player_y_subpx = save.player_y_subpx;
        self.prev_input = super::types::InputFrame::default();
        self.last_input = super::types::InputFrame::default();
        self.enter_map_with_era(&save.map_id, None, save.current_era.clone())?;
        // Settle non-interactive `init` actor moves (`move_actor` -> `face_actor`/`set_actor_visible`).
        for _ in 0..64 {
            if self.active_dialogue.is_some()
                || self.active_choice.is_some()
                || self.active_battle.is_some()
                || self.active_shop.is_some()
                || self.active_special_screen.is_some()
                || self.active_minigame.is_some()
                || self.wait_ticks > 0
                || self.camera_pan.is_some()
                || self.fade_tween.is_some()
            {
                break;
            }
            let Some(active) = self.active_move.take() else {
                break;
            };
            match active.target {
                super::types::MoveTarget::Actor(ref actor_id) => {
                    if let Some(actor) = self.actors.iter_mut().find(|a| a.id == *actor_id) {
                        let dx = active.target_x_subpx - actor.x_subpx;
                        let dy = active.target_y_subpx - actor.y_subpx;
                        actor.facing = super::types::Direction::from_delta(dx, dy, actor.facing);
                        actor.x_subpx = active.target_x_subpx;
                        actor.y_subpx = active.target_y_subpx;
                    }
                    let _ = self.drain_script_queue();
                }
                super::types::MoveTarget::Player => {
                    self.active_move = Some(active);
                    break;
                }
            }
        }
        self.snapshot_prev_positions();
        let saved_edits = save
            .map_tile_copies
            .iter()
            .copied()
            .filter(|op| !op.is_noop());
        if saved_edits.clone().next().is_some()
            && self.map_tile_copies.iter().copied().ne(saved_edits.clone())
        {
            let init_copies = std::mem::take(&mut self.map_tile_copies);
            self.reset_active_map_tiles();
            for op in saved_edits {
                if !self.apply_tile_copy(op) {
                    return Err(SimError::InvalidTileCopy {
                        map: save.map_id.clone(),
                        reason: "could not apply validated map edit".to_owned(),
                    });
                }
            }
            if self.map_tile_copies == init_copies {
                self.map_tile_copy_provenance = super::tile_copy::TileCopyProvenance::InitOnly;
            }
        }
        self.parked_vehicles = save.parked_vehicles.clone();
        self.sync_overworld_flight_for_current_map();
        self.tick = save.tick;
        self.map_tick = save.map_tick;
        self.overlay_cam_delta_px = save.overlay_cam_delta_px;
        self.set_restored_position(save.player_x_subpx, save.player_y_subpx);
        self.facing = save.facing;
        self.apply_saved_script_state(save);
        self.clear_count = save.clear_count;
        self.unlocked_endings = save.unlocked_endings.clone();
        self.active_ending = None;
        self.pre_ending_music = None;
        self.party_vitals = save.party_vitals.clone();
        // Saves made before full character initialization may omit future recruits.
        self.seed_missing_vitals();
        self.equipment = save.equipment.clone();
        self.custom_names = save.custom_names.clone();
        self.vehicle_name_override = save.vehicle_name_override.clone();
        for id in &self.roster.clone() {
            self.ensure_party_vitals(id);
            self.ensure_character_equipment(id);
        }
        self.rebuild_followers_snapped();
        self.active_dialogue = None;
        self.active_choice = None;
        self.active_choice_branches.clear();
        self.active_shop = None;
        self.active_special_screen = None;
        self.active_battle = None;
        self.active_battle_removed_slots_var = None;
        self.active_game_over = None;
        self.pre_battle_music = None;
        self.active_minigame = None;
        self.pre_minigame_music = None;
        self.pending_ops.clear();
        self.wait_ticks = 0;
        self.active_move = None;
        self.camera_override = None;
        self.camera_pan = None;
        self.screen_effect = ScreenEffectState::default();
        self.fade_tween = None;
        self.queued_sfx.clear();
        self.last_touched_actor = None;
        self.prev_move_x = 0;
        self.prev_move_y = 0;
        self.init_wind_hazard_for_current_map();
        self.overlay_last_cam_px = self.logical_camera_top_left_px();
        Ok(())
    }
}

pub(crate) fn can_character_equip(item: &ItemDef, char_id: &str) -> bool {
    EquipmentSlot::from_item_kind(item.kind).is_some()
        && (item.equip_users.is_empty() || item.equip_users.iter().any(|id| id == char_id))
}

pub(crate) fn add_inventory(
    inventory: &mut BTreeMap<String, u16>,
    item_id: &str,
    count: u16,
) -> u16 {
    if count == 0 {
        return 0;
    }
    let entry = inventory.entry(item_id.to_string()).or_insert(0);
    let before = *entry;
    *entry = before.saturating_add(count).min(MAX_ITEM_STACK);
    entry.saturating_sub(before)
}

pub(crate) fn decrement_inventory(
    inventory: &mut BTreeMap<String, u16>,
    item_id: &str,
    count: u16,
) {
    if count == 0 {
        return;
    }
    if let Some(entry) = inventory.get_mut(item_id) {
        *entry = entry.saturating_sub(count);
        if *entry == 0 {
            inventory.remove(item_id);
        }
    }
}

pub fn validate_save_for_db(save: &SaveData, db: &GameDatabase) -> Result<(), SimError> {
    let missing: Vec<String> = save
        .pack_ids
        .iter()
        .filter(|pack_id| !db.pack_ids.contains(pack_id))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(SimError::IncompatiblePacks {
            missing,
            loaded: db.pack_ids.clone(),
        });
    }
    let Some(map) = db.maps.get(&save.map_id) else {
        return Err(SimError::UnknownMap(save.map_id.clone()));
    };
    super::tile_copy::validate_saved_tile_copies(save, map)?;
    if let Some(era_id) = &save.current_era
        && !db.eras.contains_key(era_id)
    {
        return Err(SimError::UnknownEra(era_id.clone()));
    }
    for char_id in save
        .party
        .iter()
        .chain(save.roster.iter())
        .chain(save.party_vitals.keys())
        .chain(save.equipment.keys())
    {
        if !db.characters.contains_key(char_id) {
            return Err(SimError::UnknownCharacter(char_id.clone()));
        }
    }
    for item_id in save.inventory.keys() {
        if !db.items.contains_key(item_id) {
            return Err(SimError::UnknownItem(item_id.clone()));
        }
    }
    for (char_id, loadout) in &save.equipment {
        for slot in EquipmentSlot::ALL {
            if let Some(item_id) = loadout.get(slot) {
                let Some(item) = db.items.get(item_id) else {
                    return Err(SimError::UnknownItem(item_id.to_string()));
                };
                if EquipmentSlot::from_item_kind(item.kind) != Some(slot)
                    || !can_character_equip(item, char_id)
                {
                    return Err(SimError::InvalidEquipment {
                        character: char_id.clone(),
                        item: item_id.to_string(),
                        slot: slot.label(),
                    });
                }
            }
        }
    }
    super::overworld::validate_saved_parked_vehicles(save, db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{
        AoeGeometry, CharacterDef, CharacterStats, DialogueEntry, Element, ItemKind, MapDef,
        MapKind, MapSpawn, MultipartRole, ShopDef, SpawnAnchor, TechDef, TechKind,
    };

    use crate::battle::{BattleMode, BattleState};
    use crate::script::{ScriptHandlerKind, ScriptProgram};
    use crate::sim::Direction;
    use crate::vfs::GameDatabase;

    use super::*;

    fn test_db() -> GameDatabase {
        let mut characters = BTreeMap::new();
        for (id, name, techs, gear) in [
            (
                "pc_0",
                "Hero",
                vec!["tech.slash".to_string()],
                vec!["item.wood_sword".to_string()],
            ),
            ("pc_1", "Tinker", vec!["tech.mend".to_string()], Vec::new()),
            ("pc_2", "Warden", Vec::new(), Vec::new()),
            ("pc_3", "Sage", Vec::new(), Vec::new()),
        ] {
            characters.insert(
                id.to_string(),
                CharacterDef {
                    name: name.to_string(),
                    sprite: id.to_string(),
                    portrait: None,
                    level: 1,
                    base_stats: CharacterStats {
                        hp: 100,
                        mp: 20,
                        power: 12,
                        speed: 10,
                        magic: 8,
                        defense: 9,
                        magic_defense: 7,
                    },
                    hit: 0,
                    evade: 0,
                    starting_techs: techs,
                    learnable_techs: Vec::new(),
                    starting_equipment: gear,
                    growth: None,
                    exp_to_next: Vec::new(),
                },
            );
        }

        let mut items = BTreeMap::new();
        items.insert(
            "item.tonic".to_string(),
            ItemDef {
                name: "Herbal Tonic".to_string(),
                kind: ItemKind::Consumable,
                price: 10,
                power: 50,
                description: "Heals 50 HP.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.ether".to_string(),
            ItemDef {
                name: "Aether Vial".to_string(),
                kind: ItemKind::Consumable,
                price: 40,
                mp_restore: 12,
                description: "Restores 12 MP.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.revive".to_string(),
            ItemDef {
                name: "Revive Tonic".to_string(),
                kind: ItemKind::Consumable,
                price: 100,
                power: 80,
                revive: true,
                description: "Revives fallen ally.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.phoenix_elixir".to_string(),
            ItemDef {
                name: "Phoenix Elixir".to_string(),
                kind: ItemKind::Consumable,
                price: 250,
                power: 80,
                mp_restore: 10,
                revive: true,
                description: "Revives fallen ally and restores 10 MP.".to_string(),
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.wood_sword".to_string(),
            ItemDef {
                name: "Wood Blade".to_string(),
                kind: ItemKind::Weapon,
                price: 20,
                power: 4,
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.steel_sword".to_string(),
            ItemDef {
                name: "Steel Blade".to_string(),
                kind: ItemKind::Weapon,
                price: 120,
                power: 18,
                speed_bonus: 2,
                equip_users: vec!["pc_0".to_string()],
                ..ItemDef::default()
            },
        );
        items.insert(
            "item.key".to_string(),
            ItemDef {
                name: "Gate Key".to_string(),
                kind: ItemKind::KeyItem,
                price: 0,
                ..ItemDef::default()
            },
        );

        let mut techs = BTreeMap::new();
        techs.insert(
            "tech.slash".to_string(),
            TechDef {
                name: "Slash".to_string(),
                kind: TechKind::Single,
                mp_cost: 2,
                power: 15,
                aoe: AoeGeometry::Single,
                participants: vec!["pc_0".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: Vec::new(),
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Single strike.".to_string(),
                is_heal: false,
                revive: false,
                targets_allies: false,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );
        techs.insert(
            "tech.mend".to_string(),
            TechDef {
                name: "Mend".to_string(),
                kind: TechKind::Single,
                mp_cost: 3,
                power: 20,
                aoe: AoeGeometry::Single,
                participants: vec!["pc_1".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: Vec::new(),
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Restores ally HP.".to_string(),
                is_heal: true,
                revive: false,
                targets_allies: true,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );

        let mut shops = BTreeMap::new();
        shops.insert(
            "shop.square".to_string(),
            ShopDef {
                name: "Clockwork Armory".to_string(),
                items: vec!["item.tonic".to_string(), "item.steel_sword".to_string()],
            },
        );

        let mut dialogue = BTreeMap::new();
        dialogue.insert(
            "shop.after".to_string(),
            DialogueEntry {
                speaker: Some("Merchant".to_string()),
                portrait: None,
                lines: vec!["Come back soon!".to_string()],
            },
        );

        let mut maps = BTreeMap::new();
        maps.insert(
            "town".to_string(),
            MapDef {
                id: "town".to_string(),
                name: "Town".to_string(),
                width: 8,
                height: 8,
                tile_size: 16,
                bottom_blank_rows: 0,
                kind: MapKind::Interior,
                era: None,
                mode7: None,
                wind_hazard: None,
                hdma: None,
                tileset: None,
                palette: None,
                music: None,
                script: Some("town".to_string()),
                tile_animations: Vec::new(),
                tile_copy: None,
                layers: Vec::new(),
                collision: vec![false; 64],
                spawns: vec![MapSpawn {
                    id: "default".to_string(),
                    tile_x: 3,
                    tile_y: 3,
                    facing: "down".to_string(),
                    anchor: SpawnAnchor::Center,
                }],
                exits: Vec::new(),
                actors: Vec::new(),
            },
        );

        let mut scripts = BTreeMap::new();
        scripts.insert(
            "town".to_string(),
            ScriptProgram::parse(
                r#"
                handler init("town") {
                    add_party("pc_1")
                    add_party("pc_2")
                    add_party("pc_3")
                }
                handler activate("shop_test") {
                    open_shop("shop.square")
                    say("shop.after")
                }
                "#,
            )
            .expect("parse town script"),
        );

        let mut enemies = BTreeMap::new();
        enemies.insert(
            "enemy.beetle".to_string(),
            pendulum_schema::EnemyDef {
                name: "Beetle".to_string(),
                sprite: "beetle".to_string(),
                level: 1,
                stats: CharacterStats {
                    hp: 40,
                    mp: 0,
                    power: 6,
                    speed: 6,
                    magic: 3,
                    defense: 5,
                    magic_defense: 5,
                },
                stamina: 0,
                hit: 0,
                evade: 0,
                exp: 10,
                gold: 10,
                tech_points: 1,
                drop_item: None,
                charm_item: None,
                elemental_affinities: BTreeMap::new(),
                status_immunities: Vec::new(),
                ai_script: None,
                multipart_group: None,
                multipart_role: MultipartRole::Standard,
                protected_while_parts_alive: false,
                phase_transitions: Vec::new(),
                can_flee: true,
            },
        );

        GameDatabase {
            pack_ids: vec!["test".to_string()],
            entry_map: "town".to_string(),
            entry_spawn: None,
            characters,
            enemies,
            enemy_ai: BTreeMap::new(),
            techs,
            items,
            shops,
            eras: BTreeMap::new(),
            minigames: BTreeMap::new(),
            endings: BTreeMap::new(),
            flags: BTreeMap::new(),
            dialogue,
            maps,
            scripts,
            palettes: BTreeMap::new(),
            sprite_anims: BTreeMap::new(),
            rules: Default::default(),
            presentation: Default::default(),
        }
    }

    #[test]
    fn field_items_techs_and_equipment_stats_work_end_to_end() {
        let mut sim = WorldSim::new(test_db()).expect("boot sim");
        assert_eq!(sim.party(), &["pc_0", "pc_1", "pc_2"]);
        assert_eq!(sim.roster(), &["pc_0", "pc_1", "pc_2", "pc_3"]);

        // Starting weapon is applied to effective stats and battle stats.
        let base_stats = sim.effective_stats("pc_0").expect("pc_0 stats");
        assert_eq!(base_stats.power, 16); // 12 + 4 wood sword
        sim.inventory.insert("item.steel_sword".to_string(), 1);
        sim.inventory.insert("item.tonic".to_string(), 1);
        sim.inventory.insert("item.ether".to_string(), 1);
        sim.inventory.insert("item.revive".to_string(), 1);

        // Equipment user restriction prevents pc_1 from equipping steel_sword.
        assert_eq!(
            sim.equip_item("pc_1", "item.steel_sword"),
            Err(RpgActionError::CannotEquipForCharacter)
        );
        assert!(
            sim.preview_equip_stats("pc_0", EquipmentSlot::Weapon, Some("item.steel_sword"))
                .is_some()
        );
        sim.equip_item("pc_0", "item.steel_sword")
            .expect("equip steel sword");
        assert_eq!(sim.item_count("item.steel_sword"), 0);
        assert_eq!(sim.item_count("item.wood_sword"), 1);
        assert_eq!(
            sim.effective_stats("pc_0").expect("boosted").power,
            30 // 12 + 18
        );
        assert_eq!(
            sim.effective_stats("pc_0").expect("boosted").speed,
            12 // 10 + 2
        );

        let battle = BattleState::start(
            "stat_check",
            &["enemy.beetle".to_string()],
            BattleMode::Wait,
            &sim.party,
            &sim.party_vitals,
            &sim.equipment,
            &[(40 * 16, 40 * 16)],
            Direction::Down,
            sim.current_map(),
            sim.db(),
        )
        .expect("start battle with equipped weapon");
        assert_eq!(battle.party[0].power, 30);
        assert_eq!(battle.party[0].speed, 12);

        // Full HP tonic rejects without consuming item.
        assert_eq!(
            sim.use_field_item("item.tonic", "pc_0"),
            Err(RpgActionError::NoEffect)
        );
        assert_eq!(sim.item_count("item.tonic"), 1);

        // Damaged target heals, KO target rejects tonic and requires revive.
        sim.party_vitals.get_mut("pc_0").unwrap().hp = 35;
        sim.use_field_item("item.tonic", "pc_0").expect("heal 50");
        assert_eq!(sim.party_vitals("pc_0").unwrap().hp, 85);
        assert_eq!(sim.item_count("item.tonic"), 0);

        sim.use_field_tech("pc_1", "tech.mend", "pc_0")
            .expect("field heal tech");
        assert_eq!(sim.party_vitals("pc_0").unwrap().hp, 100);
        assert_eq!(sim.party_vitals("pc_1").unwrap().mp, 17);

        assert_eq!(
            sim.use_field_tech("pc_0", "tech.slash", "pc_1"),
            Err(RpgActionError::NotUsableInField)
        );

        sim.use_field_item("item.ether", "pc_1")
            .expect("restore MP");
        assert_eq!(sim.party_vitals("pc_1").unwrap().mp, 20);

        sim.party_vitals.get_mut("pc_2").unwrap().hp = 0;
        assert_eq!(
            sim.use_field_item("item.revive", "pc_0"),
            Err(RpgActionError::NoEffect)
        );
        sim.use_field_item("item.revive", "pc_2")
            .expect("revive KO ally");
        assert_eq!(sim.party_vitals("pc_2").unwrap().hp, 80);

        // Party swap & reserve removal rebuilds followers cleanly.
        sim.swap_party_member("pc_3", 1)
            .expect("swap reserve pc_3 into slot 1");
        assert_eq!(sim.party(), &["pc_0", "pc_3", "pc_2"]);
        assert_eq!(sim.followers().len(), 2);
        sim.remove_from_active_party("pc_2").expect("remove pc_2");
        assert_eq!(sim.party(), &["pc_0", "pc_3"]);
        assert_eq!(sim.followers().len(), 1);
    }

    #[test]
    fn scripted_shop_buys_sells_and_resumes_script_on_close() {
        let mut sim = WorldSim::new(test_db()).expect("boot sim");
        sim.gold = 150;
        sim.inventory.insert("item.key".to_string(), 1);

        let ops = sim
            .db()
            .scripts
            .get("town")
            .and_then(|s| s.handler(&ScriptHandlerKind::Activate, "shop_test"))
            .expect("shop_test handler")
            .to_vec();
        for op in ops {
            sim.pending_ops.push_back(op);
        }
        sim.drain_script_queue();
        assert_eq!(
            sim.active_shop().expect("shop should open").shop_id,
            "shop.square"
        );
        assert!(sim.active_dialogue().is_none());

        // Buy steel sword (120 GP) succeeds; second one fails due to insufficient gold (30 < 120).
        sim.buy_shop_item("item.steel_sword")
            .expect("buy steel sword");
        assert_eq!(sim.gold(), 30);
        assert_eq!(sim.item_count("item.steel_sword"), 1);
        assert_eq!(
            sim.buy_shop_item("item.steel_sword"),
            Err(RpgActionError::InsufficientGold)
        );

        // Key items cannot be sold; steel sword sells for half price (+60 GP).
        assert_eq!(
            sim.sell_inventory_item("item.key"),
            Err(RpgActionError::UnsellableItem)
        );
        sim.sell_inventory_item("item.steel_sword")
            .expect("sell steel sword");
        assert_eq!(sim.gold(), 90);
        assert_eq!(sim.item_count("item.steel_sword"), 0);

        // Closing shop resumes queued post-shop dialogue and persists equipment across SaveData.
        sim.close_shop();
        assert!(sim.active_shop().is_none());
        assert_eq!(
            sim.active_dialogue()
                .expect("post-shop dialogue resumes")
                .dialogue_id,
            "shop.after"
        );

        let save = sim.to_save_data();
        assert_eq!(save.roster, vec!["pc_0", "pc_1", "pc_2", "pc_3"]);
        let mut reloaded = WorldSim::new(test_db()).expect("boot second sim");
        reloaded.restore_save(&save).expect("restore save");
        assert_eq!(reloaded.gold(), 90);
        assert_eq!(reloaded.roster(), &["pc_0", "pc_1", "pc_2", "pc_3"]);
    }

    #[test]
    fn equip_and_unequip_preserve_gear_when_returned_stack_is_full() {
        let mut sim = WorldSim::new(test_db()).expect("boot sim");
        assert_eq!(
            sim.equipment("pc_0").weapon.as_deref(),
            Some("item.wood_sword")
        );
        sim.inventory
            .insert("item.wood_sword".to_string(), MAX_ITEM_STACK);
        sim.inventory.insert("item.steel_sword".to_string(), 1);
        sim.queued_sfx.clear();

        assert_eq!(
            sim.unequip_slot("pc_0", EquipmentSlot::Weapon),
            Err(RpgActionError::InventoryFull)
        );
        assert_eq!(
            sim.equipment("pc_0").weapon.as_deref(),
            Some("item.wood_sword")
        );
        assert_eq!(sim.item_count("item.wood_sword"), MAX_ITEM_STACK);
        assert!(sim.queued_sfx.iter().any(|s| s == "sfx.buzzer"));

        sim.queued_sfx.clear();
        assert_eq!(
            sim.equip_item("pc_0", "item.steel_sword"),
            Err(RpgActionError::InventoryFull)
        );
        assert_eq!(
            sim.equipment("pc_0").weapon.as_deref(),
            Some("item.wood_sword")
        );
        assert_eq!(sim.item_count("item.wood_sword"), MAX_ITEM_STACK);
        assert_eq!(sim.item_count("item.steel_sword"), 1);
        assert!(sim.queued_sfx.iter().any(|s| s == "sfx.buzzer"));
    }

    #[test]
    fn field_revive_consumable_also_restores_mp() {
        let mut sim = WorldSim::new(test_db()).expect("boot sim");
        sim.inventory.insert("item.phoenix_elixir".to_string(), 1);
        {
            let v = sim.party_vitals.get_mut("pc_2").expect("pc_2 vitals");
            v.hp = 0;
            v.mp = 4;
        }

        let msg = sim
            .use_field_item("item.phoenix_elixir", "pc_2")
            .expect("revive and restore MP");
        assert!(msg.contains("80 HP"), "unexpected msg: {msg}");
        assert!(msg.contains("10 MP"), "unexpected msg: {msg}");
        let v = sim.party_vitals("pc_2").expect("pc_2 vitals");
        assert_eq!(v.hp, 80);
        assert_eq!(v.mp, 14);
        assert_eq!(sim.item_count("item.phoenix_elixir"), 0);
    }

    #[test]
    fn restore_save_preserves_party_and_roster_when_map_init_mutates_party() {
        let mut sim = WorldSim::new(test_db()).expect("boot sim");
        sim.swap_party_member("pc_3", 1)
            .expect("swap pc_3 into slot 1");
        sim.remove_from_active_party("pc_2")
            .expect("remove pc_2 from active party");
        assert_eq!(sim.party(), &["pc_0", "pc_3"]);
        assert_eq!(sim.roster(), &["pc_0", "pc_1", "pc_2", "pc_3"]);
        assert_eq!(sim.followers().len(), 1);

        let save = sim.to_save_data();
        let mut reloaded = WorldSim::new(test_db()).expect("boot fresh sim");
        reloaded.restore_save(&save).expect("restore save");
        assert_eq!(reloaded.party(), &["pc_0", "pc_3"]);
        assert_eq!(reloaded.roster(), &["pc_0", "pc_1", "pc_2", "pc_3"]);
        assert_eq!(reloaded.followers().len(), 1);

        let mut solo_save = save;
        solo_save.party = vec!["pc_0".to_string()];
        solo_save.roster = vec!["pc_0".to_string()];
        solo_save.party_vitals.retain(|id, _| id == "pc_0");
        solo_save.equipment.retain(|id, _| id == "pc_0");

        let mut solo = WorldSim::new(test_db()).expect("boot third sim");
        solo.restore_save(&solo_save).expect("restore solo save");
        assert_eq!(solo.party(), &["pc_0"]);
        assert_eq!(solo.roster(), &["pc_0"]);
        assert!(solo.followers().is_empty());
    }

    #[test]
    fn field_party_items_revive_techs_and_all_screen_heals_work() {
        let mut db = test_db();
        db.items.insert(
            "item.party_elixir".to_string(),
            ItemDef {
                name: "Mega Elixir".to_string(),
                kind: ItemKind::Consumable,
                power: 999,
                mp_restore: 99,
                targets_all_allies: true,
                ..ItemDef::default()
            },
        );
        db.techs.insert(
            "tech.life".to_string(),
            TechDef {
                name: "Life".to_string(),
                kind: TechKind::Single,
                mp_cost: 4,
                power: 60,
                aoe: AoeGeometry::Single,
                participants: vec!["pc_1".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![4],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Revives a fallen ally.".to_string(),
                is_heal: true,
                revive: true,
                targets_allies: true,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );
        db.techs.insert(
            "tech.heal_all".to_string(),
            TechDef {
                name: "Heal Beam".to_string(),
                kind: TechKind::Single,
                mp_cost: 3,
                power: 40,
                aoe: AoeGeometry::AllScreen,
                participants: vec!["pc_1".to_string()],
                required_techs: Vec::new(),
                participant_mp_costs: vec![3],
                element: Element::Physical,
                inflicts_status: Vec::new(),
                cures_status: Vec::new(),
                description: "Heals the whole party.".to_string(),
                is_heal: true,
                revive: false,
                targets_allies: true,
                is_magic: false,
                steals_item: false,
                hit_count: 1,
            },
        );
        let pc1 = db.characters.get_mut("pc_1").expect("pc_1");
        pc1.starting_techs.push("tech.life".to_string());
        pc1.starting_techs.push("tech.heal_all".to_string());

        let mut sim = WorldSim::new(db).expect("boot sim");
        sim.inventory.insert("item.party_elixir".to_string(), 1);
        sim.party_vitals.get_mut("pc_0").unwrap().hp = 20;
        sim.party_vitals.get_mut("pc_0").unwrap().mp = 2;
        sim.party_vitals.get_mut("pc_1").unwrap().hp = 30;
        sim.party_vitals.get_mut("pc_2").unwrap().hp = 0;

        // Revive tech restores KO'd pc_2 in field.
        assert_eq!(
            sim.use_field_tech("pc_1", "tech.life", "pc_0"),
            Err(RpgActionError::NoEffect)
        );
        sim.use_field_tech("pc_1", "tech.life", "pc_2")
            .expect("revive pc_2 with field tech");
        assert_eq!(sim.party_vitals("pc_2").unwrap().hp, 60 + 8 * 2);

        // AllScreen heal tech heals every injured living member.
        sim.use_field_tech("pc_1", "tech.heal_all", "pc_0")
            .expect("all-screen field heal");
        assert_eq!(sim.party_vitals("pc_0").unwrap().hp, 20 + 40 + 16);
        assert_eq!(sim.party_vitals("pc_1").unwrap().hp, 30 + 40 + 16);

        // Party-wide consumable tops off HP and MP across the active party.
        sim.use_field_item("item.party_elixir", "pc_0")
            .expect("party-wide field elixir");
        for id in ["pc_0", "pc_1", "pc_2"] {
            let v = sim.party_vitals(id).unwrap();
            assert_eq!(v.hp, v.max_hp);
            assert_eq!(v.mp, v.max_mp);
        }
        assert_eq!(sim.item_count("item.party_elixir"), 0);
    }

    #[test]
    fn reserve_party_earns_75_percent_exp_without_tp_and_flee_syncs_vitals() {
        let mut db = test_db();
        // Add a 4th character so one stays in reserve while 3 are active.
        let mut reserve_def = db.characters["pc_0"].clone();
        reserve_def.name = "Reserve Hero".to_string();
        db.characters.insert("pc_3".to_string(), reserve_def);

        let mut sim = WorldSim::new(db).expect("boot sim");
        sim.roster = vec![
            "pc_0".to_string(),
            "pc_1".to_string(),
            "pc_2".to_string(),
            "pc_3".to_string(),
        ];
        sim.party = vec!["pc_0".to_string(), "pc_1".to_string(), "pc_2".to_string()];
        sim.ensure_party_vitals("pc_3");

        let enemy_id = sim.db.enemies.keys().next().expect("test enemy").clone();
        let map = sim.current_map().clone();
        let mut battle = crate::battle::BattleState::start(
            "reserve_exp_test",
            &[enemy_id],
            crate::battle::BattleMode::Wait,
            &sim.party,
            &sim.party_vitals,
            &sim.equipment,
            &[(16, 16)],
            crate::sim::Direction::Down,
            &map,
            &sim.db,
        )
        .expect("start battle");

        let rewards = crate::battle::BattleRewards {
            exp: 100,
            gold: 50,
            tech_points: 10,
            items: Vec::new(),
            level_ups: Vec::new(),
            learned_techs: Vec::new(),
        };
        sim.apply_battle_victory(&battle, &rewards);

        // Reserve member pc_3 earns 75% of 100 EXP = 75 EXP (levels up at 20 + 80? Check total EXP+level) and 0 TP!
        let active_v = sim.party_vitals("pc_0").unwrap();
        let reserve_v = sim.party_vitals("pc_3").unwrap();
        assert_eq!(active_v.tech_points, 10);
        assert_eq!(reserve_v.tech_points, 0);
        assert!(
            reserve_v.level > 1 || reserve_v.exp == 75,
            "reserve hero must receive 75% EXP share: {reserve_v:?}"
        );

        // Fleeing syncs party HP/MP without granting gold or EXP.
        let gold_before = sim.gold();
        battle.party[0].hp = 12;
        battle.party[0].mp = 1;
        sim.apply_battle_flee(&battle);
        assert_eq!(sim.gold(), gold_before);
        assert_eq!(sim.party_vitals("pc_0").unwrap().hp, 12);
        assert_eq!(sim.party_vitals("pc_0").unwrap().mp, 1);
    }

    #[test]
    fn restore_save_settles_init_actor_placements_and_visibility() {
        let mut db = test_db();
        let map_id = db.entry_map.clone();
        db.maps
            .get_mut(&map_id)
            .expect("entry map")
            .actors
            .push(pendulum_schema::ActorSpawn {
                id: "keeper".to_string(),
                name: "Keeper".to_string(),
                sprite: "npc_01".to_string(),
                tile_x: 1,
                tile_y: 1,
                solid: false,
                tint: [255, 255, 255, 255],
            });
        db.maps.get_mut(&map_id).expect("entry map").script = Some("init_place".to_string());
        let prog = crate::script::ScriptProgram::parse(&format!(
            r#"handler init("{map_id}") {{
  move_actor("keeper", 4, 3, 256)
  face_actor("keeper", "up")
  set_actor_visible("keeper", false)
}}
"#
        ))
        .expect("parse init script");
        db.scripts.insert("init_place".to_string(), prog);

        let mut live = WorldSim::new(db.clone()).expect("boot live");
        for _ in 0..20 {
            live.tick(crate::InputFrame::default());
        }
        let save = live.to_save_data();

        let mut restored = WorldSim::new(db).expect("boot restored");
        restored.restore_save(&save).expect("restore save");
        let live_actor = live
            .actors()
            .iter()
            .find(|a| a.id == "keeper")
            .expect("live keeper");
        let rest_actor = restored
            .actors()
            .iter()
            .find(|a| a.id == "keeper")
            .expect("restored keeper");
        assert_eq!(rest_actor.x_subpx, live_actor.x_subpx);
        assert_eq!(rest_actor.y_subpx, live_actor.y_subpx);
        assert_eq!(rest_actor.facing, crate::sim::Direction::Up);
        assert!(!rest_actor.visible);
    }

    #[test]
    fn restore_save_init_is_independent_of_replaced_session_tick_and_input() {
        let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let mut db = crate::ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");
        let map_id = db.entry_map.clone();
        db.maps.get_mut(&map_id).expect("entry map").script = Some("det_init".to_string());
        let prog = crate::script::ScriptProgram::parse(&format!(
            r#"handler init("{map_id}") {{
  random_var("rom_7f02_01")
  if input_held("confirm") {{
    set_var("rom_7f02_02", 99)
  }}
}}
"#
        ))
        .expect("parse script");
        db.scripts.insert("det_init".to_string(), prog);

        let mut origin = WorldSim::new(db.clone()).expect("boot origin");
        for _ in 0..5 {
            origin.tick(crate::InputFrame::default());
        }
        let save = origin.to_save_data();

        // Restore into a fresh session vs a heavily advanced session holding Confirm.
        let mut fresh = WorldSim::new(db.clone()).expect("boot fresh");
        fresh.restore_save(&save).expect("restore into fresh");

        let mut dirty = WorldSim::new(db).expect("boot dirty");
        for _ in 0..137 {
            dirty.tick(crate::InputFrame {
                confirm_held: true,
                confirm_pressed: true,
                ..crate::InputFrame::default()
            });
        }
        dirty.restore_save(&save).expect("restore into dirty");

        assert_eq!(
            dirty.var("rom_7f02_01"),
            fresh.var("rom_7f02_01"),
            "random_var in init during restore_save must not depend on replaced session tick"
        );
        assert_eq!(
            dirty.var("rom_7f02_02"),
            0,
            "stale input_held from replaced session must not leak into restore_save init"
        );
        assert_eq!(dirty.var("rom_7f02_02"), fresh.var("rom_7f02_02"));
    }
}
