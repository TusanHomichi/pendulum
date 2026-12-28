//! The mod format and load order Pendulum takes from reborn-kit, pinned by
//! fail-closed tests: patch directives, legacy shapes, roots, requirements,
//! precedence, dangling references and save isolation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kit_pack::KitPackErrorKind;
use kit_pack::discovery::open_pack;
use kit_pack::error::PatchErrorKind;
use kit_pack::loader::{LoadOptions, load};
use kit_pack::manifest::PackId;
use kit_pack::resolver::{ModEntry, PlanError, PlanStatus, RowState};
use kit_pack::saves::SaveScope;
use kit_pack::source::DirectorySource;
use pendulum_schema::PendulumExt;
use pendulum_schema::spec::content_spec;
use serde_json::{Value, json};

use super::*;

fn repo_pack(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs")
        .join(name)
}

/// A pack folder in the temp dir, removed on drop.
struct TempPack(PathBuf);

impl TempPack {
    /// A pack with `manifest` (kit fields; `schema_version`, `name` and
    /// `version` filled in) and `files` at their pack paths.
    fn new(id: &str, manifest: Value, files: &[(&str, &str)]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pendulum-kit-{id}-{nanos}"));
        let mut doc = json!({"schema_version": 1, "id": id, "name": id, "version": "0.1.0"});
        for (key, value) in manifest.as_object().expect("manifest object") {
            doc[key] = value.clone();
        }
        write(&dir.join("mod.json"), &doc.to_string());
        for (rel, body) in files {
            write(&dir.join(rel), body);
        }
        Self(dir)
    }

    /// An overlay that requires the sandbox.
    fn overlay(id: &str, files: &[(&str, &str)]) -> Self {
        Self::new(
            id,
            json!({"kind": "overlay", "requires": {"sandbox": "*"}}),
            files,
        )
    }

    /// A copy of the sandbox declared as a `base` root.
    fn sandbox_as_base() -> Self {
        let pack = Self::new("base", json!({"kind": "base"}), &[]);
        copy_tree(&repo_pack("sandbox"), &pack.0);
        let mut manifest: Value =
            serde_json::from_str(&fs::read_to_string(pack.0.join("mod.json")).unwrap()).unwrap();
        manifest["id"] = json!("base");
        manifest["kind"] = json!("base");
        write(&pack.0.join("mod.json"), &manifest.to_string());
        pack
    }
}

impl Drop for TempPack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl AsRef<Path> for TempPack {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).unwrap();
    fs::write(path, body).unwrap();
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn mount_sandbox_with(packs: &[&TempPack]) -> Result<ContentStack, ContentError> {
    let sandbox = repo_pack("sandbox");
    let mut dirs: Vec<&Path> = vec![&sandbox];
    dirs.extend(packs.iter().map(|p| p.0.as_path()));
    ContentStack::mount(dirs)
}

/// The kit finding a mount refused with, and its rendered report.
fn pack_finding(result: Result<ContentStack, ContentError>) -> (KitPackErrorKind, String) {
    match result {
        Err(ContentError::Pack { findings, rendered }) => {
            assert_eq!(findings.len(), 1, "{rendered}");
            ((*findings[0].error.kind).clone(), rendered)
        }
        Err(other) => panic!("expected a pack finding, got {other:?}"),
        Ok(_) => panic!("expected the mount to be refused"),
    }
}

fn load_order_refusal(result: Result<ContentStack, ContentError>) -> Box<ResolvedPlan> {
    match result {
        Err(ContentError::LoadOrder { plan, .. }) => plan,
        Err(other) => panic!("expected a load-order refusal, got {other:?}"),
        Ok(_) => panic!("expected the mount to be refused"),
    }
}

#[test]
fn delete_removes_a_base_record() {
    let overlay = TempPack::overlay(
        "drop-brass-key",
        &[(
            "patches/data/items.json",
            r#"{"$delete": ["item.brass_key"]}"#,
        )],
    );
    let db = mount_sandbox_with(&[&overlay])
        .expect("mount")
        .load_database()
        .expect("load");
    assert!(!db.items.contains_key("item.brass_key"));
    assert!(db.items.contains_key("item.tonic"));
}

#[test]
fn editing_an_unknown_id_without_add_fails_with_the_id() {
    let overlay = TempPack::overlay(
        "typo",
        &[("patches/data/items.json", r#"{"item.tonik": {"price": 1}}"#)],
    );
    let (kind, rendered) = pack_finding(mount_sandbox_with(&[&overlay]));
    assert!(
        matches!(kind, KitPackErrorKind::Patch(PatchErrorKind::UnknownKey)),
        "{rendered}"
    );
    assert!(rendered.contains("item.tonik"), "{rendered}");
    assert!(rendered.contains("patches/data/items.json"), "{rendered}");
}

#[test]
fn add_over_an_existing_id_fails() {
    let overlay = TempPack::overlay(
        "dup",
        &[(
            "patches/data/items.json",
            r#"{"$add": {"item.tonic": {"name": "Tonic", "kind": "consumable", "price": 1, "power": 1, "description": "again"}}}"#,
        )],
    );
    let (kind, rendered) = pack_finding(mount_sandbox_with(&[&overlay]));
    assert!(
        matches!(
            kind,
            KitPackErrorKind::Patch(PatchErrorKind::AddExisting { .. })
        ),
        "{rendered}"
    );
    assert!(rendered.contains("item.tonic"), "{rendered}");
}

#[test]
fn legacy_underscore_delete_fails_closed() {
    let overlay = TempPack::overlay(
        "legacy-tombstone",
        &[(
            "patches/data/items.json",
            r#"{"item.tonic": {"_delete": true}}"#,
        )],
    );
    let (kind, rendered) = pack_finding(mount_sandbox_with(&[&overlay]));
    assert!(
        matches!(kind, KitPackErrorKind::Patch(PatchErrorKind::UnknownField(ref f)) if f == "_delete"),
        "{rendered}"
    );
}

#[test]
fn legacy_pack_json_folder_fails_closed() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pendulum-kit-legacy-{nanos}"));
    write(
        &dir.join("pack.json"),
        r#"{"id": "old", "name": "Old", "version": "0.1.0", "author": "Test"}"#,
    );
    let err = ContentStack::mount([repo_pack("sandbox"), dir.clone()]).expect_err("legacy");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        matches!(&err, ContentError::Open { error, .. }
            if matches!(*error.kind, KitPackErrorKind::LegacyManifest { .. })),
        "{err:?}"
    );
}

