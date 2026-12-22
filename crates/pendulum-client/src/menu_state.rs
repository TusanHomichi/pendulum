use std::path::PathBuf;

use bevy::prelude::Resource;
use pendulum_core::{
    ContentStack, EquipmentSlot, RpgActionError, SAVE_SLOT_COUNT, SaveStore, WorldSim,
};
use pendulum_schema::ItemKind;

/// Top-level tabs in the in-game JRPG field menu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MenuTab {
    #[default]
    Items,
    Equip,
    Techs,
    Party,
    Status,
    SaveLoad,
}

impl MenuTab {
    pub const ALL: [Self; 6] = [
        Self::Items,
        Self::Equip,
        Self::Techs,
        Self::Party,
        Self::Status,
        Self::SaveLoad,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Items => "Items",
            Self::Equip => "Equip",
            Self::Techs => "Techs",
            Self::Party => "Party",
            Self::Status => "Status",
            Self::SaveLoad => "Save",
        }
    }

    pub const fn step(self, delta: isize) -> Self {
        let idx = match self {
            Self::Items => 0,
            Self::Equip => 1,
            Self::Techs => 2,
            Self::Party => 3,
            Self::Status => 4,
            Self::SaveLoad => 5,
        };
        let len = Self::ALL.len() as isize;
        let next = (idx + delta).rem_euclid(len) as usize;
        Self::ALL[next]
    }
}

/// Interactive focus inside [`FieldMenuState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuFocus {
    ItemsBrowse {
        item_idx: usize,
    },
    ItemTarget {
        item_id: String,
        target_idx: usize,
    },
    EquipPickHero {
        hero_idx: usize,
    },
    EquipPickSlot {
        hero_idx: usize,
        slot_idx: usize,
    },
    EquipPickItem {
        hero_idx: usize,
        slot: EquipmentSlot,
        item_idx: usize,
    },
    TechPickHero {
        hero_idx: usize,
    },
    TechPickSkill {
        hero_idx: usize,
        tech_idx: usize,
    },
    TechPickTarget {
        caster_idx: usize,
        tech_id: String,
        target_idx: usize,
    },
    PartyPickSlot {
        slot_idx: usize,
    },
    PartyPickMember {
        active_slot: usize,
        choice_idx: usize,
    },
    StatusView {
        hero_idx: usize,
    },
    SavePickSlot {
        slot_idx: usize,
    },
    SavePickAction {
        slot_idx: usize,
        action_idx: usize,
    },
}

impl Default for MenuFocus {
    fn default() -> Self {
        Self::ItemsBrowse { item_idx: 0 }
    }
}

/// Pure-state Bevy resource driving the tabbed JRPG party/inventory/equip/save menu.
#[derive(Resource, Debug, Clone)]
pub struct FieldMenuState {
    pub open: bool,
    pub script_special_screen: bool,
    pub tab: MenuTab,
    pub focus: MenuFocus,
    pub feedback: String,
    /// The saves folder; a pack set saves in it or in its own profile below it.
    saves_root: PathBuf,
    pub save_store: SaveStore,
    escape_locked: bool,
    world_input_locked: bool,
}

impl FieldMenuState {
    /// A menu saving directly in `saves_root` until [`Self::follow_packs`].
    pub fn new(saves_root: impl Into<PathBuf>) -> Self {
        let saves_root = saves_root.into();
        Self {
            open: false,
            script_special_screen: false,
            tab: MenuTab::Items,
            focus: MenuFocus::ItemsBrowse { item_idx: 0 },
            feedback: "Browse party items, equipment, techs, formation, and save slots."
                .to_string(),
            save_store: SaveStore::new(&saves_root),
            saves_root,
            escape_locked: false,
            world_input_locked: false,
        }
    }

    /// Points the save slots at the folder the mounted packs save in: the
    /// saves root for the base game (alone or with art-only mods), else the
    /// profile the kit names for the packs that change the game.
    pub fn follow_packs(&mut self, stack: &ContentStack) {
        self.save_store = SaveStore::new(stack.save_dir(&self.saves_root));
    }

