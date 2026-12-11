//! Boot (`ContentStack::load_database`) and `validate` refuse the same map
//! exits: a target map or spawn that no mounted pack supplies.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pendulum_core::{ContentError, ContentStack, ScaffoldOptions, scaffold_pack, validate_packs};
use pendulum_schema::{MapDef, MapExit};

/// A scaffolded pack, removed on drop.
struct TempPack(PathBuf);

impl Drop for TempPack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fresh scaffolded total conversion whose one map gets `exit`.
fn pack_with_exit(label: &str, exit: MapExit) -> TempPack {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let dir = TempPack(std::env::temp_dir().join(format!(
        "pendulum-exit-parity-{label}-{}-{nanos}",
        std::process::id()
    )));
    scaffold_pack(
        &dir.0,
        &ScaffoldOptions {
            id: "exit_parity".to_string(),
            name: "Exit Parity".to_string(),
            author: "Tester".to_string(),
            total_conversion: true,
            dependency: None,
            schemas_rel_path: None,
        },
    )
    .expect("scaffold pack");
    let map_path = dir.0.join("maps/opening_clearing.json");
    let mut map: MapDef =
        serde_json::from_str(&fs::read_to_string(&map_path).expect("read map")).expect("map");
    map.exits.push(exit);
    fs::write(
        &map_path,
        serde_json::to_string_pretty(&map).expect("encode map"),
    )
    .expect("write map");
    dir
}

fn exit(target_map: &str, target_spawn: &str) -> MapExit {
    MapExit {
        id: "east_gate".to_string(),
        tile_x: 0,
        tile_y: 0,
        width: 1,
        height: 1,
        target_map: target_map.to_string(),
        target_spawn: target_spawn.to_string(),
    }
}

fn boot(dir: &Path) -> Result<(), ContentError> {
    ContentStack::mount([dir])
        .expect("the pack composes")
        .load_database()
        .map(drop)
}

/// The one error `validate` reports for the pack, in the map file, as
/// `(code, message, suggestion)`.
fn validate_error(dir: &Path) -> (String, String, Option<String>) {
    let report = validate_packs([dir]);
    let errors: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == pendulum_core::DiagnosticSeverity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{}", report.format_human());
    let diag = errors[0];
    assert_eq!(
        diag.file.as_deref(),
        Some(dir.join("maps/opening_clearing.json").as_path())
    );
    (
        diag.code.clone(),
        diag.message.clone(),
        diag.suggestion.clone(),
    )
}

#[test]
fn a_missing_exit_map_fails_boot_and_validate_alike() {
    let pack = pack_with_exit("map", exit("opening_clearin", "start"));
    let err = boot(&pack.0).expect_err("boot refuses a dangling exit map");
    assert!(
        matches!(&err, ContentError::MissingExitMap { map, exit, target }
            if map == "opening_clearing" && exit == "east_gate" && target == "opening_clearin"),
        "{err:?}"
    );
    let (code, message, help) = validate_error(&pack.0);
    assert_eq!(code, "vfs.missing_map");
    assert_eq!(message, err.to_string());
    assert_eq!(help.as_deref(), Some("did you mean `opening_clearing`?"));
}

#[test]
fn a_missing_exit_spawn_fails_boot_and_validate_alike() {
    let pack = pack_with_exit("spawn", exit("opening_clearing", "strat"));
    let err = boot(&pack.0).expect_err("boot refuses a dangling exit spawn");
    assert!(
        matches!(&err, ContentError::MissingExitSpawn { map, exit, target, spawn }
            if map == "opening_clearing" && exit == "east_gate"
                && target == "opening_clearing" && spawn == "strat"),
        "{err:?}"
    );
    let (code, message, help) = validate_error(&pack.0);
    assert_eq!(code, "vfs.missing_spawn");
    assert_eq!(message, err.to_string());
    assert_eq!(help.as_deref(), Some("did you mean `start`?"));
}

#[test]
fn a_resolved_exit_passes_boot_and_validate() {
    let pack = pack_with_exit("ok", exit("opening_clearing", "start"));
    boot(&pack.0).expect("boot accepts an exit to a present spawn");
    let report = validate_packs([&pack.0]);
    assert_eq!(report.error_count(), 0, "{}", report.format_human());
}