#[test]
fn total_conversion_replaces_the_root() {
    let stack = ContentStack::mount([repo_pack("sandbox"), repo_pack("template")]).expect("mount");
    let ids: Vec<&str> = stack
        .packs()
        .iter()
        .map(|p| p.manifest.id.as_str())
        .collect();
    assert_eq!(ids, ["template"]);
    let db = stack.load_database().expect("load");
    assert!(!db.maps.contains_key("clockwork_square"));
    assert_eq!(db.entry_map, "starlight_clearing");
}

#[test]
fn a_missing_requirement_is_refused_with_the_plan() {
    let overlay = TempPack::new(
        "needs-absent",
        json!({"kind": "overlay", "requires": {"absent": "*"}}),
        &[],
    );
    let plan = load_order_refusal(mount_sandbox_with(&[&overlay]));
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert_eq!(plan.missing.len(), 1);
    assert_eq!(plan.missing[0].dependency.as_str(), "absent");
}

#[test]
fn a_requirement_listed_after_its_dependent_is_refused_with_a_fix() {
    let first = TempPack::overlay("first", &[]);
    let second = TempPack::new(
        "second",
        json!({"kind": "overlay", "requires": {"first": "*"}}),
        &[],
    );
    let plan = load_order_refusal(mount_sandbox_with(&[&second, &first]));
    assert_eq!(plan.status, PlanStatus::NeedsReorder);
    let suggested: Vec<&str> = plan
        .suggestion
        .as_ref()
        .expect("suggestion")
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(suggested, ["first", "second"]);
}