    pub fn open_default(&mut self) {
        self.open = true;
        self.script_special_screen = false;
        self.tab = MenuTab::Items;
        self.focus = MenuFocus::ItemsBrowse { item_idx: 0 };
        self.feedback =
            "Use [Left/Right] to switch tabs, Confirm to select, or Close to return.".to_string();
    }

    pub fn open_special_tab(&mut self, tab: MenuTab, feedback: &str) {
        self.open = true;
        self.script_special_screen = true;
        self.reset_focus_for_tab(tab);
        self.feedback = feedback.to_string();
    }

    pub fn close(&mut self, from_escape: bool) {
        self.open = false;
        self.script_special_screen = false;
        self.reset_focus_for_tab(self.tab);
        if from_escape {
            self.escape_locked = true;
        }
    }

    pub fn mark_escape_locked(&mut self) {
        self.escape_locked = true;
    }

    pub fn consume_escape_lock(&mut self) -> bool {
        std::mem::take(&mut self.escape_locked)
    }

    pub fn mark_world_input_locked(&mut self) {
        self.world_input_locked = true;
    }

    pub fn consume_world_input_lock(&mut self) -> bool {
        std::mem::take(&mut self.world_input_locked)
    }

    pub fn reset_focus_for_tab(&mut self, tab: MenuTab) {
        self.tab = tab;
        self.focus = match tab {
            MenuTab::Items => MenuFocus::ItemsBrowse { item_idx: 0 },
            MenuTab::Equip => MenuFocus::EquipPickHero { hero_idx: 0 },
            MenuTab::Techs => MenuFocus::TechPickHero { hero_idx: 0 },
            MenuTab::Party => MenuFocus::PartyPickSlot { slot_idx: 0 },
            MenuTab::Status => MenuFocus::StatusView { hero_idx: 0 },
            MenuTab::SaveLoad => MenuFocus::SavePickSlot { slot_idx: 0 },
        };
    }

    pub fn at_tab_root(&self) -> bool {
        matches!(
            self.focus,
            MenuFocus::ItemsBrowse { .. }
                | MenuFocus::EquipPickHero { .. }
                | MenuFocus::TechPickHero { .. }
                | MenuFocus::PartyPickSlot { .. }
                | MenuFocus::StatusView { .. }
                | MenuFocus::SavePickSlot { .. }
        )
    }

    pub fn switch_tab(&mut self, delta: isize) {
        let next = self.tab.step(delta);
        self.reset_focus_for_tab(next);
        self.feedback.clear();
    }

    pub fn move_vertical(&mut self, delta: isize, sim: &WorldSim) {
        match &mut self.focus {
            MenuFocus::ItemsBrowse { item_idx } => {
                let len = sim.inventory().len();
                *item_idx = step_wrapped(*item_idx, delta, len);
            }
            MenuFocus::ItemTarget { target_idx, .. } => {
                *target_idx = step_wrapped(*target_idx, delta, sim.roster().len());
            }
            MenuFocus::EquipPickHero { hero_idx } => {
                *hero_idx = step_wrapped(*hero_idx, delta, sim.roster().len());
            }
            MenuFocus::EquipPickSlot { slot_idx, .. } => {
                *slot_idx = step_wrapped(*slot_idx, delta, EquipmentSlot::ALL.len());
            }
            MenuFocus::EquipPickItem {
                hero_idx,
                slot,
                item_idx,
            } => {
                let candidates_len = equip_choices_len(sim, *hero_idx, *slot);
                *item_idx = step_wrapped(*item_idx, delta, candidates_len);
            }
            MenuFocus::TechPickHero { hero_idx } => {
                *hero_idx = step_wrapped(*hero_idx, delta, sim.roster().len());
            }
            MenuFocus::TechPickSkill { hero_idx, tech_idx } => {
                let len = sim
                    .roster()
                    .get(*hero_idx)
                    .map_or(0, |id| sim.character_techs(id).len());
                *tech_idx = step_wrapped(*tech_idx, delta, len);
            }
            MenuFocus::TechPickTarget { target_idx, .. } => {
                *target_idx = step_wrapped(*target_idx, delta, sim.roster().len());
            }
            MenuFocus::PartyPickSlot { slot_idx } => {
                *slot_idx = step_wrapped(*slot_idx, delta, 3);
            }
            MenuFocus::PartyPickMember {
                active_slot,
                choice_idx,
            } => {
                let len = party_choices(sim, *active_slot).len();
                *choice_idx = step_wrapped(*choice_idx, delta, len);
            }
            MenuFocus::StatusView { hero_idx } => {
                *hero_idx = step_wrapped(*hero_idx, delta, sim.roster().len());
            }
            MenuFocus::SavePickSlot { slot_idx } => {
                *slot_idx = step_wrapped(*slot_idx, delta, usize::from(SAVE_SLOT_COUNT));
            }
            MenuFocus::SavePickAction {
                slot_idx,
                action_idx,
            } => {
                let count = Self::slot_action_count(&self.save_store, *slot_idx, sim);
                *action_idx = step_wrapped(*action_idx, delta, count);
            }
        }
    }

