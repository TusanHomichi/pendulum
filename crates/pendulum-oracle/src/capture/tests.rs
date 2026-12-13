use super::*;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn tape() -> Value {
    json!({
        "version":1,"seed":7,
        "runs":[{"frames":2,"pad":0},{"frames":1,"pad":8}],
        "checkpoints":[{"frame":2,"name":"start"},{"frame":3,"name":"press"}],
    })
}

fn parse(tape: Value) -> io::Result<Plan> {
    Plan::parse(&serde_json::to_vec(&tape).unwrap())
}

#[test]
fn the_pad_changes_after_the_last_frame_of_a_run() {
    let plan = parse(tape()).unwrap();
    assert_eq!(plan.frames, 3);
    assert_eq!(plan.pads, [0, 8]);
}

#[test]
fn reject_ambiguous_tapes_before_starting_the_driver() {
    for (pointer, value) in [
        ("/version", json!(2)),
        ("/runs", json!([])),
        ("/runs/0/frames", json!(0)),
        ("/runs/0/frames", json!(u64::MAX)),
        ("/runs/0/pad", json!(4096)),
        ("/runs/0/pad", json!(0x30)),
        ("/runs/0/pad", json!(0xc0)),
        ("/checkpoints", json!([])),
        ("/checkpoints/0/frame", json!(0)),
        ("/checkpoints/1/frame", json!(2)),
        ("/checkpoints/1/frame", json!(1)),
        ("/checkpoints/1/frame", json!(4)),
        ("/checkpoints/1/name", json!("START")),
        ("/checkpoints/0/name", json!("../x")),
        ("/checkpoints/1/name", json!("x".repeat(65))),
    ] {
        let mut t = tape();
        *t.pointer_mut(pointer).unwrap() = value;
        assert!(parse(t).is_err(), "{pointer}");
    }
    let mut t = tape();
    t["runs"][0]["buttons"] = json!(0);
    assert!(parse(t).is_err());
}

/// A private temporary fixture. All file contents are synthesized here.
struct Fixture {
    dir: PathBuf,
    tape: PathBuf,
    manifest: Value,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = loop {
            let path = std::env::temp_dir().join(format!(
                "pendulum-capture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("{err}"),
            }
        };
        let path = dir.join("input.json");
        let bytes = serde_json::to_vec(&tape()).unwrap();
        fs::write(&path, &bytes).unwrap();
        let mut samples = Vec::new();
        for (frame, name, pad) in [(2, "start", 0), (3, "press", 8)] {
            let mut files = Vec::new();
            for (ext, size) in [
                ("wram", WRAM_DUMP_SIZE),
                ("srm", SRAM_DUMP_SIZE),
                ("rgb", 256 * 224 * 3),
            ] {
                let file = format!("{frame:08}-{name}.{ext}");
                let data = vec![frame as u8; size];
                fs::write(dir.join(&file), &data).unwrap();
                files.push(json!({"path":file,"size":size,"sha256":digest(&data)}));
            }
            samples.push(
                json!({"frame":frame,"name":name,"pad":pad,"width":256,"height":224,"files":files}),
            );
        }
        let manifest = json!({
            "version":1,"clock":CLOCK,"format":"RGB24","seed":7,"frames":3,
            "rom_sha256":US_V1_SHA256,"tape_sha256":digest(&bytes),
            "driver_sha256":digest(b"local driver"),"source_sha256":digest(b"source"),
            "lock_sha256":digest(b"lock"),"rustc":"test","jgenesis":"a".repeat(40),
            "checkpoints":samples,
        });
        let f = Self {
            dir,
            tape: path,
            manifest,
        };
        f.write(&f.manifest);
        f
    }
    fn write(&self, manifest: &Value) {
        let bytes = serde_json::to_vec(manifest).unwrap();
        fs::write(self.dir.join(MANIFEST), &bytes).unwrap();
        fs::write(self.dir.join(SEAL), format!("{}\n", digest(&bytes))).unwrap();
    }
    fn verify(&self) -> io::Result<usize> {
        verify(&self.tape, &self.dir)
    }
}

#[test]
fn an_artifact_mismatch_names_the_first_changed_file() {
    let f = Fixture::new();
    assert_eq!(f.verify().unwrap(), 2);
    for ext in ["wram", "srm", "rgb"] {
        let name = format!("00000003-press.{ext}");
        let path = f.dir.join(&name);
        let original = fs::read(&path).unwrap();
        let mut bad = original.clone();
        bad[1] ^= 1;
        fs::write(&path, bad).unwrap();
        assert_eq!(
            f.verify().unwrap_err().to_string(),
            format!("SHA-256 mismatch for {name}")
        );
        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(f.verify().is_err());
        fs::write(path, original).unwrap();
    }
}

