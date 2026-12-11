use pendulum_core::{EquipmentSlot, WorldSim, tech_participant_mp_cost};
use pendulum_schema::{CharacterStats, InputBindings, TechKind};

use crate::battle_ui::format_tech_mp_cost;
use crate::input_map::{
    cancel_hint_label, cancel_or_escape_hint_label, confirm_hint_label, menu_close_hint_label,
};

use crate::menu_state::{
    FieldMenuState, MenuFocus, MenuTab, PartyChoice, ShopTab, ShopUiState, clamp_idx, party_choices,
};

/// Formats the tabbed field menu header, body, and footer for display.
pub fn render_field_menu(
    menu: &FieldMenuState,
    sim: &WorldSim,
    bindings: &InputBindings,
) -> (String, String, String) {
    let tabs: Vec<String> = MenuTab::ALL
        .into_iter()
        .map(|t| {
            if t == menu.tab {
                format!("[{}]", t.label())
            } else {
                format!(" {} ", t.label())
            }
        })
        .collect();
    let header = format!(
        "{}   |   GP: {}   |   {}",
        tabs.join(" "),
        sim.gold(),
        sim.current_map().name
    );

    let body = match menu.tab {
        MenuTab::Items => render_items_tab(menu, sim),
        MenuTab::Equip => render_equip_tab(menu, sim),
        MenuTab::Techs => render_techs_tab(menu, sim),
        MenuTab::Party => render_party_tab(menu, sim),
        MenuTab::Status => render_status_tab(menu, sim),
        MenuTab::SaveLoad => render_save_tab(menu, sim),
    };

    let confirm_hint = confirm_hint_label(bindings);
    let cancel_key = cancel_hint_label(bindings);
    let close_hint = menu_close_hint_label(bindings);
    let footer = format!(
        "{}\n[Left/Right] Switch Tab/Option   [Up/Down] Move   [{confirm_hint}] Confirm   [{cancel_key}] Back   [{close_hint}] Close",
        if menu.feedback.is_empty() {
            "Select an option."
        } else {
            &menu.feedback
        }
    );
    (header, body, footer)
}

/// Formats the active merchant shop header, body, and footer for display.
pub fn render_shop_overlay(
    shop_ui: &ShopUiState,
    sim: &WorldSim,
    bindings: &InputBindings,
) -> (String, String, String) {
    let Some(shop) = sim.active_shop() else {
        return (String::new(), String::new(), String::new());
    };
    let buy_tab = if shop_ui.tab == ShopTab::Buy {
        "[Buy]"
    } else {
        " Buy "
    };
    let sell_tab = if shop_ui.tab == ShopTab::Sell {
        "[Sell]"
    } else {
        " Sell "
    };
    let header = format!(
        "{}   |   {buy_tab} {sell_tab}   |   GP: {}",
        shop.name,
        sim.gold()
    );

    let mut lines = Vec::new();
    match shop_ui.tab {
        ShopTab::Buy => {
            if shop.items.is_empty() {
                lines.push("  (No items stocked)".to_string());
            } else {
                let sel = clamp_idx(shop_ui.selected, shop.items.len());
                for (idx, item_id) in shop.items.iter().enumerate() {
                    let marker = if idx == sel { ">" } else { " " };
                    if let Some(def) = sim.db().items.get(item_id) {
                        let held = sim.item_count(item_id);
                        lines.push(format!(
                            "{marker} {:<24} {:>5} GP  (Held: {held:>2})  {}",
                            def.name, def.price, def.description
                        ));
                    } else {
                        lines.push(format!("{marker} {item_id}"));
                    }
                }
            }
        }
        ShopTab::Sell => {
            let entries: Vec<(&String, &u16)> = sim.inventory().iter().collect();
            if entries.is_empty() {
                lines.push("  (Inventory is empty)".to_string());
            } else {
                let sel = clamp_idx(shop_ui.selected, entries.len());
                for (idx, (item_id, count)) in entries.iter().enumerate() {
                    let marker = if idx == sel { ">" } else { " " };
                    let (name, price_str) = match sim.db().items.get(item_id.as_str()) {
                        Some(def) => (
                            def.name.as_str(),
                            WorldSim::sell_price(def)
                                .map_or_else(|| "Unsellable".to_string(), |p| format!("{p} GP")),
                        ),
                        None => (item_id.as_str(), "?".to_string()),
                    };
                    lines.push(format!(
                        "{marker} {:<24} x{count:<2}  Sell: {price_str}",
                        name
                    ));
                }
            }
        }
    }

    let confirm_hint = confirm_hint_label(bindings);
    let cancel_or_esc = cancel_or_escape_hint_label(bindings);
    let footer = format!(
        "{}\n[Left/Right] Buy/Sell   [Up/Down] Select   [{confirm_hint}] Confirm   [{cancel_or_esc}] Leave Shop",
        shop_ui.feedback
    );
    (header, lines.join("\n"), footer)
}

