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
    let out = "mismatched-route";
    let mut command = dir.command(out, &pack, 0, false);
    let path = dir.0.join("route.json");
    let file = json!({"version":1,"tape_sha256":"0".repeat(64),"runs":[],"updates":[0,0,0,0,0,0]});
    fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let result = command.arg("--route").arg(&path).output().unwrap();
    assert!(!result.status.success());
    assert!(!dir.0.join(out).exists());
}

#[test]
fn invalid_content_cannot_claim_the_recording_directory() {
    let dir = Scratch::new();
    let pack = dir.0.join("empty");
    fs::create_dir(&pack).unwrap();
    let r = dir.command("out", &pack, 0, false).output().unwrap();
    assert!(!r.status.success());
    assert!(
        !dir.0.join("out").exists(),
        "invalid pack left a recording behind"
    );
}

#[cfg(unix)]
#[test]
fn the_first_pack_hash_precedes_database_loading() {
    // The empty base will fail to load. A link inside the overlay must
    // fail the initial hash first, before startup can consume any pack.
    let dir = Scratch::new();
    let base = dir.0.join("base");
    let overlay = dir.0.join("mod");
    fs::create_dir(&base).unwrap();
    fs::create_dir(&overlay).unwrap();
    std::os::unix::fs::symlink(&base, overlay.join("link")).unwrap();
    let result = dir
        .command("out", &base, 0, false)
        .arg("--pack")
        .arg(&overlay)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("cannot list mounted pack"), "{error}");
    assert!(!dir.0.join("out").exists());
    assert_eq!(fs::read_link(overlay.join("link")).unwrap(), base);
}

#[test]
fn a_capture_cannot_replace_or_contain_an_input_even_through_a_mount_link() {
    let dir = Scratch::new();
    let pack = dir.0.join("source");
    let overlay = dir.0.join("mounted/extra");
    fs::create_dir(&pack).unwrap();
    fs::create_dir_all(&overlay).unwrap();
    fs::write(overlay.join("keep"), b"unchanged").unwrap();
    let reject = |out: &str, second: &Path| {
        let result = dir
            .command(out, &pack, 0, false)
            .arg("--pack")
            .arg(second)
            .output()
            .unwrap();
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains("outside the mounted packs") && error.contains("overlap"),
            "{error}"
        );
    };
    reject("source", &overlay);
    reject("mounted", &overlay);
    #[cfg(unix)]
    {
        let holder = dir.0.join("links");
        fs::create_dir(&holder).unwrap();
        let alias = holder.join("data");
        std::os::unix::fs::symlink(&overlay, &alias).unwrap();
        reject("links", &alias);
        assert_eq!(fs::read_link(alias).unwrap(), overlay);
    }
    assert_eq!(fs::read(overlay.join("keep")).unwrap(), b"unchanged");
    assert_eq!(fs::read_dir(overlay).unwrap().count(), 1);
    assert!(fs::read_dir(pack).unwrap().next().is_none());
}

#[test]
fn help_lists_hide_status_banner_and_refusals_still_fire_with_it() {
    let help = Command::new(env!("CARGO_BIN_EXE_pendulum-readback"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        stdout.contains("--hide-status-banner"),
        "missing --hide-status-banner in help:\n{stdout}"
    );

    let dir = Scratch::new();
    let pack = dir.0.join("pack");
    fs::create_dir(&pack).unwrap();
    let result = dir
        .command("select-clean", &pack, 512, false)
        .arg("--hide-status-banner")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("unsupported input"));
    assert!(!dir.0.join("select-clean").exists());
}