#[test]
fn changing_the_tape_or_reformatting_the_manifest_invalidates_the_recording() {
    let f = Fixture::new();
    let plan = Plan::read(&f.tape).unwrap();
    assert!(check(&plan, &f.dir, Some(&digest(b"other driver"))).is_err());
    fs::write(&f.tape, serde_json::to_vec_pretty(&tape()).unwrap()).unwrap();
    assert!(f.verify().is_err());
    fs::write(&f.tape, serde_json::to_vec(&tape()).unwrap()).unwrap();
    fs::write(
        f.dir.join(MANIFEST),
        serde_json::to_vec_pretty(&f.manifest).unwrap(),
    )
    .unwrap();
    assert_eq!(
        f.verify().unwrap_err().to_string(),
        "manifest SHA-256 mismatch"
    );
}

#[test]
fn resealing_cannot_hide_missing_frames_bad_sizes_or_external_paths() {
    let f = Fixture::new();
    for (pointer, value) in [
        ("/version", json!(3)),
        ("/clock", json!("other")),
        ("/format", json!("png")),
        ("/seed", json!(8)),
        ("/frames", json!(2)),
        ("/rom_sha256", json!(digest(b"wrong"))),
        ("/source_sha256", json!("")),
        ("/jgenesis", json!("main")),
        ("/checkpoints", json!([])),
        ("/checkpoints/0/frame", json!(1)),
        ("/checkpoints/1/name", json!("other")),
        ("/checkpoints/1/pad", json!(0)),
        ("/checkpoints/1/width", json!(0)),
        ("/checkpoints/0/height", json!(usize::MAX)),
        ("/checkpoints/1/files/1/path", json!("../outside.srm")),
        ("/checkpoints/0/files/0/size", json!(1)),
        ("/checkpoints/0/files", json!([])),
    ] {
        let mut m = f.manifest.clone();
        *m.pointer_mut(pointer).unwrap() = value;
        f.write(&m);
        assert!(f.verify().is_err(), "{pointer}");
    }
}

#[test]
fn missing_and_unfinished_runs_fail_closed() {
    let f = Fixture::new();
    let err = record_from(Path::new("absent"), &f.tape, &f.dir, &f.dir).unwrap_err();
    assert_eq!(err.to_string(), "recording directory must be new");
    fs::remove_file(f.dir.join(SEAL)).unwrap();
    assert!(f.verify().is_err());
    f.write(&f.manifest);
    fs::remove_file(f.dir.join("00000002-start.srm")).unwrap();
    assert!(f.verify().is_err());
}

#[cfg(unix)]
#[test]
fn a_link_to_identical_bytes_is_not_a_recorded_file() {
    let f = Fixture::new();
    let path = f.dir.join("00000002-start.rgb");
    fs::rename(&path, f.dir.join("other")).unwrap();
    std::os::unix::fs::symlink("other", path).unwrap();
    assert!(f.verify().is_err());
}

#[test]
fn published_schemas_match_the_capture_format() {
    let schema = |kind: Schema| {
        jsonschema::draft202012::new(&serde_json::to_value(kind.schema()).unwrap()).unwrap()
    };
    let input = schema(Schema::Tape);
    let output = schema(Schema::Manifest);
    let f = Fixture::new();
    assert!(input.is_valid(&tape()));
    assert!(output.is_valid(&f.manifest));
    let mut invalid = tape();
    invalid["runs"][0]["pad"] = json!(4096);
    assert!(!input.is_valid(&invalid));
    for (pointer, value) in [
        ("/format", json!("png")),
        ("/clock", json!("ticks")),
        ("/jgenesis", json!("main")),
        ("/checkpoints/0/width", json!(255)),
        ("/checkpoints/0/frame", json!(0)),
        ("/checkpoints/0/name", json!("../x")),
        ("/checkpoints/0/pad", json!(4096)),
        ("/checkpoints/0/files/0/sha256", json!("bad")),
    ] {
        let mut bad = f.manifest.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(!output.is_valid(&bad), "{pointer}");
    }
}

