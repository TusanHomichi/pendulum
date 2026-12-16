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
            assert_eq!(
                fs::metadata(out.join(SEAL)).unwrap().permissions().mode() & 0o777,
                0o600
            );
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

#[test]
fn the_client_reads_only_the_requested_interval_with_the_recorders_clock() {
    let tape = json!({
        "version":1,"seed":91,
        "runs":[{"frames":2,"pad":8},{"frames":2,"pad":16},{"frames":9000000000u64,"pad":2048}],
        "checkpoints":[{"frame":2,"name":"entry"},{"frame":5,"name":"last"}],
    });
    let plan = parse(tape.clone()).unwrap();
    assert_eq!(plan.seed(), 91);
    assert_eq!(
        plan.tape_sha256(),
        digest(&serde_json::to_vec(&tape).unwrap())
    );
    assert_eq!(plan.checkpoints().collect::<Vec<_>>(), [2, 5]);
    let (held, pads) = plan.entry_pads().unwrap();
    assert_eq!(
        plan.entry_buttons(),
        crate::JOY_A | JOY_RIGHT | crate::JOY_B
    );
    assert_eq!(held, crate::JOY_A);
    assert_eq!(
        pads.take(4).collect::<Vec<_>>(),
        [JOY_RIGHT, JOY_RIGHT, crate::JOY_B]
    );

    let mut mid = tape.clone();
    mid["checkpoints"] = json!([{"frame":3,"name":"first"}, {"frame":4,"name":"last"}]);
    assert_eq!(parse(mid).unwrap().entry_buttons(), JOY_RIGHT);
    let mut last_only = tape;
    last_only["checkpoints"] = json!([{"frame":9000000004u64,"name":"last"}]);
    let plan = parse(last_only).unwrap();
    let (held, mut pads) = plan.entry_pads().unwrap();
    assert_eq!(plan.entry_buttons(), crate::JOY_B);
    assert_eq!(held, crate::JOY_B);
    assert_eq!(pads.next(), None);
}