fn price_patch(id: &str, price: u32, manifest: Value) -> TempPack {
    let body = format!(r#"{{"item.tonic": {{"price": {price}}}}}"#);
    TempPack::new(id, manifest, &[("patches/data/items.json", &body)])
}

#[test]
fn the_later_of_two_ordered_overlays_wins() {
    let early = price_patch(
        "early",
        5,
        json!({"kind": "overlay", "requires": {"sandbox": "*"}}),
    );
    let late = price_patch(
        "late",
        7,
        json!({"kind": "overlay", "requires": {"sandbox": "*"}, "load_after": ["early"]}),
    );
    let db = mount_sandbox_with(&[&early, &late])
        .expect("mount")
        .load_database()
        .expect("load");
    assert_eq!(db.items["item.tonic"].price, 7);
}

#[test]
fn two_unordered_overlays_writing_one_field_conflict() {
    let one = price_patch(
        "one",
        5,
        json!({"kind": "overlay", "requires": {"sandbox": "*"}}),
    );
    let two = price_patch(
        "two",
        7,
        json!({"kind": "overlay", "requires": {"sandbox": "*"}}),
    );
    let (kind, rendered) = pack_finding(mount_sandbox_with(&[&one, &two]));
    assert!(
        matches!(kind, KitPackErrorKind::Conflict { .. }),
        "{rendered}"
    );
}

/// Two overlays replacing one asset (a script here) follow the field rule:
/// identical bytes are redundant, a pack ordered after the other wins, and
/// two unordered packs with different bytes are refused.
#[test]
fn two_unordered_overlays_replacing_one_asset_conflict() {
    const SCRIPT: &str = "assets/scripts/clockwork_square.script";
    let base = fs::read_to_string(repo_pack("sandbox").join("scripts/clockwork_square.script"))
        .expect("read sandbox script");
    let one_text = format!("{base}\n// one\n");
    let two_text = format!("{base}\n// two\n");
    let one = TempPack::overlay("one", &[(SCRIPT, &one_text)]);
    let two = TempPack::overlay("two", &[(SCRIPT, &two_text)]);
    let (kind, rendered) = pack_finding(mount_sandbox_with(&[&one, &two]));
    assert!(
        matches!(&kind, KitPackErrorKind::AssetConflict(c)
            if c.path.as_str() == "scripts/clockwork_square.script"),
        "{rendered}"
    );
    let report = crate::validate_packs([repo_pack("sandbox"), one.0.clone(), two.0.clone()]);
    assert!(
        report.diagnostics.iter().any(|d| d.code == "vfs.conflict"),
        "{}",
        report.format_human()
    );

    let same = TempPack::overlay("same", &[(SCRIPT, &one_text)]);
    mount_sandbox_with(&[&one, &same]).expect("identical bytes are redundant");

    let late = TempPack::new(
        "late",
        json!({"kind": "overlay", "requires": {"sandbox": "*"}, "load_after": ["one"]}),
        &[(SCRIPT, &two_text)],
    );
    let stack = mount_sandbox_with(&[&one, &late]).expect("ordered overlays mount");
    assert_eq!(
        stack.resolve_file("scripts/clockwork_square.script"),
        Some(late.0.join(SCRIPT))
    );
}

#[test]
fn a_dangling_reference_in_a_patched_family_member_fails_closed() {
    let overlay = TempPack::overlay(
        "bad-era",
        &[(
            "patches/maps/clockwork_square.json",
            r#"{"era": "era.nope"}"#,
        )],
    );
    let err = mount_sandbox_with(&[&overlay])
        .expect("mount")
        .load_database()
        .expect_err("dangling era");
    assert!(
        matches!(&err, ContentError::UnknownMapEra { map, era }
            if map == "clockwork_square" && era == "era.nope"),
        "{err:?}"
    );
}

#[test]
fn dialogue_records_are_added_in_a_new_member_file() {
    let overlay = TempPack::overlay(
        "more-lines",
        &[(
            "patches/data/dialogue/more_lines.json",
            r#"{"$add": {"more_lines.hello": {"lines": ["Hello."]}}}"#,
        )],
    );
    let db = mount_sandbox_with(&[&overlay])
        .expect("mount")
        .load_database()
        .expect("load");
    assert_eq!(db.dialogue["more_lines.hello"].lines, ["Hello."]);
}

#[test]
fn saves_isolate_for_content_mods_and_added_members_but_not_art() {
    let saves = Path::new("saves");
    let base = TempPack::sandbox_as_base();
    let mount = |packs: &[&TempPack]| {
        let mut dirs: Vec<&Path> = vec![&base.0];
        dirs.extend(packs.iter().map(|p| p.0.as_path()));
        ContentStack::mount(dirs).expect("mount")
    };
    let base_overlay = |id: &str, files: &[(&str, &str)]| {
        TempPack::new(
            id,
            json!({"kind": "overlay", "requires": {"base": "*"}}),
            files,
        )
    };

    let vanilla = mount(&[]);
    assert_eq!(vanilla.save_plan().scope, SaveScope::Vanilla);
    assert_eq!(vanilla.save_dir(saves), saves);

    let art = base_overlay("new-cursor", &[("assets/audio/sfx/cursor.wav", "RIFF")]);
    let stack = mount(&[&art]);
    let plan = stack.save_plan();
    assert_eq!(plan.scope, SaveScope::Vanilla);
    assert_eq!(plan.art_only.len(), 1);

    let content = base_overlay(
        "cheap-tonic",
        &[("patches/data/items.json", r#"{"item.tonic": {"price": 1}}"#)],
    );
    assert_eq!(
        mount(&[&content]).save_dir(saves),
        saves.join("mods").join("cheap-tonic")
    );

    let added = base_overlay(
        "extra-palette",
        &[(
            "patches/palettes/extra.json",
            r#"{"id": "extra", "colors": []}"#,
        )],
    );
    assert_eq!(
        mount(&[&added]).save_plan().scope,
        SaveScope::Profile {
            slug: "extra-palette".into()
        }
    );

    let script = base_overlay(
        "new-script",
        &[(
            "assets/scripts/clockwork_square.script",
            "handler activate(\"clockmaker\") {\n  say(\"clockmaker.again\")\n}\n",
        )],
    );
    assert_eq!(
        mount(&[&art, &script]).save_plan().scope,
        SaveScope::Profile {
            slug: "new-script".into()
        }
    );

    let sandbox = ContentStack::mount([repo_pack("sandbox")]).expect("mount sandbox");
    assert_eq!(sandbox.save_dir(saves), saves.join("mods").join("sandbox"));
}

/// A scanned packs folder holding two folders with one id refuses the list,
/// overlays and roots alike: no folder silently shadows another.
#[test]
fn two_folders_with_one_id_are_refused() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let packs_dir = std::env::temp_dir().join(format!("pendulum-kit-dup-{nanos}"));
    let overlay = json!({"schema_version": 1, "id": "dup", "name": "dup", "version": "0.1.0",
        "kind": "overlay", "requires": {"sandbox": "*"}});
    write(&packs_dir.join("one/mod.json"), &overlay.to_string());
    write(&packs_dir.join("two/mod.json"), &overlay.to_string());
    let sandbox = repo_pack("sandbox");

    let set = PackSet::scan(&packs_dir, std::slice::from_ref(&sandbox));
    let plan = set.plan(None, &[]);
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert!(
        describe_plan(&plan).contains("declare the id `dup`"),
        "{plan:?}"
    );

    fs::remove_dir_all(packs_dir.join("one")).unwrap();
    fs::remove_dir_all(packs_dir.join("two")).unwrap();
    let copy = packs_dir.join("sandbox-copy");
    fs::create_dir_all(&copy).unwrap();
    copy_tree(&sandbox, &copy);
    let set = PackSet::scan(&packs_dir, std::slice::from_ref(&sandbox));
    let plan = set.plan(None, &[]);
    let _ = fs::remove_dir_all(&packs_dir);
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert!(
        describe_plan(&plan).contains("declare the id `sandbox`"),
        "{plan:?}"
    );
}

#[test]
fn nested_documents_under_flat_folders_are_refused_in_roots_and_overlays() {
    let valid_map = fs::read_to_string(repo_pack("sandbox").join("maps/clockwork_square.json"))
        .expect("read sandbox map");
    let root_cases: [(&str, String); 6] = [
        (
            "data/dialogue/sub/x.json",
            r#"{"dlg.sub.1": {"speaker": "Guide", "lines": ["hello"]}}"#.to_owned(),
        ),
        (
            "data/dialogue/sub/notes.json",
            r#"{"note": "x"}"#.to_owned(),
        ),
        ("maps/notes/x.json", r#"{"note": "x"}"#.to_owned()),
        ("maps/old/copy.json", valid_map.clone()),
        (
            "palettes/sub/p.json",
            r#"{"id": "sub", "colors": []}"#.to_owned(),
        ),
        (
            "sprites/sub/s.anim.json",
            r#"{"id": "sub", "sheet": "sprites/hero.png"}"#.to_owned(),
        ),
    ];
    for (rel, body) in &root_cases {
        let root = TempPack::sandbox_as_base();
        write(&root.0.join(rel), body);
        match ContentStack::mount([&root]) {
            Err(ContentError::NestedDocuments { files }) => {
                assert!(
                    files.iter().any(|(file, _)| file == &root.0.join(rel)),
                    "{files:?}"
                );
            }
            other => panic!("expected NestedDocuments for root {rel}, got {other:?}"),
        }
        let report = crate::validate_packs([&root]);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "vfs.layout" && d.file.as_deref() == Some(&root.0.join(rel))),
            "expected vfs.layout diagnostic for root {rel}, got {report:?}"
        );
        drop(root);
    }

    let overlay_cases: [(&str, String); 2] = [
        ("patches/maps/sub/x.json", valid_map),
        (
            "patches/data/dialogue/sub/x.json",
            r#"{"$add": {"dlg.sub.1": {"speaker": "Guide", "lines": ["hello"]}}}"#.to_owned(),
        ),
    ];
    for (rel, body) in &overlay_cases {
        let overlay = TempPack::overlay("nested-overlay", &[(rel, body)]);
        match mount_sandbox_with(&[&overlay]) {
            Err(ContentError::NestedDocuments { files }) => {
                assert!(
                    files.iter().any(|(file, _)| file == &overlay.0.join(rel)),
                    "{files:?}"
                );
            }
            other => panic!("expected NestedDocuments for overlay {rel}, got {other:?}"),
        }
        let sandbox = repo_pack("sandbox");
        let report = crate::validate_packs([&sandbox, &overlay.0]);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "vfs.layout" && d.file.as_deref() == Some(&overlay.0.join(rel))),
            "expected vfs.layout diagnostic for overlay {rel}, got {report:?}"
        );
    }
}

