use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pendulum_schema::MapDef;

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
fn overlay_patches_add_edit_and_delete_records() {
    let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    let mod_dir = temp_dir("mod");
    fs::create_dir_all(mod_dir.join("patches/data")).unwrap();

    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "balance_mod", "name": "Balance Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/items.json"),
        r#"{
          "$add": {
            "item.chronoglass": {
              "name": "Chronoglass",
              "kind": "key_item",
              "price": 0,
              "power": 0,
              "description": "Added by mod."
            }
          },
          "$delete": [
            "item.tonic"
          ]
        }"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/shops.json"),
        r#"{
          "shop.clockwork_armory": {
            "name": "Clockwork Armory & Apothecary",
            "items": [
              "item.ether"
            ]
          },
          "$add": {
            "shop.square": {
              "name": "Square Merchant",
              "items": [
                "item.chronoglass"
              ]
            }
          }
        }"#,
    )
    .unwrap();

    fs::create_dir_all(mod_dir.join("patches/sprites")).unwrap();
    fs::write(
        mod_dir.join("patches/sprites/pc_0.anim.json"),
        r#"{
          "id": "pc_0",
          "sheet": "sprites/pc_0.png",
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
    assert_eq!(db.sprite_anims["pc_0"].sheet, "sprites/pc_0.png");

    let _ = fs::remove_dir_all(&mod_dir);
}

