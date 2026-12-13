use std::process::Command;

use serde_json::{Value, json};

fn oracle() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pendulum-oracle"));
    command.env_remove("SNES_ROM");
    command
}

#[test]
fn the_cli_exports_distinct_v1_schemas_without_a_cartridge() {
    for (kind, fields) in [
        ("tape", ["seed", "runs", "checkpoints"]),
        (
            "frame-receipts",
            ["recording_sha256", "tape_sha256", "frames"],
        ),
        ("manifest", ["tape_sha256", "driver_sha256", "checkpoints"]),
    ] {
        let output = oracle().args(["capture-schema", kind]).output().unwrap();
        assert!(
            output.status.success(),
            "capture-schema {kind}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let schema: Value = serde_json::from_slice(&output.stdout).expect("JSON on stdout");
        let required = schema["required"].as_array().unwrap();
        for field in fields {
            assert!(
                required.contains(&json!(field)),
                "{kind} must require {field}"
            );
        }
        let version = &schema["properties"]["version"];
        assert_eq!(version["minimum"], 1);
        assert_eq!(version["maximum"], 1);
    }
}

#[test]
fn recording_and_offline_verification_reject_conflicting_pad_directions() {
    let dir = std::env::temp_dir().join(format!("pendulum-tape-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let tape = dir.join("input.json");
    let recording = dir.join("recording");
    let input = json!({
        "version": 1, "seed": 0,
        "runs": [{"frames": 1, "pad": 0x30}],
        "checkpoints": [{"frame": 1, "name": "first"}],
    });
    std::fs::write(&tape, input.to_string()).unwrap();

    // Validation must run before either the driver or the recording is accessed.
    let record = oracle()
        .env("SNES_ROM", dir.join("absent"))
        .args(["record", "--driver", "missing-driver", "--tape"])
        .arg(&tape)
        .arg("--out")
        .arg(&recording)
        .output()
        .unwrap();
    let verify = oracle()
        .args(["verify-recording", "--tape"])
        .arg(&tape)
        .arg("--dir")
        .arg(&recording)
        .output()
        .unwrap();
    let receipts = oracle()
        .args(["frame-receipts", "--tape"])
        .arg(&tape)
        .arg("--dir")
        .arg(&recording)
        .arg("--out")
        .arg(dir.join("receipt.json"))
        .output()
        .unwrap();
    let compare = oracle()
        .args(["compare-frames", "--tape"])
        .arg(&tape)
        .arg("--dir")
        .arg(&recording)
        .arg("--repeat")
        .arg(dir.join("repeat"))
        .output()
        .unwrap();
    assert!(!recording.exists());
    std::fs::remove_file(tape).unwrap();
    std::fs::remove_dir(dir).unwrap();
    for output in [record, verify, receipts, compare] {
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("controller mask"), "{error}");
    }
}