/// `family_docs` refuses a member below a family's directory on its own,
/// whatever mounted the content (`PackSet` refuses such files first).
#[test]
fn family_docs_refuses_a_nested_member() {
    let root = TempPack::sandbox_as_base();
    let valid_map = fs::read_to_string(root.0.join("maps/clockwork_square.json")).unwrap();
    write(&root.0.join("maps/old/copy.json"), &valid_map);
    let mut sources = SourceMap::default();
    let pack = open_pack::<PendulumExt>(Arc::new(DirectorySource::new(&root.0)), &mut sources)
        .expect("open pack");
    let content = load(
        &content_spec(),
        &[&pack],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_or_else(|report| panic!("{}", report.render(&sources)));
    assert!(
        content
            .doc_names()
            .any(|(name, _)| name == "maps/old/copy.json"),
        "the kit composes the nested file as a family member"
    );
    match family_docs::<MapDef>(&content, "maps") {
        Err(ContentError::Decode { doc, message }) => {
            assert_eq!(doc, "maps/old/copy.json");
            assert!(message.contains("nested member under 'maps/'"), "{message}");
        }
        other => panic!("expected a nested-member decode error, got {other:?}"),
    }
}

/// A pack kept outside the packs folder whose `mod.json` breaks is isolated
/// like one inside it: the player's entry for the id it claims keeps its
/// flag and place, so fixing the pack restores it.
#[test]
fn a_broken_pack_kept_elsewhere_keeps_its_saved_entry() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let packs_dir = TempPack(std::env::temp_dir().join(format!("pendulum-kit-elsewhere-{nanos}")));
    fs::create_dir_all(&packs_dir.0).unwrap();
    let elsewhere = TempPack::overlay("kept_elsewhere", &[]);
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(elsewhere.0.join("mod.json")).unwrap()).unwrap();
    manifest["unknown_member"] = json!(true);
    write(&elsewhere.0.join("mod.json"), &manifest.to_string());
    let sandbox = repo_pack("sandbox");

    let set = PackSet::scan(&packs_dir.0, &[sandbox, elsewhere.0.clone()]);
    assert_eq!(set.invalid().len(), 1, "{set:?}");
    assert_eq!(
        set.invalid()[0].id.as_ref().map(|id| id.as_str()),
        Some("kept_elsewhere")
    );
    let entries = vec![ModEntry {
        id: PackId::new("kept_elsewhere").unwrap(),
        enabled: true,
    }];
    let plan = set.plan(None, &entries);
    assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
    assert_eq!(plan.entries, entries);
    assert!(
        plan.load_order
            .iter()
            .all(|id| id.as_str() != "kept_elsewhere"),
        "{plan:?}"
    );
}

#[test]
fn broken_copies_show_the_players_setting_but_never_load() {
    let source = TempPack::new(
        "broken",
        json!({"kind":"overlay","unknown_member":true}),
        &[],
    );
    let folder = source.0.join("mods");
    let copy = folder.join("second");
    write(
        &copy.join("mod.json"),
        &fs::read_to_string(source.0.join("mod.json")).unwrap(),
    );
    // Discovery sees one copy outside the ordinary folder and the second
    // both as an explicit path and in that folder. Each needs its own row.
    let set = PackSet::scan(
        &folder,
        &[repo_pack("sandbox"), source.0.clone(), copy.clone()],
    );
    assert_eq!(set.invalid().len(), 2, "{set:?}");
    let id = PackId::new("broken").unwrap();
    for saved in [Some(true), Some(false), None] {
        let entries: Vec<_> = saved
            .into_iter()
            .map(|enabled| ModEntry {
                id: id.clone(),
                enabled,
            })
            .collect();
        let plan = set.plan(None, &entries);
        assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
        assert_eq!(plan.entries, entries);
        assert!(!plan.load_order.contains(&id));
        let broken: Vec<_> = plan
            .rows
            .iter()
            .filter(|row| row.state == RowState::Invalid)
            .collect();
        assert_eq!(broken.len(), 2, "{plan:?}");
        for path in [&source.0, &copy] {
            assert!(
                broken.iter().any(|row| Path::new(&row.source) == path),
                "{path:?}: {broken:?}"
            );
        }
        for row in broken {
            assert_eq!(row.id.as_ref(), Some(&id));
            assert_eq!(row.enabled, saved.unwrap_or(false), "{saved:?}: {row:?}");
        }
    }
}