#[test]
fn rejects_character_with_missing_starting_tech() {
    let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    let mod_dir = temp_dir("missing-tech");
    fs::create_dir_all(mod_dir.join("patches/data")).unwrap();

    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_tech_mod", "name": "Broken Tech Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/techs.json"),
        r#"{
          "$delete": [
            "tech.whirlwind"
          ]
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
    fs::create_dir_all(mod_dir.join("patches/data")).unwrap();

    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_drop_mod", "name": "Broken Drop Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/items.json"),
        r#"{
          "$delete": [
            "item.tonic"
          ]
        }"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/enemies.json"),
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
    fs::create_dir_all(mod_dir.join("patches/data")).unwrap();

    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_enemy_mod", "name": "Broken Enemy Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("patches/data/enemies.json"),
        r#"{
          "$delete": [
            "enemy.clockwork_beetle"
          ]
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
    fs::create_dir_all(mod_dir.join("assets/scripts")).unwrap();

    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_shop_mod", "name": "Broken Shop Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();

    fs::write(
        mod_dir.join("assets/scripts/clockwork_square.script"),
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
    fs::create_dir_all(mod_missing.join("patches/data")).unwrap();
    fs::write(
        mod_missing.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_start_equip_mod", "name": "Broken Start Equip Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();
    fs::write(
        mod_missing.join("patches/data/items.json"),
        r#"{
          "$delete": [
            "item.iron_blade"
          ]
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
    fs::create_dir_all(mod_invalid.join("patches/data")).unwrap();
    fs::write(
        mod_invalid.join("mod.json"),
        r#"{"schema_version": 1, "id": "invalid_start_equip_mod", "name": "Invalid Start Equip Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();
    fs::write(
        mod_invalid.join("patches/data/characters.json"),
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
            "starting_techs": [
              "tech.whirlwind"
            ],
            "starting_equipment": [
              "item.tonic"
            ]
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
    fs::create_dir_all(mod_dir.join("patches/data")).unwrap();
    fs::write(
        mod_dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "restricted_start_equip_mod", "name": "Restricted Start Equip Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();
    fs::write(
        mod_dir.join("patches/data/characters.json"),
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
            "starting_techs": [
              "tech.whirlwind"
            ],
            "starting_equipment": [
              "item.spark_wrench"
            ]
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
    fs::create_dir_all(mod_deleted.join("patches/data")).unwrap();
    fs::write(
        mod_deleted.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_shop_deleted_item_mod", "name": "Broken Shop Deleted Item Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();
    fs::write(
        mod_deleted.join("patches/data/items.json"),
        r#"{
          "$delete": [
            "item.ether"
          ]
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
    fs::create_dir_all(mod_unknown.join("patches/data")).unwrap();
    fs::write(
        mod_unknown.join("mod.json"),
        r#"{"schema_version": 1, "id": "broken_shop_unknown_item_mod", "name": "Broken Shop Unknown Item Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
    )
    .unwrap();
    fs::write(
        mod_unknown.join("patches/data/shops.json"),
        r#"{
          "$add": {
            "shop.bad": {
              "name": "Broken Shop",
              "items": [
                "item.missing"
              ]
            }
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

    let check_err = |label: &str,
                     rel_path: &str,
                     json: &str,
                     pred: &dyn Fn(&ContentError) -> bool| {
        let mod_dir = temp_dir(label);
        fs::create_dir_all(mod_dir.join("patches/data")).unwrap();
        fs::write(
                mod_dir.join("mod.json"),
                r#"{"schema_version": 1, "id": "invalid_mod", "name": "Invalid Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {"sandbox": "*"}}"#,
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
        "patches/data/characters.json",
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
            "starting_techs": [
              "tech.whirlwind"
            ],
            "learnable_techs": [
              {
                "tech_id": "tech.volt_cyclone",
                "tp_required": 4
              }
            ],
            "starting_equipment": [
              "item.iron_blade"
            ]
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidLearnableTech { character, tech } if character == "hero.traveler" && tech == "tech.volt_cyclone"),
    );

    check_err(
        "missing-required-tech",
        "patches/data/techs.json",
        r#"{
          "$add": {
            "tech.bad_combo": {
              "name": "Bad Combo",
              "kind": "dual",
              "mp_cost": 4,
              "power": 20,
              "aoe": {
                "shape": "single"
              },
              "participants": [
                "hero.traveler",
                "hero.tinkerer"
              ],
              "required_techs": [
                "tech.nonexistent"
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::MissingRequiredTech { tech, required } if tech == "tech.bad_combo" && required == "tech.nonexistent"),
    );

    check_err(
        "missing-participant",
        "patches/data/techs.json",
        r#"{
          "$add": {
            "tech.bad_combo": {
              "name": "Bad Combo",
              "kind": "dual",
              "mp_cost": 4,
              "power": 20,
              "aoe": {
                "shape": "single"
              },
              "participants": [
                "hero.traveler",
                "hero.nobody"
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::MissingTechParticipant { tech, character } if tech == "tech.bad_combo" && character == "hero.nobody"),
    );

    check_err(
        "duplicate-participant",
        "patches/data/techs.json",
        r#"{
          "$add": {
            "tech.bad_combo": {
              "name": "Bad Combo",
              "kind": "dual",
              "mp_cost": 4,
              "power": 20,
              "aoe": {
                "shape": "single"
              },
              "participants": [
                "hero.traveler",
                "hero.traveler"
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::DuplicateTechParticipant { tech, character } if tech == "tech.bad_combo" && character == "hero.traveler"),
    );

    check_err(
        "invalid-mp-costs",
        "patches/data/techs.json",
        r#"{
          "$add": {
            "tech.bad_combo": {
              "name": "Bad Combo",
              "kind": "dual",
              "mp_cost": 4,
              "participant_mp_costs": [
                2
              ],
              "power": 20,
              "aoe": {
                "shape": "single"
              },
              "participants": [
                "hero.traveler",
                "hero.tinkerer"
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidTechMpCosts { tech } if tech == "tech.bad_combo"),
    );

    check_err(
        "missing-enemy-ai",
        "patches/data/enemies.json",
        r#"{
          "$add": {
            "enemy.bad": {
              "name": "Bad",
              "sprite": "sprites/beetle",
              "stats": {
                "hp": 20,
                "mp": 0,
                "power": 5,
                "speed": 5,
                "magic": 2,
                "defense": 3,
                "magic_defense": 3
              },
              "exp": 1,
              "gold": 1,
              "tech_points": 1,
              "ai_script": "ai.nonexistent"
            }
          }
        }"#,
        &|e| matches!(e, ContentError::MissingEnemyAi { enemy, ai_script } if enemy == "enemy.bad" && ai_script == "ai.nonexistent"),
    );

    check_err(
        "invalid-enemy-ai-modulo",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "turn_modulo",
                    "every": 0,
                    "offset": 0
                  },
                  "action": {
                    "kind": "attack"
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-pct",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "hp_below_pct",
                    "pct": 120
                  },
                  "action": {
                    "kind": "attack"
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-revive-pct",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "always"
                  },
                  "action": {
                    "kind": "revive_multipart_part",
                    "label": "Fix",
                    "hp_pct": 0
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-hp-below-zero",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "hp_below",
                    "hp": 0
                  },
                  "action": {
                    "kind": "wait"
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-missing-enemy-absent",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "enemy_absent",
                    "enemy_id": "enemy.nonexistent"
                  },
                  "action": {
                    "kind": "wait"
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-missing-on-tech-hit",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "counter_rules": [
                {
                  "condition": {
                    "kind": "on_tech_hit",
                    "tech_id": "tech.nonexistent"
                  },
                  "action": {
                    "kind": "wait"
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-empty-cycle",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "counter_rules": [
                {
                  "condition": {
                    "kind": "on_damaged"
                  },
                  "action": {
                    "kind": "cycle",
                    "steps": []
                  }
                }
              ]
            }
          }
        }"#,
        &|e| matches!(e, ContentError::InvalidEnemyAi { ai_script, .. } if ai_script == "ai.bad"),
    );

    check_err(
        "invalid-enemy-ai-revive-fixed-hp-zero",
        "patches/data/enemy_ai.json",
        r#"{
          "$add": {
            "ai.bad": {
              "turn_rules": [
                {
                  "condition": {
                    "kind": "always"
                  },
                  "action": {
                    "kind": "revive_ally",
                    "label": "Fix",
                    "hp_pct": 1,
                    "fixed_hp": 0
                  }
                }
              ]
            }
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
        fs::create_dir_all(mod_dir.join("patches/maps")).unwrap();
        fs::write(
            mod_dir.join("mod.json"),
            format!(
                r#"{{"schema_version": 1, "id": "{label}", "name": "{label}", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {{"sandbox": "*"}}}}"#
            ),
        )
        .unwrap();
        fs::write(
            mod_dir.join("patches/maps/bad_overworld.json"),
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
        fs::create_dir_all(mod_dir.join("patches/data")).unwrap();
        fs::write(
            mod_dir.join("mod.json"),
            format!(
                r#"{{"schema_version": 1, "id": "{label}", "name": "{label}", "version": "0.1.0", "kind": "overlay", "authors": ["Test"], "requires": {{"sandbox": "*"}}}}"#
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
            "patches/data/eras.json",
            r#"{
              "$add": {
                "era.bad": {
                  "name": "Bad",
                  "overworld_map": "missing_map"
                }
              }
            }"#,
        )],
    );
    assert!(matches!(
        missing_map_err,
        ContentError::MissingEraMap { ref era, ref map } if era == "era.bad" && map == "missing_map"
    ));

    let missing_spawn_err = run_mod(
        "era-missing-spawn",
        &[(
            "patches/data/eras.json",
            r#"{
              "$add": {
                "era.bad": {
                  "name": "Bad",
                  "overworld_map": "clockwork_square",
                  "default_spawn": "no_spawn"
                }
              }
            }"#,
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
            "patches/maps/bad_era_map.json",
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
            "assets/scripts/clockwork_square.script",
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
            "assets/scripts/clockwork_square.script",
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
            "assets/scripts/clockwork_square.script",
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
            dir.join("mod.json"),
            r#"{"schema_version": 1, "id": "test_mod", "name": "Test Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"]}"#,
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
            "patches/maps/bad_wind.json",
            r#"{
              "id": "bad_wind",
              "name": "Bad Wind",
              "width": 4,
              "height": 4,
              "layers": [],
              "collision": [
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
              ],
              "wind_hazard": {
                "gust_ticks": 0,
                "push_y_subpx": 20
              }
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
            "patches/maps/bad_slip.json",
            r#"{
              "id": "bad_slip",
              "name": "Bad Slip",
              "width": 4,
              "height": 4,
              "layers": [],
              "collision": [
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
              ],
              "spawns": [
                {
                  "id": "entry",
                  "tile_x": 1,
                  "tile_y": 1
                }
              ],
              "wind_hazard": {
                "slip_zones": [
                  {
                    "id": "drop",
                    "tile_x": 0,
                    "tile_y": 3,
                    "width": 4,
                    "height": 1
                  }
                ],
                "slip_reset_spawn": "missing_spawn"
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
            "patches/data/minigames.json",
            r#"{
              "$add": {
                "minigame.bad_race": {
                  "name": "Bad Race",
                  "kind": {
                    "type": "mode7_race",
                    "track_map": "clockwork_square",
                    "start_tile_x": 1,
                    "start_tile_y": 1
                  }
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
            "patches/data/minigames.json",
            r#"{
              "$add": {
                "minigame.bad_bell": {
                  "name": "Unreachable Bell",
                  "kind": {
                    "type": "timed_reflex",
                    "rounds": 2,
                    "target_score": 500,
                    "perfect_points": 100
                  }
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
            "assets/scripts/clockwork_square.script",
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
            "patches/data/minigames.json",
            r#"{
              "$add": {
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
              }
            }"#,
        )],
    )
    .expect("load valid minigame table override");
    assert!(good_db.minigames.contains_key("minigame.mod_bell"));
}

#[test]
fn validates_hdma_configs_and_boss_phase_graphs() {
    let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");

    let run_mod = |label: &str, files: &[(&str, &str)]| -> Result<GameDatabase, ContentError> {
        let dir = temp_dir(label);
        fs::write(
            dir.join("mod.json"),
            r#"{"schema_version": 1, "id": "phase_hdma_mod", "name": "Phase/HDMA Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"]}"#,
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

    let bad_hdma = run_mod(
        "bad-hdma-amp",
        &[(
            "patches/maps/bad_hdma.json",
            r#"{
              "id": "bad_hdma",
              "name": "Bad HDMA",
              "width": 2,
              "height": 2,
              "layers": [],
              "collision": [
                false,
                false,
                false,
                false
              ],
              "hdma": {
                "preset": "water_shimmer",
                "wave_amplitude_px": 32.0
              }
            }"#,
        )],
    )
    .expect_err("reject oversized HDMA amplitude");
    assert!(matches!(
        bad_hdma,
        ContentError::InvalidHdmaConfig { ref target, .. } if target == "map:bad_hdma"
    ));

    let missing_phase_next = run_mod(
        "missing-phase-next",
        &[(
            "patches/data/enemies.json",
            r#"{
              "$add": {
                "enemy.phase_a": {
                  "name": "Phase A",
                  "sprite": "a",
                  "stats": {
                    "hp": 50,
                    "mp": 0,
                    "power": 5,
                    "speed": 5,
                    "magic": 5,
                    "defense": 5,
                    "magic_defense": 5
                  },
                  "exp": 1,
                  "gold": 1,
                  "tech_points": 1,
                  "phase_transitions": [
                    {
                      "trigger": {
                        "kind": "on_defeat"
                      },
                      "next_enemy_id": "enemy.missing_b",
                      "banner": "Awaken!"
                    }
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("reject missing next_enemy_id");
    assert!(matches!(
        missing_phase_next,
        ContentError::InvalidEnemyPhase { ref enemy, .. } if enemy == "enemy.phase_a"
    ));

    let bad_pct = run_mod(
        "bad-phase-pct",
        &[(
            "patches/data/enemies.json",
            r#"{
              "$add": {
                "enemy.phase_a": {
                  "name": "Phase A",
                  "sprite": "a",
                  "stats": {
                    "hp": 50,
                    "mp": 0,
                    "power": 5,
                    "speed": 5,
                    "magic": 5,
                    "defense": 5,
                    "magic_defense": 5
                  },
                  "exp": 1,
                  "gold": 1,
                  "tech_points": 1,
                  "phase_transitions": [
                    {
                      "trigger": {
                        "kind": "hp_at_or_below_pct",
                        "pct": 100
                      },
                      "next_enemy_id": "enemy.clockwork_beetle",
                      "banner": "Enrage!"
                    }
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("reject pct == 100");
    assert!(matches!(
        bad_pct,
        ContentError::InvalidEnemyPhase { ref enemy, .. } if enemy == "enemy.phase_a"
    ));

    let cycle_err = run_mod(
        "cycle-phases",
        &[(
            "patches/data/enemies.json",
            r#"{
              "$add": {
                "enemy.loop_a": {
                  "name": "Loop A",
                  "sprite": "a",
                  "stats": {
                    "hp": 50,
                    "mp": 0,
                    "power": 5,
                    "speed": 5,
                    "magic": 5,
                    "defense": 5,
                    "magic_defense": 5
                  },
                  "exp": 1,
                  "gold": 1,
                  "tech_points": 1,
                  "phase_transitions": [
                    {
                      "trigger": {
                        "kind": "on_defeat"
                      },
                      "next_enemy_id": "enemy.loop_b",
                      "banner": "To B!"
                    }
                  ]
                },
                "enemy.loop_b": {
                  "name": "Loop B",
                  "sprite": "b",
                  "stats": {
                    "hp": 50,
                    "mp": 0,
                    "power": 5,
                    "speed": 5,
                    "magic": 5,
                    "defense": 5,
                    "magic_defense": 5
                  },
                  "exp": 1,
                  "gold": 1,
                  "tech_points": 1,
                  "phase_transitions": [
                    {
                      "trigger": {
                        "kind": "on_defeat"
                      },
                      "next_enemy_id": "enemy.loop_a",
                      "banner": "Back to A!"
                    }
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("reject cycle in phase graph");
    assert!(matches!(cycle_err, ContentError::InvalidEnemyPhase { .. }));

    let valid_db = run_mod(
        "valid-hdma-phase",
        &[
            (
                "patches/maps/good_hdma.json",
                r#"{
                  "id": "good_hdma",
                  "name": "Good HDMA",
                  "width": 2,
                  "height": 2,
                  "layers": [],
                  "collision": [
                    false,
                    false,
                    false,
                    false
                  ],
                  "hdma": {
                    "preset": "spotlight_window",
                    "window_radius": 0.4,
                    "window_softness": 0.15
                  }
                }"#,
            ),
            (
                "patches/data/enemies.json",
                r#"{
                  "$add": {
                    "enemy.form_one": {
                      "name": "Form One",
                      "sprite": "f1",
                      "stats": {
                        "hp": 80,
                        "mp": 0,
                        "power": 8,
                        "speed": 8,
                        "magic": 6,
                        "defense": 6,
                        "magic_defense": 6
                      },
                      "exp": 20,
                      "gold": 30,
                      "tech_points": 2,
                      "phase_transitions": [
                        {
                          "trigger": {
                            "kind": "on_defeat"
                          },
                          "next_enemy_id": "enemy.clockwork_beetle",
                          "banner": "Unleashed!",
                          "hdma_effect": {
                            "preset": "heat_wave",
                            "wave_amplitude_px": 2.5
                          }
                        }
                      ]
                    }
                  }
                }"#,
            ),
        ],
    )
    .expect("load valid HDMA and phase transition");
    assert!(valid_db.maps["good_hdma"].hdma.is_some());
    assert_eq!(
        valid_db.enemies["enemy.form_one"].phase_transitions.len(),
        1
    );
}

fn load_with_overlay(label: &str, files: &[(&str, &str)]) -> Result<GameDatabase, ContentError> {
    let base_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("packs/sandbox");
    let dir = temp_dir(label);
    fs::write(
        dir.join("mod.json"),
        r#"{"schema_version": 1, "id": "overlay_mod", "name": "Overlay Mod", "version": "0.1.0", "kind": "overlay", "authors": ["Test"]}"#,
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
}

#[test]
fn validates_endings_and_trigger_ending_script_references() {
    let err = load_with_overlay(
        "invalid-ending-empty-title",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "  ",
                  "epilogue_lines": [
                    "Done."
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("empty ending title must fail");
    assert!(matches!(err, ContentError::InvalidEnding { .. }), "{err:?}");

    let err = load_with_overlay(
        "invalid-ending-no-epilogue",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "End",
                  "epilogue_lines": []
                }
              }
            }"#,
        )],
    )
    .expect_err("empty epilogue must fail");
    assert!(matches!(err, ContentError::InvalidEnding { .. }), "{err:?}");

    let err = load_with_overlay(
        "invalid-ending-missing-char",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "End",
                  "required_party": [
                    "hero.ghost"
                  ],
                  "epilogue_lines": [
                    "Line"
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("unknown required_party must fail");
    assert!(matches!(err, ContentError::InvalidEnding { .. }), "{err:?}");

    let err = load_with_overlay(
        "invalid-ending-contradictory-flags",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "End",
                  "required_flags": [
                    "sovereign_defeated"
                  ],
                  "forbidden_flags": [
                    "sovereign_defeated"
                  ],
                  "epilogue_lines": [
                    "Line"
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("overlapping required and forbidden flags must fail");
    assert!(
        matches!(
            err,
            ContentError::InvalidEnding { ref reason, .. }
                if reason.contains("both required_flags and forbidden_flags")
        ),
        "{err:?}"
    );

    let err = load_with_overlay(
        "invalid-ending-unknown-required-flag",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "End",
                  "required_flags": [
                    "nonexistent_required_flag"
                  ],
                  "epilogue_lines": [
                    "Line"
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("unknown required_flags entry must fail");
    assert!(
        matches!(
            err,
            ContentError::InvalidEnding { ref reason, .. }
                if reason.contains("required_flags")
                    && reason.contains("nonexistent_required_flag")
        ),
        "{err:?}"
    );

    let err = load_with_overlay(
        "invalid-ending-unknown-forbidden-flag",
        &[(
            "patches/data/endings.json",
            r#"{
              "$add": {
                "ending.bad": {
                  "title": "End",
                  "forbidden_flags": [
                    "nonexistent_forbidden_flag"
                  ],
                  "epilogue_lines": [
                    "Line"
                  ]
                }
              }
            }"#,
        )],
    )
    .expect_err("unknown forbidden_flags entry must fail");
    assert!(
        matches!(
            err,
            ContentError::InvalidEnding { ref reason, .. }
                if reason.contains("forbidden_flags")
                    && reason.contains("nonexistent_forbidden_flag")
        ),
        "{err:?}"
    );

    let err = load_with_overlay(
        "script-missing-ending",
        &[(
            "assets/scripts/clockwork_square.script",
            "handler activate(\"monument\") {\n  trigger_ending(\"ending.nonexistent\")\n}\n",
        )],
    )
    .expect_err("script referencing missing ending must fail");
    assert!(matches!(err, ContentError::MissingEnding { .. }), "{err:?}");

    let valid = load_with_overlay(
        "valid-ending-and-script",
        &[
            (
                "patches/data/endings.json",
                r#"{
                  "$add": {
                    "ending.good": {
                      "title": "Good End",
                      "required_flags": [
                        "sovereign_defeated"
                      ],
                      "forbidden_flags": [
                        "met_clockmaker"
                      ],
                      "epilogue_lines": [
                        "Peace returns."
                      ],
                      "credits": [
                        "Created by Pendulum"
                      ]
                    }
                  }
                }"#,
            ),
            (
                "assets/scripts/clockwork_square.script",
                "handler activate(\"monument\") {\n  trigger_ending(\"ending.good\")\n}\n",
            ),
        ],
    )
    .expect("valid ending and trigger_ending script must load");
    assert!(valid.endings.contains_key("ending.good"));
}

#[test]
fn rejects_invalid_tile_animations() {
    let mut bad_zero_id: MapDef = serde_json::from_str(include_str!(
        "../../../../packs/sandbox/maps/clockwork_square.json"
    ))
    .unwrap();
    bad_zero_id.tile_animations = vec![pendulum_schema::TileAnimationDef {
        tile_id: 0,
        tileset: None,
        frames: vec![pendulum_schema::TileAnimationFrame {
            tile: 1,
            duration_ticks: 10,
        }],
    }];
    let err = crate::vfs_validate::validate_map_tile_animations(&bad_zero_id)
        .expect_err("tile_id 0 must fail");
    assert!(matches!(err, ContentError::InvalidTileAnimation { .. }));

    let mut bad_dup = bad_zero_id.clone();
    bad_dup.tile_animations = vec![
        pendulum_schema::TileAnimationDef {
            tile_id: 2,
            tileset: None,
            frames: vec![pendulum_schema::TileAnimationFrame {
                tile: 2,
                duration_ticks: 10,
            }],
        },
        pendulum_schema::TileAnimationDef {
            tile_id: 2,
            tileset: None,
            frames: vec![pendulum_schema::TileAnimationFrame {
                tile: 3,
                duration_ticks: 10,
            }],
        },
    ];
    let err = crate::vfs_validate::validate_map_tile_animations(&bad_dup)
        .expect_err("duplicate tile_id animation must fail");
    assert!(matches!(err, ContentError::InvalidTileAnimation { .. }));
}