fn render_items_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    let mut lines = Vec::new();
    let entries: Vec<(&String, &u16)> = sim.inventory().iter().collect();
    if entries.is_empty() {
        lines.push("  Inventory is empty.".to_string());
    } else {
        let sel = match &menu.focus {
            MenuFocus::ItemsBrowse { item_idx } => clamp_idx(*item_idx, entries.len()),
            MenuFocus::ItemTarget { item_id, .. } => entries
                .iter()
                .position(|(id, _)| *id == item_id)
                .unwrap_or(0),
            _ => 0,
        };
        for (idx, (id, count)) in entries.iter().enumerate() {
            let marker = if idx == sel { ">" } else { " " };
            let (name, desc) = sim
                .db()
                .items
                .get(id.as_str())
                .map_or((id.as_str(), ""), |d| {
                    (d.name.as_str(), d.description.as_str())
                });
            lines.push(format!("{marker} {name:<22} x{count:<2}  {desc}"));
        }
    }

    if let MenuFocus::ItemTarget { target_idx, .. } = &menu.focus {
        lines.push(String::new());
        lines.push("Target Ally:".to_string());
        lines.extend(render_hero_vitals_list(sim, *target_idx, true));
    }
    lines.join("\n")
}

fn render_equip_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    let mut lines = Vec::new();
    if sim.roster().is_empty() {
        return "  No party members.".to_string();
    }
    let hero_idx = match &menu.focus {
        MenuFocus::EquipPickHero { hero_idx }
        | MenuFocus::EquipPickSlot { hero_idx, .. }
        | MenuFocus::EquipPickItem { hero_idx, .. } => clamp_idx(*hero_idx, sim.roster().len()),
        _ => 0,
    };
    let picking_hero = matches!(menu.focus, MenuFocus::EquipPickHero { .. });
    lines.extend(render_hero_vitals_list(sim, hero_idx, picking_hero));

    let hero_id = &sim.roster()[hero_idx];
    let loadout = sim.equipment(hero_id);
    lines.push(String::new());
    lines.push("Equipment Slots:".to_string());
    let active_slot = match &menu.focus {
        MenuFocus::EquipPickSlot { slot_idx, .. } => {
            Some(EquipmentSlot::ALL[clamp_idx(*slot_idx, EquipmentSlot::ALL.len())])
        }
        MenuFocus::EquipPickItem { slot, .. } => Some(*slot),
        _ => None,
    };
    for slot in EquipmentSlot::ALL {
        let marker = if active_slot == Some(slot) { ">" } else { " " };
        let item_name = loadout.get(slot).map_or("(empty)".to_string(), |id| {
            sim.db()
                .items
                .get(id)
                .map_or_else(|| id.to_string(), |d| d.name.clone())
        });
        lines.push(format!("{marker} {:<10}: {item_name}", slot.label()));
    }

    if let MenuFocus::EquipPickItem { slot, item_idx, .. } = &menu.focus {
        lines.push(String::new());
        lines.push(format!("Available {}:", slot.label()));
        let choices = sim.equippable_inventory_for(hero_id, *slot);
        let sel = clamp_idx(*item_idx, choices.len() + 1);
        lines.push(format!(
            "{} [Unequip {}]",
            if sel == 0 { ">" } else { " " },
            slot.label()
        ));
        for (idx, (id, count)) in choices.iter().enumerate() {
            let marker = if sel == idx + 1 { ">" } else { " " };
            let name = sim
                .db()
                .items
                .get(id)
                .map_or(id.as_str(), |d| d.name.as_str());
            lines.push(format!("{marker} {name:<22} x{count}"));
        }
        let candidate = if sel == 0 {
            None
        } else {
            Some(choices[sel - 1].0.as_str())
        };
        if let Some((cur, next)) = sim.preview_equip_stats(hero_id, *slot, candidate) {
            lines.push(format!("Stat Preview: {}", format_stat_deltas(cur, next)));
        }
    }

    lines.join("\n")
}