/// A total conversion newly found in the packs folder is listed but left
/// disabled: enabling it replaces the root, so only the player does, and
/// the notice says so.
#[test]
fn a_new_total_conversion_is_found_disabled() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let packs_dir = TempPack(std::env::temp_dir().join(format!("pendulum-kit-new-tc-{nanos}")));
    let template = packs_dir.0.join("template");
    fs::create_dir_all(&template).unwrap();
    copy_tree(&repo_pack("template"), &template);

    let set = PackSet::scan(&packs_dir.0, &[repo_pack("sandbox")]);
    let plan = set.plan(None, &[]);
    assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
    assert_eq!(plan.root.as_ref().map(|id| id.as_str()), Some("sandbox"));
    let ids: Vec<&str> = plan.load_order.iter().map(|id| id.as_str()).collect();
    assert_eq!(ids, ["sandbox"]);
    assert_eq!(
        plan.entries,
        [ModEntry {
            id: PackId::new("template").unwrap(),
            enabled: false,
        }]
    );
    let notice = describe_adjustments(&plan).expect("a notice names the new pack");
    assert!(
        notice.contains("left disabled") && notice.contains("template"),
        "{notice}"
    );
}

#[test]
fn incomplete_scan_persists_the_same_order_that_actually_loaded() {
    let first = TempPack::overlay("first", &[]);
    let second = TempPack::new(
        "second",
        json!({"kind": "overlay", "requires": {"first": "*"}}),
        &[],
    );
    let entry = |name, enabled| ModEntry {
        id: PackId::new(name).unwrap(),
        enabled,
    };
    let saved = vec![entry("offline", false), entry("second", true)];
    let extras = [repo_pack("sandbox"), first.0.clone(), second.0.clone()];
    // A non-directory guarantees an incomplete folder scan on every host.
    // The two readable packs were found through separate explicit paths.
    let set = PackSet::scan(&first.0.join("mod.json"), &extras);
    let plan = set.plan(None, &saved);
    assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
    let mounted: Vec<_> = plan.load_order.iter().map(PackId::as_str).collect();
    assert_eq!(mounted, ["sandbox", "first", "second"]);
    let persisted = &plan.entries;
    assert_eq!(
        persisted,
        &[
            entry("offline", false),
            entry("first", true),
            entry("second", true)
        ]
    );
    let notice = describe_adjustments(&plan).expect("incomplete scan notice");
    assert!(
        notice.contains("offline") && !notice.contains("dropped"),
        "{notice}"
    );

    // Reopen the list when the missing pack returns. It must stay disabled,
    // and the newly found dependency must still precede its dependent.
    let offline = TempPack::overlay("offline", &[]);
    let set = PackSet::scan(
        &offline.0.join("missing"),
        &[
            extras[0].clone(),
            first.0.clone(),
            second.0.clone(),
            offline.0.clone(),
        ],
    );
    let recovered = set.plan(None, persisted);
    assert!(set.incomplete().is_none());
    assert_eq!(recovered.status, PlanStatus::Ready, "{recovered:?}");
    assert_eq!(recovered.load_order, plan.load_order);
    assert_eq!(&recovered.entries, persisted);
    assert!(describe_adjustments(&recovered).is_none());
}

#[test]
fn pack_set_scan_records_unreadable_packs_dir_as_invalid() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let dir = TempPack(std::env::temp_dir().join(format!("pendulum-kit-scan-{nanos}")));
    fs::create_dir_all(&dir.0).unwrap();
    let sandbox = repo_pack("sandbox");

    let missing_set = PackSet::scan(
        &dir.0.join("missing"),
        &[sandbox.clone(), dir.0.join("base-not-imported")],
    );
    assert!(missing_set.invalid().is_empty(), "{missing_set:?}");
    assert_eq!(missing_set.incomplete(), None);

    let not_a_dir = dir.0.join("packs-file");
    fs::write(&not_a_dir, b"not a directory").unwrap();
    let broken_set = PackSet::scan(&not_a_dir, std::slice::from_ref(&sandbox));
    assert_eq!(broken_set.invalid().len(), 1, "{broken_set:?}");
    assert_eq!(
        broken_set.incomplete(),
        Some(format!("could not read {}", not_a_dir.display()))
    );
    // The kit isolates what fails to open: the root still loads, the player
    // is told which place could not be read, and saved mod entries stay intact.
    let saved = vec![
        ModEntry {
            id: PackId::new("addon_b").unwrap(),
            enabled: false,
        },
        ModEntry {
            id: PackId::new("addon_a").unwrap(),
            enabled: true,
        },
    ];
    let plan = broken_set.plan(None, &saved);
    assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
    assert_eq!(plan.root.as_ref().map(|id| id.as_str()), Some("sandbox"));
    assert_eq!(plan.invalid.len(), 1, "{plan:?}");
    assert!(has_unreadable_packs(&plan), "{plan:?}");
    assert_eq!(plan.entries, saved);
    let notice = describe_adjustments(&plan).expect("a notice names the skipped place");
    assert!(
        notice.contains(&format!(
            "{} could not be read and was skipped",
            not_a_dir.display()
        )) && notice.contains("kept until unreadable packs can be read")
            && !notice.contains("dropped"),
        "{notice}"
    );
}