#[cfg(unix)]
#[test]
fn the_recorder_only_seals_valid_output_from_a_successful_driver() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let driver = f.dir.join("driver");
    // SNES_ROM points to the synthetic fixture. Even the failing driver produces
    // complete output, so ignoring its exit status would wrongly seal the run.
    for (name, status, wrong_hash) in [("ok", 0, false), ("failed", 1, false), ("wrong", 0, true)] {
        let script = format!(
            r#"#!/bin/sh
set -eu
test "$1" = "$SNES_ROM/input.json"
mkdir "$2"
cp "$SNES_ROM"/*.wram "$SNES_ROM"/*.srm "$SNES_ROM"/*.rgb "$SNES_ROM/manifest.json" "$2/"
exit {status}
"#
        );
        fs::write(&driver, &script).unwrap();
        fs::set_permissions(&driver, fs::Permissions::from_mode(0o700)).unwrap();
        let mut manifest = f.manifest.clone();
        if !wrong_hash {
            manifest["driver_sha256"] = json!(digest(script.as_bytes()));
        }
        f.write(&manifest);
        let out = f.dir.join(name);
        let result = record_from(&driver, &f.tape, &out, &f.dir);
        assert!(out.join(MANIFEST).is_file());
        if status == 0 && !wrong_hash {
            assert_eq!(result.unwrap(), 2);
            assert_eq!(verify(&f.tape, &out).unwrap(), 2);
        } else {
            assert!(result.is_err());
            assert!(!out.join(SEAL).exists());
        }
    }
}

#[test]
fn comparing_a_recording_checks_every_artifact_and_requires_every_native_state() {
    let f = Fixture::new();
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let packs = [pack];
    let db = pendulum_core::ContentStack::mount(&packs)
        .unwrap()
        .load_database()
        .unwrap();
    let save = pendulum_core::WorldSim::new(db).unwrap().to_save_data();
    let compare =
        || comparison::compare(&f.tape, &f.dir, comparison::Source::States(&f.dir), &packs);
    fs::write(f.dir.join("start.json"), serde_json::to_vec(&save).unwrap()).unwrap();
    assert!(compare().err().unwrap().to_string().contains("point 2"));
    fs::write(f.dir.join("press.json"), serde_json::to_vec(&save).unwrap()).unwrap();
    for report in [
        compare().unwrap(),
        comparison::compare(&f.tape, &f.dir, comparison::Source::FromEntry, &packs).unwrap(),
    ] {
        assert!(!report.is_clean());
        let summary = report.summary();
        assert!(summary.contains("2/2 points differ"));
        assert!(!summary.contains("press"));
        assert!(!summary.contains(&save.map_id));
    }
    fs::write(f.dir.join("00000003-press.rgb"), vec![1; 256 * 224 * 3]).unwrap();
    assert!(compare().is_err());
}

#[test]
fn frame_receipts_bind_the_recording_and_pin_only_complete_rgb_files() {
    let f = Fixture::new();
    let out = f.dir.join("frames.json");
    assert_eq!(frames::export(&f.tape, &f.dir, &out).unwrap(), 2);
    let bytes = fs::read(&out).unwrap();
    let report: Value = serde_json::from_slice(&bytes).unwrap();
    let schema = jsonschema::draft202012::new(
        &serde_json::to_value(Schema::FrameReceipts.schema()).unwrap(),
    )
    .unwrap();
    assert!(schema.is_valid(&report));
    for (pointer, value) in [
        ("/clock", json!("wrong clock")),
        ("/frames/0/width", json!(255)),
        ("/frames/1/width", json!(320)),
        ("/frames/1/frame", json!(0)),
        ("/frames/1/sha256", json!("A".repeat(64))),
        ("/frames/0/height", json!(225)),
        ("/frames/0/sha256", json!("bad digest")),
    ] {
        let mut bad = report.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(!schema.is_valid(&bad), "{pointer}");
    }
    let repeat = f.dir.join("repeat.json");
    frames::export(&f.tape, &f.dir, &repeat).unwrap();
    assert_eq!(bytes, fs::read(&repeat).unwrap());
    assert_eq!(
        report["recording_sha256"],
        digest(&fs::read(f.dir.join(MANIFEST)).unwrap())
    );
    assert_eq!(report["tape_sha256"], digest(&fs::read(&f.tape).unwrap()));
    for (i, sample) in f.manifest["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let rgb = fs::read(f.dir.join(sample["files"][2]["path"].as_str().unwrap())).unwrap();
        let receipt: kit_oracle::FrameReceipt =
            serde_json::from_value(report["frames"][i].clone()).unwrap();
        let image = kit_oracle::Rgb24::new(256, 224, &rgb).unwrap();
        receipt
            .verify(sample["frame"].as_u64().unwrap(), image)
            .unwrap();
        assert_eq!(
            report["frames"][i],
            json!({
                "frame":sample["frame"], "width":256, "height":224, "sha256":digest(&rgb)
            })
        );
    }
    assert!(frames::export(&f.tape, &f.dir, &out).is_err());
    assert_eq!(bytes, fs::read(&out).unwrap());
    fs::remove_file(f.dir.join("00000003-press.rgb")).unwrap();
    let missing = f.dir.join("partial.json");
    assert!(frames::export(&f.tape, &f.dir, &missing).is_err());
    assert!(!missing.exists());
}

#[test]
fn comparing_a_recording_to_itself_cannot_prove_repeatability() {
    let f = Fixture::new();
    assert_eq!(
        frames::compare(&f.tape, &f.dir, &f.dir.join("."))
            .unwrap_err()
            .to_string(),
        "expected two distinct recording directories"
    );
}

#[test]
fn rgb_comparison_finds_the_first_pixel_in_frame_then_raster_order() {
    let f = Fixture::new();
    let other = Fixture::new();
    let compare = || frames::compare(&f.tape, &f.dir, &other.dir);
    let mut manifest = other.manifest.clone();
    assert_eq!(compare().unwrap(), frames::Comparison::Matched { count: 2 });
    let frame = other.dir.join("00000003-press.rgb");
    let mut bytes = fs::read(&frame).unwrap();
    for channel in 0..3 {
        let index = 3 * (256 * 17 + 23) + channel;
        bytes[index] ^= 1;
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&frame, &bytes).unwrap();
        assert!(compare().unwrap_err().to_string().contains("SHA-256"));
        manifest["checkpoints"][1]["files"][2]["sha256"] = json!(digest(&bytes));
        other.write(&manifest);
        assert_eq!(
            compare().unwrap(),
            frames::Comparison::Pixel {
                frame: 3,
                x: 23,
                y: 17
            }
        );
        bytes[index] ^= 1;
        *bytes.last_mut().unwrap() ^= 1;
    }
    let first = other.dir.join("00000002-start.rgb");
    let mut bytes = fs::read(&first).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&first, &bytes).unwrap();
    manifest["checkpoints"][0]["files"][2]["sha256"] = json!(digest(&bytes));
    other.write(&manifest);
    assert_eq!(
        compare().unwrap(),
        frames::Comparison::Pixel {
            frame: 2,
            x: 255,
            y: 223
        }
    );
    fs::write(&first, &bytes[1..]).unwrap();
    assert!(compare().unwrap_err().to_string().contains("size"));
    fs::remove_file(&first).unwrap();
    assert!(compare().is_err());
}

#[test]
fn the_same_byte_count_can_describe_different_frame_shapes() {
    let a = Fixture::new();
    let b = Fixture::new();
    let rgb = vec![0; 256 * 448 * 3];
    for (f, width, height) in [(&a, 256, 448), (&b, 512, 224)] {
        let mut manifest = f.manifest.clone();
        let sample = &mut manifest["checkpoints"][0];
        sample["width"] = json!(width);
        sample["height"] = json!(height);
        sample["files"][2]["size"] = json!(rgb.len());
        sample["files"][2]["sha256"] = json!(digest(&rgb));
        fs::write(f.dir.join("00000002-start.rgb"), &rgb).unwrap();
        f.write(&manifest);
    }
    assert_eq!(
        frames::compare(&a.tape, &a.dir, &b.dir).unwrap(),
        frames::Comparison::Dimensions { frame: 2 }
    );
}

#[test]
fn matching_pixels_do_not_imply_identical_receipts() {
    let a = Fixture::new();
    let b = Fixture::new();
    let mut manifest = b.manifest.clone();
    manifest["driver_sha256"] = json!(digest(b"rebuilt driver"));
    b.write(&manifest);
    assert_eq!(
        frames::compare(&a.tape, &a.dir, &b.dir).unwrap(),
        frames::Comparison::Matched { count: 2 }
    );
    let receipt = |f: &Fixture| {
        let path = f.dir.join("receipt.json");
        frames::export(&f.tape, &f.dir, &path).unwrap();
        fs::read(path).unwrap()
    };
    assert_ne!(receipt(&a), receipt(&b));
}