fn render_techs_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    let mut lines = Vec::new();
    if sim.roster().is_empty() {
        return "  No party members.".to_string();
    }
    let hero_idx = match &menu.focus {
        MenuFocus::TechPickHero { hero_idx }
        | MenuFocus::TechPickSkill { hero_idx, .. }
        | MenuFocus::TechPickTarget {
            caster_idx: hero_idx,
            ..
        } => clamp_idx(*hero_idx, sim.roster().len()),
        _ => 0,
    };
    let picking_hero = matches!(menu.focus, MenuFocus::TechPickHero { .. });
    lines.extend(render_hero_vitals_list(sim, hero_idx, picking_hero));

    let hero_id = &sim.roster()[hero_idx];
    let techs = sim.character_techs(hero_id);
    lines.push(String::new());
    lines.push("Techniques:".to_string());
    let sel_tech = match &menu.focus {
        MenuFocus::TechPickSkill { tech_idx, .. } => Some(clamp_idx(*tech_idx, techs.len())),
        MenuFocus::TechPickTarget { tech_id, .. } => techs.iter().position(|t| t == tech_id),
        _ => None,
    };
    if techs.is_empty() {
        lines.push("  (None)".to_string());
    } else {
        for (idx, tech_id) in techs.iter().enumerate() {
            let marker = if sel_tech == Some(idx) { ">" } else { " " };
            if let Some(t) = sim.db().techs.get(tech_id) {
                let kind_tag = if t.is_heal {
                    "Heal"
                } else if t.targets_allies {
                    "Buff"
                } else {
                    "Battle"
                };
                lines.push(format!(
                    "{marker} {:<16} {:>2} MP  [{kind_tag}]  {}",
                    t.name,
                    tech_participant_mp_cost(t, 0, true),
                    t.description
                ));
            }
        }
    }

    let current_tp = sim.party_vitals(hero_id).map_or(0, |v| v.tech_points);
    for (tech_id, tp_req, unlocked) in sim.character_learnable_progress(hero_id) {
        if !unlocked && let Some(t) = sim.db().techs.get(&tech_id) {
            lines.push(format!(
                "  Next Tech: {} (requires {tp_req} TP; current {current_tp} TP)",
                t.name
            ));
        }
    }

    let combos = sim.active_party_combo_techs();
    if !combos.is_empty() {
        lines.push(String::new());
        lines.push("Active Party Combos:".to_string());
        for combo_id in combos {
            if let Some(t) = sim.db().techs.get(&combo_id) {
                let kind_badge = match t.kind {
                    TechKind::Dual => "DUAL",
                    TechKind::Triple => "TRIPLE",
                    TechKind::Single => "SINGLE",
                };
                let actors: Vec<&str> = t
                    .participants
                    .iter()
                    .map(|id| {
                        sim.db()
                            .characters
                            .get(id)
                            .map_or(id.as_str(), |c| c.name.as_str())
                    })
                    .collect();
                lines.push(format!(
                    "  [{kind_badge}] {} ({} | {}) - {}",
                    t.name,
                    actors.join("+"),
                    format_tech_mp_cost(t),
                    t.description
                ));
            }
        }
    }

    if let MenuFocus::TechPickTarget { target_idx, .. } = &menu.focus {
        lines.push(String::new());
        lines.push("Heal Target:".to_string());
        lines.extend(render_hero_vitals_list(sim, *target_idx, true));
    }

    lines.join("\n")
}