#[cfg(unix)]
#[test]
fn unreadable_manifest_keeps_entries_while_malformed_and_symlink_drop() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct ChmodGuard {
        path: PathBuf,
        mode: u32,
    }
    impl Drop for ChmodGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode));
        }
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let packs_dir = TempPack(std::env::temp_dir().join(format!("pendulum-kit-mod-{nanos}")));
    let mod_dir = packs_dir.0.join("addon_a");
    let manifest_path = mod_dir.join("mod.json");
    write(
        &manifest_path,
        r#"{"schema_version":1,"id":"addon_a","name":"Addon A","version":"0.1.0","kind":"overlay"}"#,
    );
    let sandbox = repo_pack("sandbox");
    let saved = vec![ModEntry {
        id: PackId::new("addon_a").unwrap(),
        enabled: true,
    }];

    // 1. Unreadable `mod.json` (I/O error) keeps saved entry and avoids "dropped" contradiction.
    let orig_mode = fs::metadata(&manifest_path).unwrap().permissions().mode();
    let guard = ChmodGuard {
        path: manifest_path.clone(),
        mode: orig_mode,
    };
    fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&manifest_path).is_ok() {
        return;
    }
    let set = PackSet::scan(&packs_dir.0, std::slice::from_ref(&sandbox));
    assert_eq!(
        set.incomplete(),
        Some(format!("could not read {}", mod_dir.display()))
    );
    let plan = set.plan(None, &saved);
    assert!(has_unreadable_packs(&plan), "{plan:?}");
    assert_eq!(plan.entries, saved);
    let notice = describe_adjustments(&plan).expect("notice");
    assert!(
        notice.contains("could not be read and was skipped")
            && notice.contains("kept until unreadable packs can be read")
            && !notice.contains("dropped"),
        "{notice}"
    );
    drop(guard);

    // 2. Malformed JSON `mod.json` is not an I/O error: declared drop still applies.
    write(&manifest_path, "{broken json");
    let set_bad = PackSet::scan(&packs_dir.0, std::slice::from_ref(&sandbox));
    assert_eq!(set_bad.incomplete(), None);
    let plan_bad = set_bad.plan(None, &saved);
    assert!(!has_unreadable_packs(&plan_bad), "{plan_bad:?}");
    assert!(plan_bad.entries.is_empty());
    let notice_bad = describe_adjustments(&plan_bad).expect("notice");
    assert!(
        notice_bad.contains("is not a valid pack and was skipped")
            && notice_bad.contains("mod list entries with no pack were dropped: addon_a")
            && !notice_bad.contains("could not be read"),
        "{notice_bad}"
    );

    // 3. Symlink `mod.json` (`SourceErrorKind::Symlink`) is also not treated as unreadable I/O.
    fs::remove_file(&manifest_path).unwrap();
    let real = packs_dir.0.join("real_manifest.json");
    write(
        &real,
        r#"{"schema_version":1,"id":"addon_a","name":"Addon A","version":"0.1.0","kind":"overlay"}"#,
    );
    symlink(&real, &manifest_path).unwrap();
    let set_sym = PackSet::scan(&packs_dir.0, std::slice::from_ref(&sandbox));
    assert_eq!(set_sym.incomplete(), None);
    let plan_sym = set_sym.plan(None, &saved);
    assert!(!has_unreadable_packs(&plan_sym), "{plan_sym:?}");
    let notice_sym = describe_adjustments(&plan_sym).expect("notice");
    assert!(
        notice_sym.contains("is not a valid pack and was skipped")
            && !notice_sym.contains("could not be read"),
        "{notice_sym}"
    );

    // 4. A dangling `mod.json` symlink is refused as a symlink too, not read as I/O.
    fs::remove_file(&real).unwrap();
    let set_dangling = PackSet::scan(&packs_dir.0, std::slice::from_ref(&sandbox));
    assert_eq!(set_dangling.incomplete(), None, "{set_dangling:?}");
    assert!(!has_unreadable_packs(&set_dangling.plan(None, &saved)));
}

/// A pack folder this user cannot enter, a pack symlink whose target is
/// gone, and a folder named by path (a root or `--pack`) behind a folder
/// this user cannot enter all leave the scan without a pack's id, so it is
/// incomplete.
#[cfg(unix)]
#[test]
fn pack_set_scan_is_incomplete_while_a_pack_cannot_be_reached() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let root = TempPack(std::env::temp_dir().join(format!("pendulum-kit-reach-{nanos}")));
    let packs = root.0.join("packs");
    let manifest = |id: &str| {
        format!(
            r#"{{"schema_version":1,"id":"{id}","name":"{id}","version":"0.1.0","kind":"overlay"}}"#
        )
    };
    write(&packs.join("addon_a/mod.json"), &manifest("addon_a"));
    let named = root.0.join("vault/named");
    write(&named.join("mod.json"), &manifest("named"));
    let sandbox = repo_pack("sandbox");
    let scan = || PackSet::scan(&packs, &[sandbox.clone(), named.clone()]);
    assert_eq!(scan().incomplete(), None);

    let set_mode = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(&packs.join("addon_a"), 0o000);
    let privileged = fs::metadata(packs.join("addon_a/mod.json")).is_ok();
    let pack_folder = scan().incomplete();
    set_mode(&packs.join("addon_a"), 0o755);
    set_mode(&root.0.join("vault"), 0o000);
    let behind_folder = scan().incomplete();
    set_mode(&root.0.join("vault"), 0o755);
    if !privileged {
        let addon_a = packs.join("addon_a");
        assert_eq!(
            pack_folder,
            Some(format!("could not read {}", addon_a.display()))
        );
        assert_eq!(
            behind_folder,
            Some(format!("could not read {}", named.display()))
        );
    }

    fs::rename(packs.join("addon_a"), root.0.join("away")).unwrap();
    symlink(root.0.join("away-and-gone"), packs.join("addon_a")).unwrap();
    assert_eq!(
        scan().incomplete(),
        Some(format!(
            "could not read {}",
            packs.join("addon_a").display()
        ))
    );
}

