use super::*;
use pendulum_schema::{TileCopyConfig, TileCopyLayerPatch, TileCopyPatch};

#[test]
fn roundtrips_tile_copy_config_patches_collision_and_disk_export_import() {
    let mut bg2_tiles = vec![TileCell::default(); 16];
    bg2_tiles[0] = TileCell {
        tile: 2,
        ..TileCell::default()
    };
    let mut bg1_tiles = vec![TileCell::default(); 16];
    bg1_tiles[5] = TileCell {
        tile: 3,
        high_priority: true,
        ..TileCell::default()
    };
    let mut collision = vec![false; 16];
    collision[0] = true;

    let map = MapDef {
        id: "copy_room".to_string(),
        name: "Copy Room".to_string(),
        width: 4,
        height: 4,
        tile_size: 16,
        bottom_blank_rows: 0,
        kind: MapKind::Interior,
        era: None,
        mode7: None,
        wind_hazard: None,
        hdma: None,
        tileset: Some("main_tiles".to_string()),
        palette: None,
        music: None,
        script: None,
        tile_animations: Vec::new(),
        tile_copy: Some(TileCopyConfig {
            cell_tiles: 2,
            canvas_width: 6,
            canvas_height: 5,
            crop_origin_x: 1,
            crop_origin_y: 1,
            patches: vec![
                TileCopyPatch {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                    layers: vec![
                        TileCopyLayerPatch {
                            name: "bg1".to_string(),
                            tiles: vec![
                                TileCell {
                                    tile: 11,
                                    palette: 5,
                                    flip_x: true,
                                    flip_y: false,
                                    high_priority: true,
                                },
                                TileCell {
                                    tile: 12,
                                    palette: 2,
                                    flip_x: false,
                                    flip_y: true,
                                    high_priority: false,
                                },
                                TileCell::default(),
                                TileCell {
                                    tile: 14,
                                    palette: 7,
                                    flip_x: true,
                                    flip_y: true,
                                    high_priority: true,
                                },
                            ],
                        },
                        TileCopyLayerPatch {
                            name: "bg2".to_string(),
                            tiles: vec![
                                TileCell {
                                    tile: 19,
                                    palette: 1,
                                    ..TileCell::default()
                                };
                                4
                            ],
                        },
                    ],
                    collision: vec![true, false, false, true],
                },
                TileCopyPatch {
                    x: 4,
                    y: 3,
                    width: 2,
                    height: 1,
                    layers: Vec::new(),
                    collision: vec![true, true, false, false, false, true, true, false],
                },
                TileCopyPatch {
                    x: 3,
                    y: 0,
                    width: 1,
                    height: 1,
                    layers: vec![TileCopyLayerPatch {
                        name: "bg2".to_string(),
                        tiles: vec![
                            TileCell {
                                tile: 6,
                                ..TileCell::default()
                            };
                            4
                        ],
                    }],
                    collision: Vec::new(),
                },
            ],
        }),
        layers: vec![
            MapLayer {
                name: "bg2".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg2_tiles,
            },
            MapLayer {
                name: "bg1".to_string(),
                z_order: 10,
                tileset: Some("bridge_tiles".to_string()),
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: bg1_tiles,
            },
        ],
        collision,
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };

    let tiled = map_def_to_tiled(&map).expect("export map with tile_copy");
    assert!(
        tiled
            .properties
            .iter()
            .any(|p| p.name == "tile_copy_json" && p.value.is_string()),
        "exported tmj must include string tile_copy_json property"
    );
    assert!(
        tiled.tilesets[0].tilecount >= 19,
        "primary tileset tilecount must cover off-screen bg2 patch tiles"
    );
    assert!(
        tiled.tilesets[1].tilecount >= 14,
        "secondary tileset tilecount must cover off-screen bg1 patch tiles"
    );

    let encoded = serde_json::to_string_pretty(&tiled).expect("serialize tmj");
    let decoded: TiledMap = serde_json::from_str(&encoded).expect("deserialize tmj");
    let roundtripped = tiled_to_map_def(&decoded).expect("reimport map with tile_copy");
    assert_eq!(roundtripped, map);

    let mut without_copy = map.clone();
    without_copy.tile_copy = None;
    let tiled_none = map_def_to_tiled(&without_copy).expect("export map without tile_copy");
    assert!(
        tiled_none
            .properties
            .iter()
            .all(|p| p.name != "tile_copy_json"),
        "tile_copy=None must omit tile_copy_json"
    );
    let reimported_none = tiled_to_map_def(&tiled_none).expect("reimport map without copy");
    assert_eq!(reimported_none.tile_copy, None);

    // Disk round-trip with pack tileset PNG rebasing must keep tile_copy intact.
    let root = temp_dir("tile-copy-disk");
    let pack_dir = root.join("pack");
    let tmj_dir = root.join("tmj");
    let out_dir = root.join("maps");
    fs::create_dir_all(pack_dir.join("maps")).unwrap();
    fs::create_dir_all(pack_dir.join("tilesets")).unwrap();
    let (_, _, main_rgba) = atlas::render_palette_atlas_rgba(16, 32, 8, None).unwrap();
    let main_png = atlas::encode_rgba_png(128, 64, &main_rgba).unwrap();
    fs::write(pack_dir.join("tilesets/main_tiles.png"), &main_png).unwrap();

    let src_map = pack_dir.join("maps/copy_room.json");
    let tmj_path = tmj_dir.join("copy_room.tmj");
    let reimported_path = out_dir.join("copy_room.json");
    let cloned_path = out_dir.join("copy_room_clone.json");
    write_json_pretty(&src_map, &map).unwrap();

    export_map_file_to_tmj(&src_map, &tmj_path).expect("export tile_copy map to disk");
    let disk_back = import_tmj_file_to_map(&tmj_path, &reimported_path, None, None)
        .expect("reimport tile_copy map from disk");
    assert_eq!(disk_back, map);

    let cloned = import_tmj_file_to_map(&tmj_path, &cloned_path, Some("copy_room_clone"), None)
        .expect("reimport tile_copy map with id override");
    assert_eq!(cloned.id, "copy_room_clone");
    assert_eq!(cloned.tile_copy, map.tile_copy);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn imports_hand_authored_tile_copy_json_defaults_and_ordinary_tiled_edits() {
    for empty_val in ["", "   "] {
        let empty_tmj = format!(
            r#"{{
              "type": "map",
              "version": "1.10",
              "orientation": "orthogonal",
              "infinite": false,
              "width": 2,
              "height": 2,
              "tilewidth": 16,
              "tileheight": 16,
              "properties": [
                {{ "name": "tile_copy_json", "type": "string", "value": "{empty_val}" }}
              ],
              "layers": []
            }}"#
        );
        let parsed: TiledMap = serde_json::from_str(&empty_tmj).expect("parse empty copy tmj");
        let map = tiled_to_map_def_with_defaults(&parsed, Some("empty_copy"), None)
            .expect("empty tile_copy_json should default to None");
        assert_eq!(map.tile_copy, None);
    }

    let minimal_geom_tmj = r#"{
      "type": "map",
      "version": "1.10",
      "orientation": "orthogonal",
      "infinite": false,
      "width": 2,
      "height": 2,
      "tilewidth": 16,
      "tileheight": 16,
      "properties": [
        {
          "name": "tile_copy_json",
          "type": "string",
          "value": "{\"canvas_width\":4,\"canvas_height\":4}"
        }
      ],
      "layers": []
    }"#;
    let parsed_geom: TiledMap =
        serde_json::from_str(minimal_geom_tmj).expect("parse minimal tile_copy tmj");
    let geom_map = tiled_to_map_def_with_defaults(&parsed_geom, Some("geom_copy"), None)
        .expect("minimal tile_copy_json should apply serde defaults");
    assert_eq!(
        geom_map.tile_copy,
        Some(TileCopyConfig {
            cell_tiles: 1,
            canvas_width: 4,
            canvas_height: 4,
            crop_origin_x: 0,
            crop_origin_y: 0,
            patches: Vec::new(),
        })
    );

    let authored_tmj = r#"{
      "type": "map",
      "version": "1.10",
      "orientation": "orthogonal",
      "infinite": false,
      "width": 2,
      "height": 2,
      "tilewidth": 16,
      "tileheight": 16,
      "properties": [
        {
          "name": "tile_copy_json",
          "type": "string",
          "value": "{\"canvas_width\":6,\"canvas_height\":4,\"patches\":[{\"x\":4,\"y\":0,\"width\":1,\"height\":1,\"layers\":[{\"name\":\"bg1\",\"tiles\":[{\"tile\":9}]}]},{\"x\":5,\"y\":0,\"width\":1,\"height\":1,\"collision\":[true]}]}"
        }
      ],
      "tilesets": [
        { "firstgid": 1, "name": "room_tiles", "tilewidth": 16, "tileheight": 16, "tilecount": 16, "columns": 4 }
      ],
      "layers": [
        {
          "id": 1,
          "name": "VisibleGroup",
          "type": "group",
          "layers": [
            {
              "id": 2,
              "name": "bg1",
              "type": "tilelayer",
              "width": 2,
              "height": 2,
              "encoding": "csv",
              "data": "1, 2,\n0, 3"
            },
            {
              "id": 3,
              "name": "draft_scratch",
              "type": "tilelayer",
              "visible": false,
              "width": 2,
              "height": 2,
              "data": [4, 4, 4, 4]
            }
          ]
        },
        {
          "id": 4,
          "name": "collision",
          "type": "tilelayer",
          "visible": false,
          "width": 2,
          "height": 2,
          "encoding": "csv",
          "data": "0, 1,\n0, 0"
        }
      ]
    }"#;
    let parsed_authored: TiledMap =
        serde_json::from_str(authored_tmj).expect("parse authored tile_copy tmj");
    let authored = tiled_to_map_def_with_defaults(&parsed_authored, Some("authored_copy"), None)
        .expect("import hand-authored tile_copy_json with ordinary Tiled features");
    assert_eq!(authored.layers.len(), 1);
    assert_eq!(authored.layers[0].name, "bg1");
    assert_eq!(authored.layers[0].tiles[0].tile, 1);
    assert_eq!(authored.layers[0].tiles[3].tile, 3);
    assert_eq!(authored.collision, vec![false, true, false, false]);
    assert_eq!(
        authored.tile_copy,
        Some(TileCopyConfig {
            cell_tiles: 1,
            canvas_width: 6,
            canvas_height: 4,
            crop_origin_x: 0,
            crop_origin_y: 0,
            patches: vec![
                TileCopyPatch {
                    x: 4,
                    y: 0,
                    width: 1,
                    height: 1,
                    layers: vec![TileCopyLayerPatch {
                        name: "bg1".to_string(),
                        tiles: vec![TileCell {
                            tile: 9,
                            palette: 0,
                            flip_x: false,
                            flip_y: false,
                            high_priority: false,
                        }],
                    }],
                    collision: Vec::new(),
                },
                TileCopyPatch {
                    x: 5,
                    y: 0,
                    width: 1,
                    height: 1,
                    layers: Vec::new(),
                    collision: vec![true],
                },
            ],
        })
    );
}