fn render_party_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    let mut lines = vec!["Active Formation (Max 3):".to_string()];
    let selected_slot = match &menu.focus {
        MenuFocus::PartyPickSlot { slot_idx }
        | MenuFocus::PartyPickMember {
            active_slot: slot_idx,
            ..
        } => *slot_idx,
        _ => 0,
    };
    for slot in 0..3 {
        let marker = if slot == selected_slot { ">" } else { " " };
        let desc = sim
            .party()
            .get(slot)
            .map_or("(Empty Slot)".to_string(), |id| {
                let name = sim
                    .db()
                    .characters
                    .get(id)
                    .map_or(id.as_str(), |c| c.name.as_str());
                let role = if slot == 0 { "Leader" } else { "Follower" };
                format!("{name} [{role}]")
            });
        lines.push(format!("{marker} Slot {}: {desc}", slot + 1));
    }

    lines.push(String::new());
    lines.push("Recruited Roster:".to_string());
    if let MenuFocus::PartyPickMember {
        active_slot,
        choice_idx,
    } = &menu.focus
    {
        let choices = party_choices(sim, *active_slot);
        let sel = clamp_idx(*choice_idx, choices.len());
        for (idx, choice) in choices.iter().enumerate() {
            let marker = if idx == sel { ">" } else { " " };
            match choice {
                PartyChoice::AssignHero(id) => {
                    let name = sim
                        .db()
                        .characters
                        .get(id)
                        .map_or(id.as_str(), |c| c.name.as_str());
                    let state = sim
                        .party()
                        .iter()
                        .position(|p| p == id)
                        .map_or("Reserve".to_string(), |pos| format!("Slot {}", pos + 1));
                    lines.push(format!("{marker} {name:<14} ({state})"));
                }
                PartyChoice::RemoveSlot(id) => {
                    let name = sim
                        .db()
                        .characters
                        .get(id)
                        .map_or(id.as_str(), |c| c.name.as_str());
                    lines.push(format!("{marker} [Move {name} to Reserve]"));
                }
            }
        }
    } else {
        for id in sim.roster() {
            let name = sim
                .db()
                .characters
                .get(id)
                .map_or(id.as_str(), |c| c.name.as_str());
            let state = if sim.party().iter().any(|p| p == id) {
                "Active"
            } else {
                "Reserve"
            };
            lines.push(format!("  {name:<14} [{state}]"));
        }
    }

    lines.join("\n")
}

fn render_status_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    if sim.roster().is_empty() {
        return "  No characters recruited.".to_string();
    }
    let hero_idx = match &menu.focus {
        MenuFocus::StatusView { hero_idx } => clamp_idx(*hero_idx, sim.roster().len()),
        _ => 0,
    };
    let mut lines = render_hero_vitals_list(sim, hero_idx, true);
    let char_id = &sim.roster()[hero_idx];
    if let Some(view) = sim.character_status(char_id) {
        lines.push(String::new());
        lines.push(format!(
            "{}  (Lv.{} | {})",
            view.name,
            view.level,
            if view.in_active_party {
                "Active Party"
            } else {
                "Reserve"
            }
        ));
        lines.push(format!(
            "HP: {}/{}   MP: {}/{}   EXP: {} (Next: {})   TP: {}",
            view.hp,
            view.max_hp,
            view.mp,
            view.max_mp,
            view.exp,
            view.exp_to_next,
            view.tech_points
        ));
        lines.push(format!(
            "PWR: {}   SPD: {}   MAG: {}   DEF: {}   MDF: {}",
            view.stats.power,
            view.stats.speed,
            view.stats.magic,
            view.stats.defense,
            view.stats.magic_defense
        ));
        let gear: Vec<String> = EquipmentSlot::ALL
            .into_iter()
            .map(|slot| {
                let item = view.equipment.get(slot).map_or("-", |id| {
                    sim.db().items.get(id).map_or(id, |d| d.name.as_str())
                });
                format!("{}: {}", slot.label(), item)
            })
            .collect();
        lines.push(gear.join("  |  "));
        let tech_names: Vec<&str> = view
            .techs
            .iter()
            .filter_map(|id| sim.db().techs.get(id).map(|t| t.name.as_str()))
            .collect();
        lines.push(format!(
            "Techs: {}",
            if tech_names.is_empty() {
                "None".to_string()
            } else {
                tech_names.join(", ")
            }
        ));
    }
    lines.join("\n")
}