#[test]
fn diagnostics_use_the_checked_manifest_and_map_after_disk_changes() {
    let pack = TempPack::sandbox_as_base();
    let manifest = pack.0.join("mod.json");
    let map = pack.0.join("maps/clockwork_square.json");
    for (path, pointer, missing) in [
        (&manifest, "/game/pendulum/entry_spawn", "absent_spawn"),
        (&map, "/exits/0/target_map", "absent_map"),
    ] {
        let mut value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        *value.pointer_mut(pointer).unwrap() = json!(missing);
        write(path, &serde_json::to_string_pretty(&value).unwrap());
    }
    let packs = PackSet::open_dirs([&pack.0]).unwrap();
    let plan = packs.plan_in_order();
    let stack = packs.check(&plan).unwrap();
    let findings = || {
        let mut diags = Vec::new();
        assert!(crate::validate::validate_rules(&stack, &mut diags, false).is_none());
        diags
    };
    let original = findings();
    for (file, code, missing) in [
        (&manifest, "vfs.missing_entry_spawn", "absent_spawn"),
        (&map, "vfs.missing_map", "absent_map"),
    ] {
        let issue = original.iter().find(|diag| diag.code == code).unwrap();
        assert_eq!(issue.file.as_ref(), Some(file));
        assert!(issue.line.is_some_and(|line| line > 1));
        assert!(issue.column.is_some());
        assert!(
            issue
                .source_line
                .as_ref()
                .is_some_and(|s| s.contains(missing))
        );
    }
    write(&manifest, "{}");
    fs::remove_file(map).unwrap();
    assert_eq!(findings(), original);
}

#[test]
fn asset_candidate_and_directory_queries_delegate_to_kit_content() {
    let root = TempPack::sandbox_as_base();
    write(&root.0.join("audio/music/theme.ogg"), "root-ogg");
    write(&root.0.join("audio/music/theme.wav"), "root-wav");
    write(&root.0.join("scripts/nested/ignored.script"), "// nested");

    let ov1 = TempPack::new(
        "ov1",
        json!({"kind": "overlay", "requires": {"base": "*"}}),
        &[("assets/audio/music/theme.wav", "ov1-wav")],
    );
    let ov2 = TempPack::new(
        "ov2",
        json!({"kind": "overlay", "requires": {"base": "*"}, "load_after": ["ov1"]}),
        &[
            ("assets/audio/music/theme.ogg", "ov2-ogg"),
            ("assets/audio/music/theme.wav", "ov2-wav"),
        ],
    );

    let stack_one = ContentStack::mount([&root, &ov1]).expect("mount root + ov1");
    let candidates = ["audio/music/theme.ogg", "audio/music/theme.wav"];
    // Layer-first: ov1's .wav beats root's preferred .ogg.
    assert_eq!(
        stack_one.resolve_latest(&candidates),
        Some(ov1.0.join("assets/audio/music/theme.wav"))
    );
    assert_eq!(
        stack_one.resolve_candidate_layers(&candidates),
        vec![
            (1, ov1.0.join("assets/audio/music/theme.wav")),
            (0, root.0.join("audio/music/theme.ogg")),
        ]
    );

    // Direct children only: nested script file is not returned by `asset_files`.
    let scripts = stack_one.asset_files("scripts", "script");
    assert!(scripts.contains_key("clockwork_square"));
    assert!(!scripts.contains_key("ignored"));

    let stack_two = ContentStack::mount([&root, &ov1, &ov2]).expect("mount root + ov1 + ov2");
    assert_eq!(
        stack_two.resolve_all_candidates(&candidates),
        vec![
            (2, ov2.0.join("assets/audio/music/theme.ogg")),
            (2, ov2.0.join("assets/audio/music/theme.wav")),
            (1, ov1.0.join("assets/audio/music/theme.wav")),
            (0, root.0.join("audio/music/theme.ogg")),
            (0, root.0.join("audio/music/theme.wav")),
        ]
    );
    assert_eq!(
        stack_two.asset_layers("audio/music/theme.wav"),
        vec![
            (2, ov2.0.join("assets/audio/music/theme.wav")),
            (1, ov1.0.join("assets/audio/music/theme.wav")),
            (0, root.0.join("audio/music/theme.wav")),
        ]
    );

    // Deterministic stack fingerprint changes when a layer is added.
    let fp1 = stack_one.stack_fingerprint().expect("fp1");
    let fp1_again = stack_one.stack_fingerprint().expect("fp1 again");
    let fp2 = stack_two.stack_fingerprint().expect("fp2");
    assert_eq!(fp1, fp1_again);
    assert_eq!(fp1.packs.len(), 2);
    assert_eq!(fp2.packs.len(), 3);
    assert_ne!(fp1.sha256, fp2.sha256);
}