#[test]
fn rejects_invalid_duplicate_and_mistyped_tile_copy_properties() {
    let parse_tmj = |json: &str| -> TiledMap {
        serde_json::from_str(json).expect("parse tile_copy negative fixture")
    };

    // 1. Mistyped property values (non-string JSON values).
    for (label, prop_json) in [
        (
            "int",
            r#"{ "name": "tile_copy_json", "type": "int", "value": 42 }"#,
        ),
        (
            "bool",
            r#"{ "name": "tile_copy_json", "type": "bool", "value": true }"#,
        ),
        (
            "object",
            r#"{ "name": "tile_copy_json", "type": "string", "value": {} }"#,
        ),
        (
            "null",
            r#"{ "name": "tile_copy_json", "type": "string", "value": null }"#,
        ),
    ] {
        let tmj = parse_tmj(&format!(
            r#"{{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": [{prop_json}],
              "layers": []
            }}"#
        ));
        let Err(err) = tiled_to_map_def_with_defaults(&tmj, Some("m"), None) else {
            panic!("mistyped tile_copy_json ({label}) must fail");
        };
        assert!(
            matches!(
                err,
                TiledError::InvalidProperty { ref context, ref property, .. }
                    if context == "map" && property == "tile_copy_json"
            ),
            "unexpected error for {label}: {err:?}"
        );
    }

    // 2. Duplicate tile_copy_json properties (both valid and empty strings).
    for (label, props_json) in [
        (
            "valid_dup",
            r#"[
              { "name": "tile_copy_json", "type": "string", "value": "{\"canvas_width\":2,\"canvas_height\":2}" },
              { "name": "tile_copy_json", "type": "string", "value": "{\"canvas_width\":4,\"canvas_height\":4}" }
            ]"#,
        ),
        (
            "empty_dup",
            r#"[
              { "name": "tile_copy_json", "type": "string", "value": "" },
              { "name": "tile_copy_json", "type": "string", "value": "" }
            ]"#,
        ),
    ] {
        let tmj = parse_tmj(&format!(
            r#"{{
              "type": "map", "version": "1.10", "orientation": "orthogonal",
              "infinite": false, "width": 2, "height": 2, "tilewidth": 16, "tileheight": 16,
              "properties": {props_json},
              "layers": []
            }}"#
        ));
        let Err(err) = tiled_to_map_def_with_defaults(&tmj, Some("m"), None) else {
            panic!("duplicate tile_copy_json ({label}) must fail");
        };
        assert!(
            matches!(
                err,
                TiledError::InvalidProperty { ref context, ref property, ref reason }
                    if context == "map"
                        && property == "tile_copy_json"
                        && reason == "duplicate property"
            ),
            "unexpected error for {label}: {err:?}"
        );
    }

    // 3. Malformed JSON or missing/mistyped inner fields.
    for (label, raw) in [
        ("syntax", "{not-json"),
        ("missing_dims", "{}"),
        (
            "bad_field_type",
            r#"{"canvas_width":"wide","canvas_height":4}"#,
        ),
    ] {
        let tmj = TiledMap {
            map_type: default_map_type(),
            version: default_version(),
            tiledversion: default_tiledversion(),
            orientation: default_orientation(),
            renderorder: default_renderorder(),
            compressionlevel: default_compressionlevel(),
            infinite: false,
            width: 2,
            height: 2,
            tilewidth: 16,
            tileheight: 16,
            nextlayerid: 1,
            nextobjectid: 1,
            parallaxoriginx: 0.0,
            parallaxoriginy: 0.0,
            tilesets: Vec::new(),
            layers: Vec::new(),
            properties: vec![prop_str("tile_copy_json", raw)],
        };
        let Err(err) = tiled_to_map_def_with_defaults(&tmj, Some("m"), None) else {
            panic!("malformed tile_copy_json ({label}) must fail");
        };
        assert!(
            matches!(
                err,
                TiledError::InvalidProperty { ref context, ref property, .. }
                    if context == "map" && property == "tile_copy_json"
            ),
            "unexpected error for {label}: {err:?}"
        );
    }

    // 4. Semantically invalid TileCopyConfig values rejected by validate_map_tile_copy.
    let base_map = MapDef {
        id: "bad_copy".to_string(),
        name: "Bad Copy".to_string(),
        width: 2,
        height: 2,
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
        script: None,
        tile_animations: Vec::new(),
        tile_copy: None,
        layers: vec![MapLayer {
            name: "bg1".to_string(),
            z_order: 10,
            tileset: None,
            tileset_bpp: None,
            blend: BlendMode::Normal,
            opacity: 1.0,
            parallax_x: 1.0,
            parallax_y: 1.0,
            overlay: None,
            tiles: vec![TileCell::default(); 4],
        }],
        collision: vec![false; 4],
        spawns: Vec::new(),
        exits: Vec::new(),
        actors: Vec::new(),
    };
    let valid_tmj = map_def_to_tiled(&base_map).unwrap();

    for (label, raw) in [
        (
            "zero_cell_tiles",
            r#"{"cell_tiles":0,"canvas_width":4,"canvas_height":4}"#,
        ),
        (
            "crop_exceeds_canvas",
            r#"{"canvas_width":1,"canvas_height":2}"#,
        ),
        (
            "patch_out_of_bounds",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":3,"y":0,"width":2,"height":1}]}"#,
        ),
        (
            "patch_tiles_length_mismatch",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"layers":[{"name":"bg1","tiles":[]}]}]}"#,
        ),
        (
            "patch_collision_length_mismatch",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"collision":[true,false]}]}"#,
        ),
        (
            "unsupported_patch_layer",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"layers":[{"name":"ground","tiles":[{"tile":1}]}]}]}"#,
        ),
        (
            "missing_patch_layer",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"layers":[{"name":"bg2","tiles":[{"tile":1}]}]}]}"#,
        ),
        (
            "duplicate_patch_layer",
            r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"layers":[{"name":"bg1","tiles":[{"tile":1}]},{"name":"bg1","tiles":[{"tile":2}]}]}]}"#,
        ),
    ] {
        let mut bad = valid_tmj.clone();
        bad.properties.push(prop_str("tile_copy_json", raw));
        let Err(err) = tiled_to_map_def(&bad) else {
            panic!("invalid tile_copy ({label}) must fail");
        };
        assert!(
            matches!(
                err,
                TiledError::MapValidation(ContentError::InvalidTileCopy { .. })
            ),
            "unexpected error for {label}: {err:?}"
        );
    }

    // 5. Hiding a target visual layer in Tiled invalidates tile_copy patches referencing it.
    let mut hidden_target = valid_tmj.clone();
    hidden_target.layers[0].visible = false;
    hidden_target.properties.push(prop_str(
        "tile_copy_json",
        r#"{"canvas_width":4,"canvas_height":4,"patches":[{"x":2,"y":0,"width":1,"height":1,"layers":[{"name":"bg1","tiles":[{"tile":1}]}]}]}"#,
    ));
    assert!(matches!(
        tiled_to_map_def(&hidden_target),
        Err(TiledError::MapValidation(
            ContentError::InvalidTileCopy { .. }
        ))
    ));

    // 6. Exporting an invalid MapDef.tile_copy is rejected up front.
    let mut bad_export = base_map;
    bad_export.tile_copy = Some(TileCopyConfig {
        cell_tiles: 0,
        canvas_width: 4,
        canvas_height: 4,
        crop_origin_x: 0,
        crop_origin_y: 0,
        patches: Vec::new(),
    });
    assert!(matches!(
        map_def_to_tiled(&bad_export),
        Err(TiledError::MapValidation(
            ContentError::InvalidTileCopy { .. }
        ))
    ));

    // 7. File import rejects invalid tile_copy_json without writing output.
    let root = temp_dir("tile-copy-invalid-disk");
    let bad_tmj_path = root.join("bad.tmj");
    let out_map_path = root.join("bad.json");
    let mut bad_disk = valid_tmj;
    bad_disk.properties.push(prop_str(
        "tile_copy_json",
        r#"{"canvas_width":1,"canvas_height":1}"#,
    ));
    write_json_pretty(&bad_tmj_path, &bad_disk).unwrap();
    assert!(matches!(
        import_tmj_file_to_map(&bad_tmj_path, &out_map_path, None, None),
        Err(TiledError::MapValidation(
            ContentError::InvalidTileCopy { .. }
        ))
    ));
    assert!(
        !out_map_path.exists(),
        "failed import must not write output map JSON"
    );
    let _ = fs::remove_dir_all(&root);
}