    pub fn move_horizontal(&mut self, delta: isize, sim: &WorldSim) {
        if let MenuFocus::SavePickAction {
            slot_idx,
            action_idx,
        } = &mut self.focus
        {
            let count = Self::slot_action_count(&self.save_store, *slot_idx, sim);
            *action_idx = step_wrapped(*action_idx, delta, count);
        } else if self.at_tab_root() {
            self.switch_tab(delta);
        }
    }

    pub(crate) fn save_slot_action_count(&self, slot_idx: usize, sim: &WorldSim) -> usize {
        Self::slot_action_count(&self.save_store, slot_idx, sim)
    }

    fn slot_action_count(save_store: &SaveStore, slot_idx: usize, sim: &WorldSim) -> usize {
        let slots = save_store.list_slots(sim.db());
        if slots
            .get(clamp_idx(slot_idx, slots.len()))
            .is_some_and(|s| s.occupied && s.compatible && s.clear_count > 0)
        {
            3
        } else {
            2
        }
    }

    /// Handles Cancel/Back inside the field menu; returns `true` if the menu stayed open.
    pub fn cancel(&mut self) -> bool {
        match self.focus.clone() {
            MenuFocus::ItemTarget { .. } => {
                self.focus = MenuFocus::ItemsBrowse { item_idx: 0 };
                true
            }
            MenuFocus::EquipPickSlot { hero_idx, .. } => {
                self.focus = MenuFocus::EquipPickHero { hero_idx };
                true
            }
            MenuFocus::EquipPickItem { hero_idx, slot, .. } => {
                let slot_idx = EquipmentSlot::ALL
                    .iter()
                    .position(|s| *s == slot)
                    .unwrap_or(0);
                self.focus = MenuFocus::EquipPickSlot { hero_idx, slot_idx };
                true
            }
            MenuFocus::TechPickSkill { hero_idx, .. } => {
                self.focus = MenuFocus::TechPickHero { hero_idx };
                true
            }
            MenuFocus::TechPickTarget { caster_idx, .. } => {
                self.focus = MenuFocus::TechPickSkill {
                    hero_idx: caster_idx,
                    tech_idx: 0,
                };
                true
            }
            MenuFocus::PartyPickMember { active_slot, .. } => {
                self.focus = MenuFocus::PartyPickSlot {
                    slot_idx: active_slot,
                };
                true
            }
            MenuFocus::SavePickAction { slot_idx, .. } => {
                self.focus = MenuFocus::SavePickSlot { slot_idx };
                true
            }
            _ => {
                self.close(false);
                false
            }
        }
    }