#[test]
fn open_dirs_and_plan_in_order_preserve_selectable_roots_and_total_conversion_rules() {
    let sandbox = repo_pack("sandbox");
    let template = repo_pack("template");

    // 1. Both [sandbox, tc] and [tc, sandbox] resolve Ready with `template` as root.
    for pair in [[&sandbox, &template], [&template, &sandbox]] {
        let set = PackSet::open_dirs(pair).expect("open sandbox + template");
        let plan = set.plan_in_order();
        assert_eq!(plan.status, PlanStatus::Ready, "{pair:?}: {plan:?}");
        assert_eq!(
            plan.load_order
                .iter()
                .map(PackId::as_str)
                .collect::<Vec<_>>(),
            ["template"]
        );
        let stack = set.mount(&plan).expect("mount tc replacing sandbox");
        assert_eq!(stack.packs().len(), 1);
        assert_eq!(stack.packs()[0].manifest.id.as_str(), "template");
    }

    // 2. Standalone total conversion resolves Ready and mounts cleanly.
    let standalone = PackSet::open_dirs([&template]).expect("open standalone tc");
    let standalone_plan = standalone.plan_in_order();
    assert_eq!(
        standalone_plan.status,
        PlanStatus::Ready,
        "{standalone_plan:?}"
    );
    assert_eq!(
        standalone_plan
            .load_order
            .iter()
            .map(PackId::as_str)
            .collect::<Vec<_>>(),
        ["template"]
    );
    let standalone_stack = standalone
        .mount(&standalone_plan)
        .expect("mount standalone tc");
    assert_eq!(standalone_stack.packs()[0].manifest.id.as_str(), "template");

    // 3. Two distinct total conversions are refused with MultipleTotalConversions.
    let tc_one = TempPack::new("tc_one", json!({"kind": "total_conversion"}), &[]);
    let tc_two = TempPack::new("tc_two", json!({"kind": "total_conversion"}), &[]);
    let two_tc_set = PackSet::open_dirs([&tc_one.0, &tc_two.0]).expect("open two tcs");
    let two_tc_plan = two_tc_set.plan_in_order();
    assert_eq!(two_tc_plan.status, PlanStatus::Blocked, "{two_tc_plan:?}");
    assert!(
        two_tc_plan.errors.iter().any(|err| matches!(
            err,
            PlanError::MultipleTotalConversions { ids }
                if ids.iter().map(PackId::as_str).collect::<Vec<_>>() == ["tc_one", "tc_two"]
        )),
        "{two_tc_plan:?}"
    );
    assert!(matches!(
        two_tc_set.mount(&two_tc_plan),
        Err(ContentError::LoadOrder { .. })
    ));

    // 4. Selectable roots: `open_dirs([sandbox, base])` allows choosing either
    //    via `plan(Some(root), &[])`, while `plan_in_order()` refuses the second root.
    let base = TempPack::sandbox_as_base();
    let roots_set = PackSet::open_dirs([&sandbox, &base.0]).expect("open sandbox + base");
    let base_id = PackId::new("base").unwrap();
    let sandbox_id = PackId::new("sandbox").unwrap();

    let choose_base = roots_set.plan(Some(&base_id), &[]);
    assert_eq!(choose_base.status, PlanStatus::Ready, "{choose_base:?}");
    assert_eq!(
        choose_base
            .load_order
            .iter()
            .map(PackId::as_str)
            .collect::<Vec<_>>(),
        ["base"]
    );

    let choose_sandbox = roots_set.plan(Some(&sandbox_id), &[]);
    assert_eq!(
        choose_sandbox.status,
        PlanStatus::Ready,
        "{choose_sandbox:?}"
    );
    assert_eq!(
        choose_sandbox
            .load_order
            .iter()
            .map(PackId::as_str)
            .collect::<Vec<_>>(),
        ["sandbox"]
    );

    let ordered_roots = roots_set.plan_in_order();
    assert_eq!(
        ordered_roots.status,
        PlanStatus::Blocked,
        "{ordered_roots:?}"
    );
    assert!(
        ordered_roots
            .errors
            .iter()
            .any(|err| matches!(err, PlanError::RootInMods { id, .. } if id.as_str() == "base")),
        "{ordered_roots:?}"
    );
}

#[test]
fn stale_ready_plan_is_refused_in_mount_and_validate_with_explicit_message() {
    let sandbox = repo_pack("sandbox");
    let overlay_a = TempPack::overlay("stale_a", &[]);
    let overlay_b = TempPack::new(
        "stale_b",
        json!({"kind": "overlay", "requires": {"sandbox": "*"}, "load_after": ["stale_a"]}),
        &[],
    );

    // Build a ready plan over [sandbox, stale_a, stale_b].
    let initial = PackSet::open_dirs([&sandbox, &overlay_a.0, &overlay_b.0]).expect("open");
    let stale_plan = initial.plan_in_order();
    assert_eq!(stale_plan.status, PlanStatus::Ready, "{stale_plan:?}");

    // 1. Stale ready plan against a catalog missing one of its packs.
    let missing_set = PackSet::open_dirs([&sandbox, &overlay_a.0]).expect("open without stale_b");
    match missing_set.mount(&stale_plan) {
        Err(ContentError::LoadOrder { message, .. }) => {
            assert!(
                message.contains("stale") && !message.to_lowercase().contains("load order ready"),
                "unexpected mount error message: {message}"
            );
        }
        other => panic!("expected ContentError::LoadOrder for missing pack, got {other:?}"),
    }

    let missing_set = PackSet::open_dirs([&sandbox, &overlay_a.0]).expect("open without stale_b");
    let (report, mounted) = crate::validate_plan(missing_set, &stale_plan);
    assert!(mounted.is_none());
    assert!(!report.is_ok());
    let diag = report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.load_order")
        .expect("vfs.load_order diagnostic");
    assert!(
        diag.message.contains("stale") && !diag.message.to_lowercase().contains("load order ready"),
        "unexpected validate diagnostic: {}",
        diag.message
    );

    // 2. Stale ready plan against a catalog whose manifest relations changed
    //    (stale_a now conflicts with stale_b).
    write(
        &overlay_a.0.join("mod.json"),
        &json!({
            "schema_version": 1,
            "id": "stale_a",
            "name": "stale_a",
            "version": "0.1.0",
            "kind": "overlay",
            "requires": {"sandbox": "*"},
            "conflicts": {"stale_b": "*"}
        })
        .to_string(),
    );

    let changed_set =
        PackSet::open_dirs([&sandbox, &overlay_a.0, &overlay_b.0]).expect("reopen changed");
    match changed_set.mount(&stale_plan) {
        Err(ContentError::LoadOrder { message, .. }) => {
            assert!(
                message.contains("stale") && !message.to_lowercase().contains("load order ready"),
                "unexpected mount error message for changed relations: {message}"
            );
        }
        other => panic!("expected ContentError::LoadOrder for changed relations, got {other:?}"),
    }

    let changed_set =
        PackSet::open_dirs([&sandbox, &overlay_a.0, &overlay_b.0]).expect("reopen changed");
    let (report, mounted) = crate::validate_plan(changed_set, &stale_plan);
    assert!(mounted.is_none());
    assert!(!report.is_ok());
    let diag = report
        .diagnostics
        .iter()
        .find(|d| d.code == "vfs.load_order")
        .expect("vfs.load_order diagnostic");
    assert!(
        diag.message.contains("stale") && !diag.message.to_lowercase().contains("load order ready"),
        "unexpected validate diagnostic for changed relations: {}",
        diag.message
    );
}