fn render_save_tab(menu: &FieldMenuState, sim: &WorldSim) -> String {
    let slots = menu.save_store.list_slots(sim.db());
    let selected_slot = match &menu.focus {
        MenuFocus::SavePickSlot { slot_idx } | MenuFocus::SavePickAction { slot_idx, .. } => {
            clamp_idx(*slot_idx, slots.len())
        }
        _ => 0,
    };

    let mut lines = vec!["Save Slots:".to_string()];
    for (idx, summary) in slots.iter().enumerate() {
        let marker = if idx == selected_slot { ">" } else { " " };
        if summary.occupied {
            let compat = if summary.compatible {
                ""
            } else {
                "  [Incompatible]"
            };
            let clear_tag = if summary.clear_count > 0 {
                if summary.unlocked_endings_count > 0 {
                    format!(
                        "  [CLEAR x{}, {} ending(s)]",
                        summary.clear_count, summary.unlocked_endings_count
                    )
                } else {
                    format!("  [CLEAR x{}]", summary.clear_count)
                }
            } else {
                String::new()
            };
            lines.push(format!(
                "{marker} Slot {}: {}  |  {} Lv.{}  |  {} GP  |  {}s{clear_tag}{compat}",
                summary.slot,
                summary.map_name,
                summary.leader_name,
                summary.leader_level,
                summary.gold,
                summary.play_seconds
            ));
        } else {
            lines.push(format!("{marker} Slot {}: [Empty]", summary.slot));
        }
    }

    if let MenuFocus::SavePickAction {
        slot_idx,
        action_idx,
    } = &menu.focus
    {
        let has_ng_plus = slots
            .get(clamp_idx(*slot_idx, slots.len()))
            .is_some_and(|s| s.occupied && s.compatible && s.clear_count > 0);
        let action_count = if has_ng_plus { 3 } else { 2 };
        let sel = action_idx % action_count;
        let fmt_opt = |i: usize, label: &str| {
            if sel == i {
                format!("[{label}]")
            } else {
                format!(" {label} ")
            }
        };
        let mut actions = format!("{}   {}", fmt_opt(0, "Save"), fmt_opt(1, "Load"));
        if has_ng_plus {
            actions.push_str(&format!("   {}", fmt_opt(2, "New Game+")));
        }
        lines.push(String::new());
        lines.push(format!("Action: {actions}"));
    }

    lines.join("\n")
}

fn render_hero_vitals_list(sim: &WorldSim, selected_idx: usize, show_cursor: bool) -> Vec<String> {
    let sel = clamp_idx(selected_idx, sim.roster().len());
    sim.roster()
        .iter()
        .enumerate()
        .filter_map(|(idx, id)| {
            let v = sim.character_status(id)?;
            let marker = if show_cursor && idx == sel { ">" } else { " " };
            let tag = if v.in_active_party { "*" } else { " " };
            Some(format!(
                "{marker}{tag} {:<10} Lv.{:<2}  HP {:>3}/{:<3}  MP {:>2}/{:<2}",
                v.name, v.level, v.hp, v.max_hp, v.mp, v.max_mp
            ))
        })
        .collect()
}