    /// Handles Confirm inside the field menu; returns `Ok(true)` if a save load replaced map state.
    pub fn confirm(&mut self, sim: &mut WorldSim) -> bool {
        let mut map_reloaded = false;
        match self.focus.clone() {
            MenuFocus::ItemsBrowse { item_idx } => {
                let items: Vec<String> = sim.inventory().keys().cloned().collect();
                let Some(item_id) = items.get(clamp_idx(item_idx, items.len())).cloned() else {
                    self.feedback = "Inventory is empty.".to_string();
                    return false;
                };
                let kind = sim.db().items.get(&item_id).map(|d| d.kind);
                if kind == Some(ItemKind::Consumable) {
                    self.focus = MenuFocus::ItemTarget {
                        item_id,
                        target_idx: 0,
                    };
                    self.feedback = "Choose an ally to receive this item.".to_string();
                } else {
                    self.feedback = "Key items and gear cannot be used from Items.".to_string();
                }
            }
            MenuFocus::ItemTarget {
                item_id,
                target_idx,
            } => {
                let Some(char_id) = sim
                    .roster()
                    .get(clamp_idx(target_idx, sim.roster().len()))
                    .cloned()
                else {
                    return false;
                };
                match sim.use_field_item(&item_id, &char_id) {
                    Ok(msg) => {
                        self.feedback = msg;
                        if sim.item_count(&item_id) == 0 {
                            self.focus = MenuFocus::ItemsBrowse { item_idx: 0 };
                        }
                    }
                    Err(err) => {
                        self.feedback = format_action_err(&err);
                    }
                }
            }
            MenuFocus::EquipPickHero { hero_idx } => {
                if sim.roster().is_empty() {
                    return false;
                }
                let clamped = clamp_idx(hero_idx, sim.roster().len());
                self.focus = MenuFocus::EquipPickSlot {
                    hero_idx: clamped,
                    slot_idx: 0,
                };
                self.feedback = "Choose an equipment slot to modify.".to_string();
            }
            MenuFocus::EquipPickSlot { hero_idx, slot_idx } => {
                let slot = EquipmentSlot::ALL[clamp_idx(slot_idx, EquipmentSlot::ALL.len())];
                self.focus = MenuFocus::EquipPickItem {
                    hero_idx,
                    slot,
                    item_idx: 0,
                };
                self.feedback = format!("Select {} gear or [Unequip].", slot.label());
            }
            MenuFocus::EquipPickItem {
                hero_idx,
                slot,
                item_idx,
            } => {
                let Some(char_id) = sim
                    .roster()
                    .get(clamp_idx(hero_idx, sim.roster().len()))
                    .cloned()
                else {
                    return false;
                };
                let slot_idx = EquipmentSlot::ALL
                    .iter()
                    .position(|s| *s == slot)
                    .unwrap_or(0);
                let choices = sim.equippable_inventory_for(&char_id, slot);
                let clamped = clamp_idx(item_idx, choices.len() + 1);
                let res = if clamped == 0 {
                    sim.unequip_slot(&char_id, slot)
                } else {
                    sim.equip_item(&char_id, &choices[clamped - 1].0)
                };
                match res {
                    Ok(msg) => {
                        self.feedback = msg;
                        self.focus = MenuFocus::EquipPickSlot { hero_idx, slot_idx };
                    }
                    Err(err) => {
                        self.feedback = format_action_err(&err);
                    }
                }
            }
            MenuFocus::TechPickHero { hero_idx } => {
                if sim.roster().is_empty() {
                    return false;
                }
                let clamped = clamp_idx(hero_idx, sim.roster().len());
                self.focus = MenuFocus::TechPickSkill {
                    hero_idx: clamped,
                    tech_idx: 0,
                };
                self.feedback = "Select a technique to inspect or cast.".to_string();
            }
            MenuFocus::TechPickSkill { hero_idx, tech_idx } => {
                let Some(caster_id) = sim.roster().get(clamp_idx(hero_idx, sim.roster().len()))
                else {
                    return false;
                };
                let techs = sim.character_techs(caster_id);
                let Some(tech_id) = techs.get(clamp_idx(tech_idx, techs.len())).cloned() else {
                    self.feedback = "No techniques learned yet.".to_string();
                    return false;
                };
                if sim
                    .db()
                    .techs
                    .get(&tech_id)
                    .is_some_and(|t| t.is_heal || t.revive)
                {
                    self.focus = MenuFocus::TechPickTarget {
                        caster_idx: hero_idx,
                        tech_id,
                        target_idx: 0,
                    };
                    self.feedback = "Select an ally to heal or revive.".to_string();
                } else {
                    self.feedback = "Offensive techs can only be cast in battle.".to_string();
                }
            }
            MenuFocus::TechPickTarget {
                caster_idx,
                tech_id,
                target_idx,
            } => {
                let Some(caster_id) = sim
                    .roster()
                    .get(clamp_idx(caster_idx, sim.roster().len()))
                    .cloned()
                else {
                    return false;
                };
                let Some(target_id) = sim
                    .roster()
                    .get(clamp_idx(target_idx, sim.roster().len()))
                    .cloned()
                else {
                    return false;
                };
                match sim.use_field_tech(&caster_id, &tech_id, &target_id) {
                    Ok(msg) => self.feedback = msg,
                    Err(err) => self.feedback = format_action_err(&err),
                }
            }
            MenuFocus::PartyPickSlot { slot_idx } => {
                let active_slot = slot_idx.min(2);
                self.focus = MenuFocus::PartyPickMember {
                    active_slot,
                    choice_idx: 0,
                };
                self.feedback = format!("Assign hero to Active Slot {}.", active_slot + 1);
            }
            MenuFocus::PartyPickMember {
                active_slot,
                choice_idx,
            } => {
                let choices = party_choices(sim, active_slot);
                let Some(choice) = choices.get(clamp_idx(choice_idx, choices.len())).cloned()
                else {
                    return false;
                };
                let res = match choice {
                    PartyChoice::AssignHero(char_id) => {
                        sim.swap_party_member(&char_id, active_slot)
                    }
                    PartyChoice::RemoveSlot(char_id) => sim.remove_from_active_party(&char_id),
                };
                match res {
                    Ok(msg) => {
                        self.feedback = msg;
                        self.focus = MenuFocus::PartyPickSlot {
                            slot_idx: active_slot,
                        };
                    }
                    Err(err) => self.feedback = format_action_err(&err),
                }
            }
            MenuFocus::StatusView { .. } => {}
            MenuFocus::SavePickSlot { slot_idx } => {
                self.focus = MenuFocus::SavePickAction {
                    slot_idx: clamp_idx(slot_idx, usize::from(SAVE_SLOT_COUNT)),
                    action_idx: 0,
                };
                self.feedback = "Choose Save or Load for this slot.".to_string();
            }
            MenuFocus::SavePickAction {
                slot_idx,
                action_idx,
            } => {
                let slot = (slot_idx as u8).saturating_add(1).min(SAVE_SLOT_COUNT);
                let count = self.save_slot_action_count(slot_idx, sim);
                match action_idx % count {
                    0 => match self.save_store.save_slot(slot, sim) {
                        Ok(()) => {
                            self.feedback = format!("Saved progress to Slot {slot}.");
                            self.focus = MenuFocus::SavePickSlot { slot_idx };
                        }
                        Err(err) => {
                            self.feedback = format!("Save failed: {err}");
                        }
                    },
                    1 => match self.save_store.load_slot(slot, sim) {
                        Ok(()) => {
                            self.feedback = format!("Loaded Slot {slot}.");
                            self.close(false);
                            map_reloaded = true;
                        }
                        Err(err) => {
                            self.feedback = format!("Load failed: {err}");
                        }
                    },
                    _ => match self.save_store.load_slot_new_game_plus(slot, sim) {
                        Ok(()) => {
                            self.feedback = format!("Started New Game+ from Slot {slot}!");
                            self.close(false);
                            map_reloaded = true;
                        }
                        Err(err) => {
                            self.feedback = format!("New Game+ failed: {err}");
                        }
                    },
                }
            }
        }
        map_reloaded
    }
}