#[test]
#[ignore = "needs a software Vulkan adapter selected as documented in the verification guide"]
fn the_same_display_and_live_state_survive_another_boot_and_extra_readbacks() {
    fn diff_pixels(a: &[u8], b: &[u8]) -> Vec<(usize, usize)> {
        assert_eq!(a.len(), 256 * 224 * 3);
        assert_eq!(b.len(), 256 * 224 * 3);
        let mut diffs = Vec::new();
        for y in 0..224 {
            for x in 0..256 {
                let i = (y * 256 + x) * 3;
                if a[i..i + 3] != b[i..i + 3] {
                    diffs.push((x, y));
                }
            }
        }
        diffs
    }

    let dir = Scratch::new();
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
    let read = |name: &str, file: &str| fs::read(dir.0.join(name).join(file)).unwrap();
    let receipt = |name: &str| serde_json::from_slice::<Value>(&read(name, "client.json")).unwrap();
    let executable = fs::File::open(env!("CARGO_BIN_EXE_pendulum-readback")).unwrap();
    let binary_sha256 = kit_oracle::sha256_reader(executable).unwrap();

    // Prepare the independent routed capture up front so all 9 subprocesses can execute
    // concurrently across worker threads (bounded so Lavapipe never thrashes on small runners).
    let updates = [3_usize, 30, 31, 31, 33, 34];
    let mut routed_cmd = dir.command("routed", &pack, 512, false);
    let route = json!({
        "version":1, "tape_sha256":kit_oracle::sha256(&fs::read(dir.0.join("routed.input.json")).unwrap()),
        "runs":[{"frames":30,"pad":16},{"frames":1,"pad":4},{"frames":3,"pad":0}],
        "updates":updates,
    });
    let route_path = dir.0.join("route.json");
    let route_bytes = serde_json::to_vec(&route).unwrap();
    fs::write(&route_path, &route_bytes).unwrap();
    routed_cmd
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .arg("--route")
        .arg(&route_path);

    let entry_specs = [
        ("first", 4_u16, true),
        ("again", 4, true),
        ("dense", 4, true),
        ("neutral", 0, true),
        ("settings", 256, true),
        ("clean_neutral", 0, false),
        ("clean_menu", 4, false),
        ("clean_settings", 256, false),
    ];
    let mut jobs: Vec<(&str, Command)> = entry_specs
        .iter()
        .map(|&(name, pad, banner)| {
            let mut cmd = dir.command(name, &pack, pad, name == "dense");
            cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
            if !banner {
                cmd.arg("--hide-status-banner");
            }
            if matches!(name, "again" | "clean_menu") {
                cmd.env("LP_NUM_THREADS", "1");
            }
            (name, cmd)
        })
        .collect();
    jobs.push(("routed", routed_cmd));

    let concurrency = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 4);
    let queue = std::sync::Mutex::new(jobs.into_iter());
    let failures: Vec<(String, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..concurrency)
            .map(|_| {
                scope.spawn(|| {
                    let mut errs = Vec::new();
                    loop {
                        let next = queue.lock().unwrap().next();
                        let Some((name, mut cmd)) = next else {
                            break;
                        };
                        let result = cmd.output().unwrap();
                        if !result.status.success() {
                            errs.push((
                                name.to_string(),
                                String::from_utf8_lossy(&result.stderr).into_owned(),
                            ));
                        }
                    }
                    errs
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("readback worker panicked"))
            .collect()
    });
    assert!(
        failures.is_empty(),
        "pendulum-readback failed: {failures:?}"
    );

    for (name, _, banner) in entry_specs {
        let manifest = receipt(name);
        assert_eq!(manifest["producer"]["binary_sha256"], binary_sha256);
        assert_eq!(manifest["producer"]["backend"], "Vulkan");
        assert_eq!(manifest["producer"]["device_type"], "Cpu");
        assert_eq!(manifest["producer"]["status_banner"], json!(banner));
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
    // Pair six reference samples to independent updates, including a
    // repeated boundary and one that follows several initial steps. The
    // reference's Select is unsupported by this client and must not leak
    // into the new run. Every image and state comes from the same Bevy
    // path as the dense entry capture above.
    let routed = receipt("routed");
    assert_eq!(routed["clock"]["native_route"]["updates"], json!(updates));
    assert_eq!(
        routed["clock"]["native_route"]["route_sha256"],
        kit_oracle::sha256(&route_bytes)
    );
    for (point, update) in updates.into_iter().enumerate() {
        let sample = &routed["samples"][point];
        assert_eq!(sample["tick"], dense["samples"][update]["tick"]);
        let frame = sample["image"]["frame"].as_u64().unwrap();
        for ext in ["rgb", "state.json"] {
            let at = read("routed", &format!("{frame:08}.{ext}"));
            let expected = read("dense", &format!("{:08}.{ext}", update + 1));
            assert!(at == expected, "point {point}, update {update}, {ext}");
        }
    }

    // Repeatability before diverging frame-32 input, and state invariance vs default runs.
    for frame in ["00000001.rgb", "00000031.rgb"] {
        assert!(read("clean_neutral", frame) == read("clean_menu", frame));
        assert!(read("clean_neutral", frame) == read("clean_settings", frame));
    }
    for frame in [1, 31, 32, 33, 34, 35] {
        let state_file = format!("{frame:08}.state.json");
        assert_eq!(
            read("clean_neutral", &state_file),
            read("neutral", &state_file)
        );
        assert_eq!(read("clean_menu", &state_file), read("first", &state_file));
        assert_eq!(
            read("clean_settings", &state_file),
            read("settings", &state_file)
        );
    }
    // Positive control: default vs hidden differs strictly inside the top-left StatusBanner box.
    for frame in ["00000001.rgb", "00000032.rgb"] {
        let diffs = diff_pixels(&read("neutral", frame), &read("clean_neutral", frame));
        assert!(!diffs.is_empty(), "expected StatusBanner diff in {frame}");
        assert!(
            diffs.iter().any(|&(x, y)| x >= 12 && (12..40).contains(&y)),
            "expected StatusBanner pixels in x>=12, y=12..40 for {frame}"
        );
        assert!(
            diffs.iter().all(|&(x, y)| x >= 12 && (12..64).contains(&y)),
            "unexpected pixel change outside StatusBanner region in {frame}"
        );
    }
    // Negative control: Field Menu and Settings still render onto UiCamera when banner is hidden.
    let menu_diffs = diff_pixels(
        &read("clean_neutral", "00000032.rgb"),
        &read("clean_menu", "00000032.rgb"),
    );
    assert!(
        menu_diffs.iter().any(|&(_, y)| y >= 64),
        "Field Menu overlay must remain visible below StatusBanner region"
    );
    let settings_diffs = diff_pixels(
        &read("clean_neutral", "00000032.rgb"),
        &read("clean_settings", "00000032.rgb"),
    );
    assert!(
        settings_diffs.iter().any(|&(_, y)| y >= 64),
        "Settings overlay must remain visible below StatusBanner region"
    );
    assert!(read("clean_menu", "00000032.rgb") != read("clean_settings", "00000032.rgb"));
    // Below the status banner, the Field Menu capture matches the default run bit-for-bit.
    let menu_vs_default = diff_pixels(
        &read("first", "00000032.rgb"),
        &read("clean_menu", "00000032.rgb"),
    );
    assert!(!menu_vs_default.is_empty());
    assert!(
        menu_vs_default
            .iter()
            .all(|&(x, y)| x >= 12 && (12..64).contains(&y))
    );
    assert!(!dir.0.join("clean_neutral/session/settings.json").exists());
    assert!(!dir.0.join("settings.json").exists());
}
