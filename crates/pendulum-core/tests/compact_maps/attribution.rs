//! Validation must preserve the authored location through composition.

use super::*;

#[test]
fn unrelated_overlay_patch_does_not_hijack_or_blank_map_rule_diagnostics() {
    let base = TempDir::new("map-diag-base");
    write_synth_base_pack(base.path(), 1);
    let mut broken = synth_map("room_00", "Room 0", 4, 4, 1);
    broken.exits.push(MapExit {
        id: "to_nowhere".to_owned(),
        tile_x: 3,
        tile_y: 1,
        width: 1,
        height: 1,
        target_map: "missing_room".to_owned(),
        target_spawn: "start".to_owned(),
    });
    let base_map_path = base.path().join("maps/room_00.json");
    write_file(
        &base_map_path,
        &serde_json::to_string_pretty(&broken).expect("broken json"),
    );

    // Control: base-only locates `vfs.missing_map` in the base map with line/col/source_line.
    let (base_report, base_mount) = validate_and_mount([base.path()]);
    assert_all_files_parsed_once(base_mount.expect("base mount").stack().sources());
    let base_diag = base_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_map")
        .expect("base missing_map");
    assert_eq!(base_diag.file.as_deref(), Some(base_map_path.as_path()));
    assert!(base_diag.line.is_some() && base_diag.column.is_some());
    assert!(
        base_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("missing_room"))
    );

    // Paired case: an overlay patching only `music` (even with the same string
    // `"missing_room"` as a substring-hack trap) must not steal blame or drop line/col.
    let overlay = TempDir::new("map-diag-overlay");
    write_overlay(
        overlay.path(),
        "music_only",
        json!({}),
        &[("patches/maps/room_00.json", r#"{"music": "missing_room"}"#)],
    );
    let (patched_report, patched_mount) = validate_and_mount([base.path(), overlay.path()]);
    assert_all_files_parsed_once(patched_mount.expect("patched mount").stack().sources());
    let patched_diag = patched_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_map")
        .expect("patched missing_map");
    assert_eq!(
        patched_diag.file.as_deref(),
        Some(base_map_path.as_path()),
        "unrelated overlay must not hijack diagnostic file: {patched_diag:?}"
    );
    assert_eq!(patched_diag.line, base_diag.line);
    assert_eq!(patched_diag.column, base_diag.column);
    assert_eq!(patched_diag.source_line, base_diag.source_line);
}

#[test]
fn map_replace_cross_field_and_wind_hazard_attribution() {
    let base = TempDir::new("map-replace-base");
    write_synth_base_pack(base.path(), 2);

    // 1. `$replace` on a map introduces a broken exit; a later unrelated overlay
    // depending on it must not hijack blame from the `$replace` overlay.
    let mut replaced_map = synth_map("room_00", "Replaced Room 0", 4, 4, 1);
    replaced_map.exits.push(MapExit {
        id: "to_void".to_owned(),
        tile_x: 3,
        tile_y: 1,
        width: 1,
        height: 1,
        target_map: "missing_void".to_owned(),
        target_spawn: "start".to_owned(),
    });
    let replace_overlay = TempDir::new("map-replace-overlay");
    let replace_body =
        serde_json::to_string_pretty(&json!({ "$replace": replaced_map })).expect("replace json");
    write_overlay(
        replace_overlay.path(),
        "map_replace",
        json!({}),
        &[("patches/maps/room_00.json", &replace_body)],
    );
    let replace_patch = replace_overlay.path().join("patches/maps/room_00.json");

    let music_overlay = TempDir::new("map-replace-music");
    write_overlay(
        music_overlay.path(),
        "music_after_replace",
        json!({ "requires": { "synth_base": "*", "map_replace": "*" } }),
        &[("patches/maps/room_00.json", r#"{"music": "missing_void"}"#)],
    );

    let replace_report = validate_packs([base.path(), replace_overlay.path()]);
    let replace_diag = replace_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_map")
        .expect("replace missing_map");
    assert_eq!(replace_diag.file.as_deref(), Some(replace_patch.as_path()));
    assert!(replace_diag.line.is_some() && replace_diag.column.is_some());
    assert!(
        replace_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("missing_void")),
        "{replace_diag:?}"
    );

    let stacked_report =
        validate_packs([base.path(), replace_overlay.path(), music_overlay.path()]);
    let stacked_diag = stacked_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_map")
        .expect("stacked missing_map");
    assert_eq!(stacked_diag.file, replace_diag.file);
    assert_eq!(stacked_diag.line, replace_diag.line);
    assert_eq!(stacked_diag.column, replace_diag.column);
    assert_eq!(stacked_diag.source_line, replace_diag.source_line);

    // 2. Cross-field invariant: resizing `width` in an overlay without resizing
    // `collision` attributes `vfs.invalid_map` to the overlay's `width` edit.
    let width_overlay = TempDir::new("map-width-overlay");
    write_overlay(
        width_overlay.path(),
        "bad_width",
        json!({}),
        &[("patches/maps/room_00.json", "{\n  \"width\": 10\n}\n")],
    );
    let width_patch = width_overlay.path().join("patches/maps/room_00.json");
    let width_report = validate_packs([base.path(), width_overlay.path()]);
    let width_diag = width_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.invalid_map" && d.message.contains("collision"))
        .expect("collision mismatch");
    assert_eq!(width_diag.file.as_deref(), Some(width_patch.as_path()));
    assert_eq!(width_diag.line, Some(2));
    assert!(
        width_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("\"width\"")),
        "{width_diag:?}"
    );

    // 3. Nested struct field attribution: patching `wind_hazard.calm_ticks` does not
    // steal a base `slip_reset_map` target error.
    let base_wh = TempDir::new("map-wh-base");
    write_synth_base_pack(base_wh.path(), 1);
    let mut wh_map = synth_map("room_00", "Wind Room", 4, 4, 1);
    wh_map.wind_hazard = Some(WindHazardConfig {
        calm_ticks: 30,
        warning_ticks: 15,
        gust_ticks: 30,
        push_x_subpx: 4,
        push_y_subpx: 0,
        calm_flag: None,
        shelter_zones: Vec::new(),
        slip_zones: Vec::new(),
        slip_reset_map: Some("missing_reset".to_owned()),
        slip_reset_spawn: Some("start".to_owned()),
    });
    let base_wh_path = base_wh.path().join("maps/room_00.json");
    write_file(
        &base_wh_path,
        &serde_json::to_string_pretty(&wh_map).expect("wh json"),
    );
    let calm_overlay = TempDir::new("map-wh-calm");
    write_overlay(
        calm_overlay.path(),
        "calm_only",
        json!({}),
        &[(
            "patches/maps/room_00.json",
            r#"{"wind_hazard": {"calm_ticks": 45}}"#,
        )],
    );
    let wh_report = validate_packs([base_wh.path(), calm_overlay.path()]);
    let wh_diag = wh_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.invalid_map_config")
        .expect("wind_hazard target error");
    assert_eq!(wh_diag.file.as_deref(), Some(base_wh_path.as_path()));
    assert!(
        wh_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("wind_hazard")),
        "{wh_diag:?}"
    );

    // 4. Duplicate map `id` attribution ignores unrelated `music` overlays on
    // both maps and blames an overlay that actually rewrites `id`.
    let dup_base = TempDir::new("map-dup-base");
    write_synth_base_pack(dup_base.path(), 1);
    let base_room0 = dup_base.path().join("maps/room_00.json");
    let dup_map_path = dup_base.path().join("maps/room_dup.json");
    write_file(
        &dup_map_path,
        &serde_json::to_string_pretty(&synth_map("room_00", "Dup", 4, 4, 2)).expect("dup json"),
    );
    let dup_music = TempDir::new("map-dup-music");
    write_overlay(
        dup_music.path(),
        "dup_music",
        json!({}),
        &[
            ("patches/maps/room_00.json", r#"{"music": "other"}"#),
            ("patches/maps/room_dup.json", r#"{"music": "other2"}"#),
        ],
    );
    let dup_report = validate_packs([dup_base.path(), dup_music.path()]);
    let dup_diag = dup_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.duplicate_id")
        .expect("duplicate_id");
    assert_eq!(dup_diag.file.as_deref(), Some(dup_map_path.as_path()));
    assert!(
        dup_diag.message.contains(&base_room0.display().to_string()),
        "previous definition path should point to base room_00: {dup_diag:?}"
    );
    assert!(
        dup_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("\"id\"")),
        "{dup_diag:?}"
    );

    // Paired: overlay rewriting `id` to collide gets blamed directly.
    let rename_id_base = TempDir::new("map-dup-rename-base");
    write_synth_base_pack(rename_id_base.path(), 2);
    let rename_id_overlay = TempDir::new("map-dup-rename-overlay");
    write_overlay(
        rename_id_overlay.path(),
        "rename_id",
        json!({}),
        &[("patches/maps/room_01.json", "{\n  \"id\": \"room_00\"\n}\n")],
    );
    let rename_id_patch = rename_id_overlay.path().join("patches/maps/room_01.json");
    let rename_id_report = validate_packs([rename_id_base.path(), rename_id_overlay.path()]);
    let rename_id_diag = rename_id_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.duplicate_id")
        .expect("overlay duplicate_id");
    assert_eq!(
        rename_id_diag.file.as_deref(),
        Some(rename_id_patch.as_path())
    );
    assert_eq!(rename_id_diag.line, Some(2));
}

#[test]
fn table_replace_patch_preserves_record_diagnostic_location() {
    let base = TempDir::new("replace-table-base");
    write_synth_base_pack(base.path(), 1);
    let base_shops_path = base.path().join("data/shops.json");
    write_file(
        &base_shops_path,
        &serde_json::to_string_pretty(&json!({
            "shop.base": { "name": "Base Shop", "items": ["item.herb"] }
        }))
        .expect("shops"),
    );

    // Control: `$add` in overlay attributes `vfs.missing_item` to the overlay patch file.
    let add_overlay = TempDir::new("replace-table-add");
    write_overlay(
        add_overlay.path(),
        "shop_add",
        json!({}),
        &[(
            "patches/data/shops.json",
            "{\n  \"$add\": {\n    \"shop.broken\": { \"name\": \"Broken\", \"items\": [\"item.absent\"] }\n  }\n}\n",
        )],
    );
    let add_patch = add_overlay.path().join("patches/data/shops.json");
    let add_report = validate_packs([base.path(), add_overlay.path()]);
    let add_diag = add_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_item")
        .expect("add missing_item");
    assert_eq!(add_diag.file.as_deref(), Some(add_patch.as_path()));
    assert!(add_diag.line.is_some() && add_diag.column.is_some());

    // Paired case 1: `$replace` on the table root must also locate the record in the overlay patch.
    let replace_overlay = TempDir::new("replace-table-replace");
    write_overlay(
        replace_overlay.path(),
        "shop_replace",
        json!({}),
        &[(
            "patches/data/shops.json",
            "{\n  \"$replace\": {\n    \"shop.broken\": { \"name\": \"Broken\", \"items\": [\"item.absent\"] }\n  }\n}\n",
        )],
    );
    let replace_patch = replace_overlay.path().join("patches/data/shops.json");
    let replace_report = validate_packs([base.path(), replace_overlay.path()]);
    let replace_diag = replace_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_item")
        .expect("replace missing_item");
    assert_eq!(
        replace_diag.file.as_deref(),
        Some(replace_patch.as_path()),
        "$replace patch lost diagnostic file attribution: {replace_diag:?}"
    );
    assert!(replace_diag.line.is_some() && replace_diag.column.is_some());
    assert!(
        replace_diag
            .source_line
            .as_deref()
            .is_some_and(|line| line.contains("item.absent")),
        "{replace_diag:?}"
    );

    // Paired case 2: an unrelated overlay renaming `shop.broken` (even to `"item.absent"`)
    // on top of the `$replace` overlay must not hijack blame from `shop_replace`.
    let rename_overlay = TempDir::new("replace-table-rename");
    write_overlay(
        rename_overlay.path(),
        "shop_rename",
        json!({ "requires": { "synth_base": "*", "shop_replace": "*" } }),
        &[(
            "patches/data/shops.json",
            r#"{"shop.broken": {"name": "item.absent"}}"#,
        )],
    );
    let stacked_report =
        validate_packs([base.path(), replace_overlay.path(), rename_overlay.path()]);
    let stacked_diag = stacked_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_item")
        .expect("stacked missing_item");
    assert_eq!(stacked_diag.file, replace_diag.file);
    assert_eq!(stacked_diag.line, replace_diag.line);
    assert_eq!(stacked_diag.column, replace_diag.column);

    // Paired case 3: record-level `$replace` locates the record in the overlay patch.
    let rec_replace_overlay = TempDir::new("replace-table-record");
    write_overlay(
        rec_replace_overlay.path(),
        "shop_rec_replace",
        json!({}),
        &[(
            "patches/data/shops.json",
            "{\n  \"shop.base\": {\n    \"$replace\": {\n      \"name\": \"Replaced\",\n      \"items\": [\"item.absent\"]\n    }\n  }\n}\n",
        )],
    );
    let rec_replace_patch = rec_replace_overlay.path().join("patches/data/shops.json");
    let rec_report = validate_packs([base.path(), rec_replace_overlay.path()]);
    let rec_diag = rec_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.missing_item")
        .expect("record replace missing_item");
    assert_eq!(rec_diag.file.as_deref(), Some(rec_replace_patch.as_path()));
    assert_eq!(rec_diag.line, Some(5));
}

#[test]
fn depth_128_table_preserves_diagnostic_locations_for_base_and_replace() {
    fn nested_all_of(wrappers: usize, leaf: &str) -> String {
        let mut out = leaf.to_owned();
        for _ in 0..wrappers {
            out = format!(r#"{{"kind":"all_of","conditions":[{out}]}}"#);
        }
        out
    }

    // Base `data/enemy_ai.json` reaches exact JSON depth 128 (`kit_diag::MAX_DEPTH`):
    // `{`(1) -> `"ai.deep":{`(2) -> `"turn_rules":[`(3) -> `{`(4) -> `"condition":`
    // + 62 nested `all_of` objects (each `{` + `[` = 2 levels => 4 + 124 = 128).
    let deep_cond_base = nested_all_of(62, "");
    let base_ai_body = format!(
        "{{\n  \"ai.deep\": {{\n    \"turn_rules\": [\n      {{\"condition\": {deep_cond_base}, \"action\": {{\"kind\": \"wait\"}}}}\n    ]\n  }},\n  \"ai.sibling\": {{\n    \"turn_rules\": [\n      {{\"condition\": {{\"kind\": \"all_of\", \"conditions\": []}}, \"action\": {{\"kind\": \"wait\"}}}}\n    ]\n  }}\n}}\n"
    );
    assert!(
        kit_diag::parse(kit_diag::FileId::SYNTHETIC, &base_ai_body).is_ok(),
        "base depth-128 fixture must pass kit_diag::parse"
    );
    assert!(
        serde_json::from_str::<Value>(&base_ai_body).is_err(),
        "base depth-128 fixture must exceed serde_json default recursion limit"
    );

    let base = TempDir::new("depth128-base");
    write_synth_base_pack(base.path(), 1);
    let base_ai_path = base.path().join("data/enemy_ai.json");
    write_file(&base_ai_path, &base_ai_body);

    let (base_report, base_mount) = validate_and_mount([base.path()]);
    assert_all_files_parsed_once(base_mount.expect("depth128 mount").stack().sources());
    for ai_id in ["ai.deep", "ai.sibling"] {
        let diag = base_report
            .diagnostics
            .iter()
            .find(|d| d.code == "vfs.invalid_enemy_ai" && d.message.contains(ai_id))
            .unwrap_or_else(|| {
                panic!(
                    "expected vfs.invalid_enemy_ai for {ai_id}:\n{}",
                    base_report.format_human()
                )
            });
        assert_eq!(
            diag.file.as_deref(),
            Some(base_ai_path.as_path()),
            "depth-128 table lost file attribution for {ai_id}: {diag:?}"
        );
        assert!(diag.line.is_some() && diag.column.is_some(), "{diag:?}");
        assert!(diag.source_line.is_some(), "{diag:?}");
    }

    // Unrelated overlay patching `ai.sibling.counter_rules` must not hijack `turn_rules`.
    let counter_overlay = TempDir::new("depth128-counter");
    write_overlay(
        counter_overlay.path(),
        "counter_only",
        json!({}),
        &[(
            "patches/data/enemy_ai.json",
            r#"{"ai.sibling": {"counter_rules": [{"condition": {"kind": "always"}, "action": {"kind": "wait"}}]}}"#,
        )],
    );
    let counter_report = validate_packs([base.path(), counter_overlay.path()]);
    let sibling_diag = counter_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.invalid_enemy_ai" && d.message.contains("ai.sibling"))
        .expect("sibling error");
    assert_eq!(sibling_diag.file.as_deref(), Some(base_ai_path.as_path()));
    assert!(sibling_diag.line.is_some() && sibling_diag.column.is_some());

    // Table-root `$replace` at exact JSON depth 128:
    // `{`(1) -> `"$replace":{`(2) -> `"ai.deep":{`(3) -> `"turn_rules":[`(4) -> `{`(5)
    // + 61 nested `all_of` objects (122) + leaf `{"kind":"always"}`(1) => 5 + 122 + 1 = 128.
    let deep_cond_replace = nested_all_of(61, r#"{"kind":"always"}"#);
    let replace_ai_body = format!(
        "{{\n  \"$replace\": {{\n    \"ai.deep\": {{\n      \"turn_rules\": [\n        {{\"condition\": {deep_cond_replace}, \"action\": {{\"kind\": \"wait\"}}}}\n      ]\n    }}\n  }}\n}}\n"
    );
    assert!(
        kit_diag::parse(kit_diag::FileId::SYNTHETIC, &replace_ai_body).is_ok(),
        "replace depth-128 fixture must pass kit_diag::parse"
    );
    assert!(
        serde_json::from_str::<Value>(&replace_ai_body).is_err(),
        "replace depth-128 fixture must exceed serde_json default recursion limit"
    );

    let replace_overlay = TempDir::new("depth128-replace");
    write_overlay(
        replace_overlay.path(),
        "ai_replace_128",
        json!({}),
        &[("patches/data/enemy_ai.json", &replace_ai_body)],
    );
    let replace_ai_path = replace_overlay.path().join("patches/data/enemy_ai.json");
    let replace_report = validate_packs([base.path(), replace_overlay.path()]);
    let replace_diag = replace_report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.invalid_enemy_ai" && d.message.contains("ai.deep"))
        .expect("replace depth-128 ai.deep error");
    assert_eq!(
        replace_diag.file.as_deref(),
        Some(replace_ai_path.as_path()),
        "depth-128 $replace lost file attribution: {replace_diag:?}"
    );
    assert_eq!(replace_diag.line, Some(5));
    assert!(replace_diag.column.is_some() && replace_diag.source_line.is_some());
}