fn format_stat_deltas(cur: CharacterStats, next: CharacterStats) -> String {
    let fmt = |label: &str, a: u16, b: u16| {
        let diff = i32::from(b) - i32::from(a);
        if diff > 0 {
            format!("{label}:{b}(+{diff})")
        } else if diff < 0 {
            format!("{label}:{b}({diff})")
        } else {
            format!("{label}:{b}")
        }
    };
    [
        fmt("PWR", cur.power, next.power),
        fmt("SPD", cur.speed, next.speed),
        fmt("MAG", cur.magic, next.magic),
        fmt("DEF", cur.defense, next.defense),
        fmt("MDF", cur.magic_defense, next.magic_defense),
    ]
    .join(" ")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use pendulum_core::ContentStack;

    use super::*;

    #[test]
    fn legacy_combo_mp_cost_renders_single_aggregate_amount_in_menu_and_battle_hud() {
        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let overlay = std::env::temp_dir().join(format!("pendulum-legacy-combo-{nanos}"));
        let save_dir = std::env::temp_dir().join(format!("pendulum-legacy-combo-saves-{nanos}"));
        fs::create_dir_all(overlay.join("patches/data")).expect("create overlay patches");
        fs::write(
            overlay.join("mod.json"),
            r#"{
              "schema_version": 1,
              "id": "legacy_combo_overlay",
              "name": "Legacy Combo Overlay",
              "version": "0.1.0",
              "kind": "overlay",
              "requires": { "sandbox": "*" }
            }"#,
        )
        .expect("write mod.json");
        fs::write(
            overlay.join("patches/data/techs.json"),
            r#"{
              "$add": {
                "tech.legacy_dual": {
                  "name": "Legacy Dual",
                  "kind": "dual",
                  "mp_cost": 6,
                  "power": 40,
                  "aoe": { "shape": "single" },
                  "participants": ["hero.traveler", "hero.tinkerer"],
                  "required_techs": ["tech.whirlwind", "tech.spark_bolt"],
                  "element": "lightning",
                  "description": "Legacy combo."
                }
              }
            }"#,
        )
        .expect("write techs.json");

        let stack = ContentStack::mount([&sandbox, &overlay]).expect("mount overlay");
        let db = stack.load_database().expect("load overlay db");
        let mut sim = WorldSim::new(db).expect("boot sim");
        let mut save = sim.to_save_data();
        save.party = vec!["hero.traveler".to_string(), "hero.tinkerer".to_string()];
        save.roster = save.party.clone();
        sim.restore_save(&save).expect("restore party");

        let mut menu = FieldMenuState::new(&save_dir);
        menu.open_default();
        menu.switch_tab(1); // Equip
        menu.switch_tab(1); // Techs
        assert_eq!(menu.tab, MenuTab::Techs);

        let defaults = InputBindings::default();
        let (_, body, footer) = render_field_menu(&menu, &sim, &defaults);
        assert!(body.contains("(Rowan+Mina | 6 MP)"), "body:\n{body}");
        assert!(!body.contains("6+6 MP"), "body:\n{body}");
        assert!(body.contains("(Rowan+Mina | 2+3 MP)"), "body:\n{body}");
        assert!(
            footer.contains("[Z/Enter] Confirm   [X] Back   [C/Tab/Esc] Close"),
            "{footer}"
        );

        let mut rebound = InputBindings::default();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Confirm,
            bevy::prelude::KeyCode::Escape,
        )
        .unwrap();
        crate::input_map::assign_binding(
            &mut rebound,
            crate::input_map::RebindAction::Cancel,
            bevy::prelude::KeyCode::KeyQ,
        )
        .unwrap();
        let (_, _, rfooter) = render_field_menu(&menu, &sim, &rebound);
        assert!(
            rfooter.contains("[Esc/Enter] Confirm   [Q] Back   [C/Tab] Close"),
            "{rfooter}"
        );

        let mut shop_sim = sim.clone();
        shop_sim
            .open_shop("shop.clockwork_armory")
            .expect("open shop");
        let mut shop_ui = ShopUiState::default();
        shop_ui.sync_with_sim(&shop_sim);
        let (_, _, sfooter) = render_shop_overlay(&shop_ui, &shop_sim, &rebound);
        assert!(
            sfooter.contains("[Esc/Enter] Confirm   [Q] Leave Shop"),
            "{sfooter}"
        );

        assert_eq!(
            format_tech_mp_cost(&sim.db().techs["tech.legacy_dual"]),
            "6 MP"
        );
        assert_eq!(
            format_tech_mp_cost(&sim.db().techs["tech.volt_cyclone"]),
            "2+3 MP"
        );

        let _ = fs::remove_dir_all(&overlay);
        let _ = fs::remove_dir_all(&save_dir);
    }
}