// Apply the file-size limit only to this test in a child process.
#[cfg(target_os = "linux")]
fn limited_writer(test: &str, path: &Path, blocks: u8) {
    let output = Command::new("sh")
        .args([
            "-ec",
            r#"trap '' XFSZ; ulimit -f "$1"; shift; exec "$@""#,
            "limit",
        ])
        .arg(blocks.to_string())
        .arg(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(test)
        .env("PENDULUM_TEST_LIMITED_OUTPUT", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_frame_receipt_export_leaves_the_name_available() {
    if let Some(dir) = std::env::var_os("PENDULUM_TEST_LIMITED_OUTPUT") {
        let dir = PathBuf::from(dir);
        let err =
            frames::export(&dir.join("input.json"), &dir, &dir.join("frames.json")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
        return;
    }
    let f = Fixture::new();
    let before = fs::read_dir(&f.dir).unwrap().count();
    limited_writer(
        "capture::tests::a_failed_frame_receipt_export_leaves_the_name_available",
        &f.dir,
        0,
    );
    assert_eq!(
        fs::read_dir(&f.dir).unwrap().count(),
        before,
        "failed export exposed a file"
    );
    assert_eq!(
        frames::export(&f.tape, &f.dir, &f.dir.join("frames.json")).unwrap(),
        2
    );
}

mod display {
    use super::*;
    use client::{Producer, Writer};
    use frames::Comparison;

    const SIZE: usize = 256 * 224 * 3;

    // A real short write must leave neither a truncated frame nor a seal.
    #[cfg(target_os = "linux")]
    #[test]
    fn short_write_keeps_the_unfinished_frame_private() {
        const OUTPUT: &str = "PENDULUM_TEST_LIMITED_OUTPUT";
        if let Some(dir) = std::env::var_os(OUTPUT) {
            let dir = PathBuf::from(dir);
            let plan = parse(tape()).unwrap();
            let schedule = client::Schedule::new(&plan, None).unwrap();
            let mut writer = Writer::create(&schedule, &dir).unwrap();
            let err = writer.sample(2, &state(0), &vec![2; SIZE]).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::FileTooLarge);
            return;
        }

        let f = Fixture::new();
        let dir = f.dir.join("limited");
        limited_writer(
            "capture::tests::display::short_write_keeps_the_unfinished_frame_private",
            &dir,
            8,
        );
        assert_eq!(
            fs::read_dir(dir).unwrap().count(),
            0,
            "partial frame was exposed"
        );
    }

    fn packs() -> [PathBuf; 1] {
        [Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox")]
    }
    fn state(tick: u64) -> pendulum_core::SaveData {
        let db = pendulum_core::ContentStack::mount(packs())
            .unwrap()
            .load_database()
            .unwrap();
        let mut sample = pendulum_core::WorldSim::new(db).unwrap().to_save_data();
        sample.tick = tick;
        sample
    }

    fn producer() -> Producer {
        Producer {
            binary_sha256: digest(b"synthetic executable"),
            pack_sha256: client::pack_hashes(&packs()).unwrap(),
            adapter: "example".into(),
            backend: "example".into(),
            device_type: "example".into(),
            driver: String::new(),
            driver_info: String::new(),
            status_banner: true,
        }
    }

    fn capture(f: &Fixture, name: &str, change: Option<(u64, usize)>) -> PathBuf {
        let plan = Plan::read(&f.tape).unwrap();
        let dir = f.dir.join(name);
        let schedule = client::Schedule::new(&plan, None).unwrap();
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        for (tick, frame) in plan.checkpoints().enumerate() {
            let mut rgb = vec![frame as u8; SIZE];
            if let Some((at, offset)) = change
                && at == frame
            {
                rgb[offset] ^= 1;
            }
            writer.sample(frame, &state(tick as u64), &rgb).unwrap();
        }
        writer.finish(producer()).unwrap();
        dir
    }

    fn route(f: &Fixture, runs: Value, updates: Value) -> PathBuf {
        let path = f.dir.join("route.json");
        let body = json!({
            "version":1,"tape_sha256":digest(&fs::read(&f.tape).unwrap()),
            "runs":runs,"updates":updates,
        });
        fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        path
    }

    #[test]
    fn separate_inputs_must_match_their_recorded_clock_for_both_comparators() {
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let runs = json!([{"frames":2,"pad":8},{"frames":2,"pad":0}]);
        let path = route(&f, runs.clone(), json!([1, 4]));
        let schedule = client::Schedule::new(&plan, Some(&path)).unwrap();
        assert_eq!(schedule.points().collect::<Vec<_>>(), [(2, 1), (3, 4)]);
        let (initial, updates) = schedule.pads().unwrap();
        assert_eq!(initial, 0);
        assert_eq!(schedule.buttons(), crate::JOY_A);
        assert_eq!(
            updates.collect::<Vec<_>>(),
            [crate::JOY_A, crate::JOY_A, 0, 0]
        );
        let dir = f.dir.join("separate");
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        assert!(writer.sample(2, &state(2), &vec![2; SIZE]).is_err());
        writer.sample(2, &state(1), &vec![2; SIZE]).unwrap();
        assert!(writer.sample(3, &state(5), &vec![3; SIZE]).is_err());
        writer.sample(3, &state(3), &vec![3; SIZE]).unwrap();
        writer.finish(producer()).unwrap();

        let frames = || client::compare(&f.tape, &f.dir, &dir, Some(&path));
        let states = || client::states(&plan, &dir, &packs(), Some(&path));
        assert_eq!(frames().unwrap(), Comparison::Matched { count: 2 });
        assert_eq!(
            states().unwrap().iter().map(|s| s.tick).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(client::compare(&f.tape, &f.dir, &dir, None).is_err());
        assert!(client::states(&plan, &dir, &packs(), None).is_err());
        let ordinary = capture(&f, "entry", None);
        assert!(client::compare(&f.tape, &f.dir, &ordinary, Some(&path)).is_err());

        let manifest = dir.join("client.json");
        let before: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let schema =
            jsonschema::draft202012::new(&serde_json::to_value(Schema::Client.schema()).unwrap())
                .unwrap();
        assert!(schema.is_valid(&before));
        for (key, bad) in [
            ("/clock/native_route/route_sha256", json!("bad")),
            ("/clock/native_route/updates", json!([])),
        ] {
            let mut after = before.clone();
            *after.pointer_mut(key).unwrap() = bad;
            assert!(!schema.is_valid(&after));
        }
        // A second valid route with the identical boundaries must not pass.
        route(&f, json!([{"frames":4,"pad":0}]), json!([1, 4]));
        assert!(frames().is_err() && states().is_err());
        route(&f, runs, json!([1, 4]));
        assert!(frames().is_ok());
        // A rewritten and resealed update table still disagrees with the caller.
        let mut after = before;
        after["clock"]["native_route"]["updates"] = json!([2, 4]);
        let bytes = serde_json::to_vec(&after).unwrap();
        fs::write(manifest, &bytes).unwrap();
        fs::write(dir.join("client.sha256"), format!("{}\n", digest(&bytes))).unwrap();
        assert!(frames().is_err() && states().is_err());
    }

    #[test]
    fn a_shared_native_boundary_cannot_contain_two_different_states_or_images() {
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let route = route(&f, json!([]), json!([0, 0]));
        let schedule = client::Schedule::new(&plan, Some(&route)).unwrap();
        let dir = f.dir.join("same-update");
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        let sample = state(0);
        let mut changed = sample.clone();
        changed.gold += 1;
        let rgb = vec![2; SIZE];
        writer.sample(2, &sample, &rgb).unwrap();
        assert!(writer.sample(3, &changed, &rgb).is_err());
        assert!(writer.sample(3, &sample, &vec![3; SIZE]).is_err());
        writer.sample(3, &sample, &rgb).unwrap();
        writer.finish(producer()).unwrap();
        assert_eq!(
            client::compare(&f.tape, &f.dir, &dir, Some(&route)).unwrap(),
            Comparison::Pixel {
                frame: 3,
                x: 0,
                y: 0
            }
        );
    }

    #[test]
    fn the_native_clock_checks_the_tape_runs_and_boundaries_without_expanding_holds() {
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let path = route(
            &f,
            json!([{"frames":u64::MAX,"pad":0}]),
            json!([0, u64::MAX]),
        );
        let read = || client::Schedule::new(&plan, Some(&path));
        assert_eq!(read().unwrap().points().last(), Some((3, u64::MAX)));
        let good: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let schema = jsonschema::draft202012::new(
            &serde_json::to_value(Schema::NativeRoute.schema()).unwrap(),
        )
        .unwrap();
        assert!(schema.is_valid(&good));
        for (pointer, value) in [
            ("/version", json!(0)),
            ("/tape_sha256", json!("bad")),
            ("/updates", json!([])),
            ("/runs/0/frames", json!(0)),
            ("/runs/0/pad", json!(4096)),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(!schema.is_valid(&bad));
            fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
            assert!(read().is_err(), "{pointer}");
        }
        let mut wrong = good;
        wrong["tape_sha256"] = json!(digest(b"another tape"));
        fs::write(&path, serde_json::to_vec(&wrong).unwrap()).unwrap();
        assert!(read().is_err());
        for updates in [
            json!([2]),
            json!([1, 2, 2]),
            json!([1, 3]),
            json!([0, 1]),
            json!([3, 2]),
        ] {
            route(&f, json!([{"frames":2,"pad":0}]), updates);
            assert!(read().is_err());
        }
        for pad in [
            crate::JOY_LEFT | crate::JOY_RIGHT,
            crate::JOY_UP | crate::JOY_DOWN,
            crate::JOY_Y,
            crate::JOY_SELECT,
        ] {
            route(&f, json!([{"frames":2,"pad":pad >> 4}]), json!([0, 2]));
            assert!(read().is_err());
        }
        route(
            &f,
            json!([{"frames":u64::MAX,"pad":0},{"frames":1,"pad":0}]),
            json!([0, 0]),
        );
        assert!(read().is_err());
    }

    #[test]
    fn published_client_schema_keeps_the_input_clock_producer_and_native_dimensions() {
        let f = Fixture::new();
        let dir = capture(&f, "client-schema", None);
        let receipt: Value =
            serde_json::from_slice(&fs::read(dir.join("client.json")).unwrap()).unwrap();
        let schema =
            jsonschema::draft202012::new(&serde_json::to_value(Schema::Client.schema()).unwrap())
                .unwrap();
        assert!(schema.is_valid(&receipt));
        assert_eq!(receipt["producer"]["status_banner"], json!(true));
        let mut hidden = receipt.clone();
        hidden["producer"]["status_banner"] = json!(false);
        assert!(schema.is_valid(&hidden));
        let mut legacy = receipt.clone();
        legacy["producer"]
            .as_object_mut()
            .unwrap()
            .remove("status_banner");
        assert!(schema.is_valid(&legacy));
        for (path, value) in [
            ("/version", json!(2)),
            ("/clock", json!("power on")),
            ("/format", json!("RGBA8")),
            ("/tape_sha256", json!("bad")),
            ("/producer/binary_sha256", json!("bad")),
            ("/producer/adapter", json!("")),
            ("/producer/pack_sha256", json!([])),
            ("/producer/pack_sha256/0", json!("bad")),
            ("/producer/status_banner", json!("hidden")),
            ("/samples", json!([])),
            ("/samples/0/image/width", json!(512)),
            ("/samples/1/image/height", json!(448)),
            ("/samples/1/image/frame", json!(0)),
            ("/samples/0/image/sha256", json!("bad")),
            ("/samples/0/tick", json!(-1)),
            ("/samples/0/state_sha256", json!("bad")),
        ] {
            let mut bad = receipt.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(!schema.is_valid(&bad), "{path}");
        }
    }

    #[test]
    fn compares_a_sealed_display_in_tape_then_pixel_order() {
        let f = Fixture::new();
        let both = |dir: &Path| client::compare(&f.tape, &f.dir, dir, None);
        let clean = capture(&f, "display", None);
        assert_eq!(both(&clean).unwrap(), Comparison::Matched { count: 2 });
        let edited = capture(&f, "one_pixel", Some((3, (19 * 256 + 37) * 3 + 2)));
        assert_eq!(
            both(&edited).unwrap(),
            Comparison::Pixel {
                frame: 3,
                x: 37,
                y: 19
            }
        );
        let early = capture(&f, "early", Some((2, SIZE - 1)));
        assert_eq!(
            both(&early).unwrap(),
            Comparison::Pixel {
                frame: 2,
                x: 255,
                y: 223
            }
        );
        // All frames must be verified before an earlier mismatch is reported.
        fs::write(early.join("00000003.rgb"), vec![4; SIZE]).unwrap();
        assert!(both(&early).is_err());
        fs::write(f.dir.join("00000003-press.rgb"), vec![4; SIZE]).unwrap();
        assert!(both(&edited).is_err());
    }

    #[test]
    fn the_recorded_live_state_is_used_and_both_verdicts_require_every_artifact() {
        let f = Fixture::new();
        let dir = capture(&f, "display", None);
        let compare = || {
            comparison::compare(
                &f.tape,
                &f.dir,
                comparison::Source::Client {
                    dir: &dir,
                    route: None,
                },
                &packs(),
            )
        };
        let report = compare().unwrap();
        assert!(!report.is_clean());
        assert!(report.summary().contains("2/2 points differ"));
        let path = dir.join("00000003.state.json");
        let bytes = fs::read(&path).unwrap();
        let mut changed: Value = serde_json::from_slice(&bytes).unwrap();
        changed["gold"] = json!(u32::MAX);
        fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(compare().is_err());
        assert!(client::compare(&f.tape, &f.dir, &dir, None).is_err());
        fs::write(path, bytes).unwrap();
        let other = f.dir.join("different");
        fs::create_dir(&other).unwrap();
        let plan = Plan::read(&f.tape).unwrap();
        assert!(client::states(&plan, &dir, &[other], None).is_err());
        fs::remove_file(dir.join("00000002.rgb")).unwrap();
        assert!(compare().is_err());
    }

    #[test]
    fn a_resealed_display_cannot_relabel_a_frame_tick_tape_or_file() {
        let f = Fixture::new();
        let dir = capture(&f, "display", None);
        let path = dir.join("client.json");
        let before: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for (key, bad) in [
            ("/version", json!(2)),
            ("/clock", json!("later")),
            ("/format", json!("RGBX")),
            ("/reference_seed", json!(42)),
            ("/tape_sha256", json!(digest(b"other tape"))),
            ("/producer/binary_sha256", json!("not a digest")),
            ("/producer/pack_sha256", json!([])),
            ("/samples/0/tick", json!(1)),
            ("/samples/1/tick", json!(2)),
            ("/samples/0/image/frame", json!(3)),
            ("/samples/1/image/width", json!(512)),
            ("/samples/1/image/sha256", json!(digest(b"other image"))),
            ("/samples/1/state_sha256", json!(digest(b"other state"))),
            ("/samples", json!([before["samples"][0]])),
        ] {
            let mut value = before.clone();
            *value.pointer_mut(key).unwrap() = bad;
            let bytes = serde_json::to_vec(&value).unwrap();
            fs::write(&path, &bytes).unwrap();
            fs::write(dir.join("client.sha256"), format!("{}\n", digest(&bytes))).unwrap();
            assert!(
                client::compare(&f.tape, &f.dir, &dir, None).is_err(),
                "{key}"
            );
        }
        fs::write(&path, serde_json::to_vec(&before).unwrap()).unwrap();
        assert!(client::compare(&f.tape, &f.dir, &dir, None).is_err());
    }

    #[test]
    fn display_output_is_exclusive_ordered_and_sealed_only_when_complete() {
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let dir = f.dir.join("display");
        let schedule = client::Schedule::new(&plan, None).unwrap();
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        assert!(Writer::create(&schedule, &dir).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let rgb = vec![2; SIZE];
        assert!(writer.sample(2, &state(0), &rgb[1..]).is_err());
        assert!(writer.sample(3, &state(0), &rgb).is_err());
        assert!(writer.sample(2, &state(1), &rgb).is_err());
        writer.sample(2, &state(0), &rgb).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(fs::read(dir.join("00000002.rgb")).unwrap(), rgb);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            for entry in fs::read_dir(&dir).unwrap() {
                assert_eq!(
                    entry.unwrap().metadata().unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        assert!(writer.sample(2, &state(0), &rgb).is_err());
        assert!(writer.finish(producer()).is_err());
        assert!(!dir.join("client.sha256").exists());
        let dir = f.dir.join("paused");
        let schedule = client::Schedule::new(&plan, None).unwrap();
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        writer.sample(2, &state(0), &rgb).unwrap();
        writer.sample(3, &state(0), &vec![3; SIZE]).unwrap();
        writer.finish(producer()).unwrap();
        assert_eq!(
            client::compare(&f.tape, &f.dir, &dir, None).unwrap(),
            Comparison::Matched { count: 2 }
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_an_identical_display_image_is_rejected_on_write_and_read() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let good = capture(&f, "display", None);
        let image = good.join("00000002.rgb");
        let dir = f.dir.join("another");
        let schedule = client::Schedule::new(&plan, None).unwrap();
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        symlink(&image, dir.join("00000002.rgb")).unwrap();
        assert!(writer.sample(2, &state(0), &vec![8; SIZE]).is_err());
        assert_eq!(fs::read(&image).unwrap(), vec![2; SIZE]);
        fs::remove_file(&image).unwrap();
        symlink(f.dir.join("00000002-start.rgb"), &image).unwrap();
        assert!(client::compare(&f.tape, &f.dir, &good, None).is_err());
    }

    #[test]
    fn status_banner_provenance_is_sealed_and_defaults_true_for_legacy_v1_manifests() {
        let f = Fixture::new();
        let plan = Plan::read(&f.tape).unwrap();
        let dir = f.dir.join("hidden-banner");
        let schedule = client::Schedule::new(&plan, None).unwrap();
        let mut writer = Writer::create(&schedule, &dir).unwrap();
        for (tick, frame) in plan.checkpoints().enumerate() {
            writer
                .sample(frame, &state(tick as u64), &vec![frame as u8; SIZE])
                .unwrap();
        }
        writer
            .finish(Producer {
                status_banner: false,
                ..producer()
            })
            .unwrap();

        let manifest_path = dir.join("client.json");
        let seal_path = dir.join("client.sha256");
        let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["producer"]["status_banner"], json!(false));
        assert_eq!(
            client::compare(&f.tape, &f.dir, &dir, None).unwrap(),
            Comparison::Matched { count: 2 }
        );

        // Editing status_banner without resealing breaks the manifest seal.
        let mut tampered = manifest.clone();
        tampered["producer"]["status_banner"] = json!(true);
        fs::write(&manifest_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(client::compare(&f.tape, &f.dir, &dir, None).is_err());

        // Legacy v1 manifests omitting status_banner remain verifiable and default to true.
        let mut legacy = manifest.clone();
        legacy["producer"]
            .as_object_mut()
            .unwrap()
            .remove("status_banner");
        let parsed: Producer = serde_json::from_value(legacy["producer"].clone()).unwrap();
        assert!(parsed.status_banner);
        let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
        fs::write(&manifest_path, &legacy_bytes).unwrap();
        fs::write(&seal_path, format!("{}\n", digest(&legacy_bytes))).unwrap();
        assert_eq!(
            client::compare(&f.tape, &f.dir, &dir, None).unwrap(),
            Comparison::Matched { count: 2 }
        );

        // Non-boolean status_banner fails even when resealed.
        let mut invalid = manifest;
        invalid["producer"]["status_banner"] = json!("false");
        let invalid_bytes = serde_json::to_vec(&invalid).unwrap();
        fs::write(&manifest_path, &invalid_bytes).unwrap();
        fs::write(&seal_path, format!("{}\n", digest(&invalid_bytes))).unwrap();
        assert!(client::compare(&f.tape, &f.dir, &dir, None).is_err());
    }
}
