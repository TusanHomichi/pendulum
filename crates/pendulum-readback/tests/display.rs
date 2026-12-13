//! Run the full display test with the software Vulkan driver selected in
//! the verification guide. The command-line refusals require no adapter.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pendulum-readback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self, out: &str, pack: &Path, pad: u16, dense: bool) -> Command {
        let path = self.0.join(format!("{out}.input.json"));
        let frames = if dense {
            (1..=35).collect::<Vec<_>>()
        } else {
            vec![1, 31, 32, 33, 34, 35]
        };
        let pins = frames
            .into_iter()
            .map(|frame| json!({"frame":frame,"name":format!("n{frame}")}))
            .collect::<Vec<_>>();
        let tape = json!({"version":1,"seed":7,"checkpoints":pins,"runs":[
           {"frames":1,"pad":0},{"frames":30,"pad":16},{"frames":1,"pad":pad},
           {"frames":3,"pad":0}
        ]});
        fs::write(&path, serde_json::to_vec(&tape).unwrap()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pendulum-readback"));
        command
            .current_dir(&self.0)
            .arg("--pack")
            .arg(pack)
            .arg("--tape")
            .arg(path)
            .arg("--out")
            .arg(self.0.join(out));
        command
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn unsupported_buttons_and_output_inside_a_mount_are_refused_before_boot() {
    let dir = Scratch::new();
    let pack = dir.0.join("pack");
    fs::create_dir(&pack).unwrap();
    for (out, button, reason) in [
        ("pack/out", 0, "outside the mounted packs"),
        ("select", 512, "unsupported input"),
        ("y", 1024, "unsupported input"),
    ] {
        let r = dir.command(out, &pack, button, false).output().unwrap();
        assert!(!r.status.success());
        assert!(String::from_utf8_lossy(&r.stderr).contains(reason));
        assert!(!dir.0.join(out).exists());
    }
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn the_same_display_and_live_state_survive_another_boot_and_extra_readbacks() {
    let dir = Scratch::new();
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let read = |name: &str, file: &str| fs::read(dir.0.join(name).join(file)).unwrap();
    let receipt = |name: &str| serde_json::from_slice::<Value>(&read(name, "client.json")).unwrap();
    for (name, pad) in [
        ("first", 4),
        ("again", 4),
        ("dense", 4),
        ("neutral", 0),
        ("settings", 256),
    ] {
        let mut cmd = dir.command(name, &pack, pad, name == "dense");
        cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        if name == "again" {
            cmd.env("LP_NUM_THREADS", "1");
        }
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let manifest = receipt(name);
        assert_eq!(manifest["producer"]["backend"], "Vulkan");
        assert_eq!(manifest["producer"]["device_type"], "Cpu");
        assert_eq!(
            read(name, "client.sha256"),
            format!("{}\n", kit_oracle::sha256(&read(name, "client.json"))).as_bytes()
        );
        for sample in manifest["samples"].as_array().unwrap() {
            let frame = sample["image"]["frame"].as_u64().unwrap();
            let pixels = read(name, &format!("{frame:08}.rgb"));
            let state = read(name, &format!("{frame:08}.state.json"));
            assert_eq!(pixels.len(), 256 * 224 * 3);
            assert_eq!(sample["image"]["sha256"], kit_oracle::sha256(&pixels));
            assert_eq!(sample["state_sha256"], kit_oracle::sha256(&state));
            assert_eq!(
                serde_json::from_slice::<Value>(&state).unwrap()["tick"],
                sample["tick"]
            );
        }
    }
    assert_eq!(read("first", "client.json"), read("again", "client.json"));
    let first = receipt("first");
    let dense = receipt("dense");
    for sample in first["samples"].as_array().unwrap() {
        let frame = sample["image"]["frame"].as_u64().unwrap();
        assert_eq!(sample, &dense["samples"][frame as usize - 1]);
    }
    assert_eq!(first["samples"][1]["tick"], 30);
    assert_eq!(first["samples"][2]["tick"], 31);
    assert_eq!(first["samples"][5]["tick"], 31);
    assert_eq!(receipt("neutral")["samples"][5]["tick"], 34);
    assert_eq!(receipt("settings")["samples"][5]["tick"], 31);
    // Opening the menu changes UI before the first paused simulation tick.
    assert_eq!(
        read("first", "00000032.state.json"),
        read("neutral", "00000032.state.json")
    );
    assert_ne!(
        read("first", "00000032.rgb"),
        read("neutral", "00000032.rgb")
    );
    assert_ne!(
        read("first", "00000032.rgb"),
        read("settings", "00000032.rgb")
    );
    assert!(!dir.0.join("settings.json").exists());
}