/// Shop category tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShopTab {
    #[default]
    Buy,
    Sell,
}

/// Pure-state Bevy resource driving the active merchant Buy/Sell overlay.
#[derive(Resource, Debug, Clone, Default)]
pub struct ShopUiState {
    pub active_shop_id: Option<String>,
    pub tab: ShopTab,
    pub selected: usize,
    pub feedback: String,
}

impl ShopUiState {
    pub fn sync_with_sim(&mut self, sim: &WorldSim) {
        let current_id = sim.active_shop().map(|s| s.shop_id.as_str());
        if self.active_shop_id.as_deref() != current_id {
            self.active_shop_id = current_id.map(str::to_string);
            self.tab = ShopTab::Buy;
            self.selected = 0;
            self.feedback = "Welcome! Browse items to buy or switch to Sell.".to_string();
        }
    }

    pub fn switch_tab(&mut self, tab: ShopTab) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = 0;
            self.feedback.clear();
        }
    }

    pub fn move_selection(&mut self, delta: isize, sim: &WorldSim) {
        let len = match self.tab {
            ShopTab::Buy => sim.active_shop().map_or(0, |s| s.items.len()),
            ShopTab::Sell => sim.inventory().len(),
        };
        self.selected = step_wrapped(self.selected, delta, len);
    }

    pub fn confirm(&mut self, sim: &mut WorldSim) {
        match self.tab {
            ShopTab::Buy => {
                let Some(items) = sim.active_shop().map(|s| s.items.clone()) else {
                    return;
                };
                let Some(item_id) = items.get(clamp_idx(self.selected, items.len())) else {
                    return;
                };
                match sim.buy_shop_item(item_id) {
                    Ok(msg) => self.feedback = msg,
                    Err(err) => self.feedback = format_action_err(&err),
                }
            }
            ShopTab::Sell => {
                let items: Vec<String> = sim.inventory().keys().cloned().collect();
                let Some(item_id) = items.get(clamp_idx(self.selected, items.len())).cloned()
                else {
                    self.feedback = "Nothing to sell.".to_string();
                    return;
                };
                match sim.sell_inventory_item(&item_id) {
                    Ok(msg) => {
                        self.feedback = msg;
                        let new_len = sim.inventory().len();
                        self.selected = clamp_idx(self.selected, new_len);
                    }
                    Err(err) => self.feedback = format_action_err(&err),
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PartyChoice {
    AssignHero(String),
    RemoveSlot(String),
}

pub(crate) fn party_choices(sim: &WorldSim, active_slot: usize) -> Vec<PartyChoice> {
    let mut choices: Vec<PartyChoice> = sim
        .roster()
        .iter()
        .cloned()
        .map(PartyChoice::AssignHero)
        .collect();
    if active_slot < sim.party().len() && sim.party().len() > 1 {
        choices.push(PartyChoice::RemoveSlot(sim.party()[active_slot].clone()));
    }
    choices
}

fn equip_choices_len(sim: &WorldSim, hero_idx: usize, slot: EquipmentSlot) -> usize {
    sim.roster()
        .get(clamp_idx(hero_idx, sim.roster().len()))
        .map_or(1, |id| sim.equippable_inventory_for(id, slot).len() + 1)
}

fn format_action_err(err: &RpgActionError) -> String {
    let s = err.to_string();
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str() + ".",
        None => String::from("Action failed."),
    }
}

pub(crate) fn clamp_idx(idx: usize, len: usize) -> usize {
    if len == 0 { 0 } else { idx.min(len - 1) }
}

fn step_wrapped(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let idx = (current.min(len - 1) as isize + delta).rem_euclid(len as isize);
    idx as usize
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::{ContentStack, WorldSim};

    use crate::menu_render::{render_field_menu, render_shop_overlay};

    use super::*;

    fn sandbox_sim_and_dir(label: &str) -> (WorldSim, PathBuf) {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let sim = WorldSim::new(db).expect("boot sandbox sim");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let save_dir = std::env::temp_dir().join(format!("pendulum-menu-{label}-{nanos}"));
        (sim, save_dir)
    }

    #[test]
    fn field_menu_drives_items_equip_techs_party_status_and_save_load() {
        let (mut sim, save_dir) = sandbox_sim_and_dir("full");
        let mut menu = FieldMenuState::new(&save_dir);
        menu.open_default();

        // Give consumables, replacement weapon, and recruit Mina + Kael into roster.
        let mut save = sim.to_save_data();
        save.gold = 300;
        save.inventory.insert("item.tonic".to_string(), 1);
        save.inventory.insert("item.clockwork_saber".to_string(), 1);
        save.party = vec![
            "hero.traveler".to_string(),
            "hero.tinkerer".to_string(),
            "hero.warden".to_string(),
        ];
        save.roster = save.party.clone();
        sim.restore_save(&save).unwrap();

        let defaults = pendulum_schema::InputBindings::default();
        // Items tab: BTreeMap orders "item.clockwork_saber" [0], "item.tonic" [1].
        let (_, body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(body.contains("Herbal Tonic"));
        menu.move_vertical(1, &sim); // move cursor to item.tonic
        assert!(!menu.confirm(&mut sim)); // -> ItemTarget for item.tonic
        assert!(!menu.confirm(&mut sim)); // full HP -> No effect feedback, keeps tonic
        assert_eq!(sim.item_count("item.tonic"), 1);

        let mut damaged = sim.to_save_data();
        damaged
            .party_vitals
            .get_mut("hero.traveler")
            .expect("rowan vitals")
            .hp = 40;
        sim.restore_save(&damaged).unwrap();
        assert!(!menu.confirm(&mut sim)); // heals Rowan +50 -> 90 HP, consumes tonic
        assert_eq!(sim.party_vitals("hero.traveler").unwrap().hp, 90);
        assert_eq!(sim.item_count("item.tonic"), 0);
        assert!(matches!(menu.focus, MenuFocus::ItemsBrowse { .. }));

        // Equip tab -> preview stat deltas and equip Clockwork Saber on Rowan.
        menu.switch_tab(1);
        assert_eq!(menu.tab, MenuTab::Equip);
        assert!(!menu.confirm(&mut sim)); // Hero 0 -> Slot 0 (Weapon)
        assert!(!menu.confirm(&mut sim)); // Slot 0 -> EquipPickItem
        let (_, equip_body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(equip_body.contains("Stat Preview:"));
        assert!(equip_body.contains("Clockwork Saber"));
        menu.move_vertical(1, &sim); // select Clockwork Saber over [Unequip]
        assert!(!menu.confirm(&mut sim)); // equip Clockwork Saber
        assert_eq!(
            sim.equipment("hero.traveler").weapon.as_deref(),
            Some("item.clockwork_saber")
        );

        // Techs tab -> switch to Kael (hero 2), select Mend Pulse, heal Rowan back to 96.
        menu.cancel();
        menu.switch_tab(1);
        assert_eq!(menu.tab, MenuTab::Techs);
        menu.move_vertical(2, &sim);
        assert!(!menu.confirm(&mut sim)); // -> TechPickSkill
        let (_, tech_body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(tech_body.contains("Mend Pulse"));
        assert!(!menu.confirm(&mut sim)); // is_heal=true -> TechPickTarget
        assert!(!menu.confirm(&mut sim)); // heals Rowan +6 -> 96/96 HP
        assert_eq!(sim.party_vitals("hero.traveler").unwrap().hp, 96);

        // Back out twice (Target -> Skill -> Hero root), then switch to Party tab.
        assert!(menu.cancel());
        assert!(menu.cancel());
        menu.switch_tab(1);
        assert_eq!(menu.tab, MenuTab::Party);
        assert!(!menu.confirm(&mut sim)); // slot 0 -> PartyPickMember
        menu.move_vertical(1, &sim); // hero.tinkerer
        assert!(!menu.confirm(&mut sim)); // swap Mina into slot 0
        assert_eq!(sim.party()[0], "hero.tinkerer");

        // Status tab -> renders stats & gear.
        menu.switch_tab(1);
        assert_eq!(menu.tab, MenuTab::Status);
        let (_, status_body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(status_body.contains("PWR:"));
        assert!(status_body.contains("Weapon:"));

        // SaveLoad tab -> Save Slot 1, mutate gold, Load Slot 1 and confirm map reload flag.
        menu.switch_tab(1);
        assert_eq!(menu.tab, MenuTab::SaveLoad);
        assert!(!menu.confirm(&mut sim)); // Slot 0 -> SavePickAction
        assert!(!menu.confirm(&mut sim)); // Save Slot 1
        let mut mutated = sim.to_save_data();
        mutated.gold = 999;
        sim.restore_save(&mutated).unwrap();
        assert_eq!(sim.gold(), 999);

        assert!(!menu.confirm(&mut sim)); // Slot 0 -> SavePickAction
        menu.move_horizontal(1, &sim); // action_idx = 1 (Load)
        let reloaded = menu.confirm(&mut sim);
        assert!(reloaded);
        assert!(!menu.open);
        assert_eq!(sim.gold(), 300);

        let _ = std::fs::remove_dir_all(&save_dir);
    }

    #[test]
    fn save_tab_offers_new_game_plus_only_for_cleared_slots() {
        let (mut sim, save_dir) = sandbox_sim_and_dir("ng-plus-menu");
        let mut menu = FieldMenuState::new(&save_dir);
        menu.open_default();
        menu.switch_tab(-1); // SaveLoad tab
        assert_eq!(menu.tab, MenuTab::SaveLoad);

        let defaults = pendulum_schema::InputBindings::default();
        // Save an uncleared slot -> only Save/Load actions (2 choices), no [New Game+].
        let mut save = sim.to_save_data();
        save.gold = 550;
        save.flags.insert("met_clockmaker".to_string(), true);
        sim.restore_save(&save).unwrap();
        menu.confirm(&mut sim); // Pick Slot 1 -> SavePickAction
        assert_eq!(menu.save_slot_action_count(0, &sim), 2);
        menu.confirm(&mut sim); // Save Slot 1

        menu.confirm(&mut sim); // Open SavePickAction on uncleared Slot 1
        let (_, uncleared_body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(!uncleared_body.contains("New Game+"), "{uncleared_body}");
        assert!(!uncleared_body.contains("[CLEAR"), "{uncleared_body}");
        menu.cancel();

        // Save a cleared state (with clear_count = 1) into Slot 2 -> shows [CLEAR x1] and New Game+ action.
        save.clear_count = 1;
        save.unlocked_endings = vec!["ending.quiet_clockwork".to_string()];
        menu.save_store
            .save_data_to_slot(2, &save)
            .expect("write cleared slot 2");
        menu.move_vertical(1, &sim); // move to Slot 2 (slot_idx = 1)
        menu.confirm(&mut sim); // Pick Slot 2 -> SavePickAction
        assert_eq!(menu.save_slot_action_count(1, &sim), 3);
        let (_, cleared_body, _) = render_field_menu(&menu, &sim, &defaults);
        assert!(
            cleared_body.contains("[CLEAR x1, 1 ending(s)]"),
            "{cleared_body}"
        );
        assert!(cleared_body.contains("New Game+"), "{cleared_body}");

        menu.move_horizontal(2, &sim); // action_idx = 2 (New Game+)
        let reloaded = menu.confirm(&mut sim);
        assert!(reloaded);
        assert!(!menu.open);
        assert_eq!(sim.clear_count(), 1);
        assert_eq!(sim.gold(), 550);
        assert!(!sim.flag("met_clockmaker"));

        let _ = std::fs::remove_dir_all(&save_dir);
    }

    #[test]
    fn shop_ui_buys_sells_and_closes() {
        let (mut sim, save_dir) = sandbox_sim_and_dir("shop");
        let mut save = sim.to_save_data();
        save.gold = 100;
        sim.restore_save(&save).unwrap();
        sim.open_shop("shop.clockwork_armory")
            .expect("open sandbox armory");

        let defaults = pendulum_schema::InputBindings::default();
        let mut shop_ui = ShopUiState::default();
        shop_ui.sync_with_sim(&sim);
        let (header, body, _) = render_shop_overlay(&shop_ui, &sim, &defaults);
        assert!(header.contains("Clockwork Armory"));
        assert!(body.contains("Herbal Tonic"));

        shop_ui.confirm(&mut sim);
        assert_eq!(sim.gold(), 90);
        assert_eq!(sim.item_count("item.tonic"), 1);

        shop_ui.switch_tab(ShopTab::Sell);
        let (_, sell_body, _) = render_shop_overlay(&shop_ui, &sim, &defaults);
        assert!(sell_body.contains("Sell: 5 GP"));
        shop_ui.confirm(&mut sim);
        assert_eq!(sim.gold(), 95);
        assert_eq!(sim.item_count("item.tonic"), 0);

        sim.close_shop();
        assert!(sim.active_shop().is_none());
        let _ = std::fs::remove_dir_all(&save_dir);
    }
}
