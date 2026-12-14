//! Development host for unscaled, composited display captures.
//! The client binary has no dependency on the oracle or its private inputs.
use std::fs::File;
use std::path::{Path, PathBuf};

use bevy::prelude::KeyCode;
use clap::Parser;
use kit_oracle::sha256_reader;
use pendulum_client::ClientDisplayOptions;
use pendulum_client::offscreen::Offscreen;
use pendulum_oracle::capture::{
    Plan,
    client::{Producer, Schedule, Writer, pack_hashes},
};
use pendulum_oracle::{
    JOY_A, JOY_B, JOY_DOWN, JOY_L, JOY_LEFT, JOY_R, JOY_RIGHT, JOY_START, JOY_UP, JOY_X,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(about = "Read the native display from entry or a separate input route")]
struct Args {
    #[arg(long)]
    tape: PathBuf,
    /// Independent native input runs and checkpoint boundaries for this tape.
    #[arg(long)]
    route: Option<PathBuf>,
    /// Explicit root pack followed by any overlays in load order.
    #[arg(long = "pack", required = true)]
    packs: Vec<PathBuf>,
    /// New directory for this capture and its isolated game state.
    #[arg(long)]
    out: PathBuf,
    /// Hide the top-left desktop status banner while leaving in-game UI active.
    #[arg(long)]
    hide_status_banner: bool,
}

// Use the client's default bindings, including the menu's tab shortcuts.
// Select and Y can open launcher tools. Refuse them before any capture.
const KEYS: [(u16, KeyCode); 10] = [
    (JOY_LEFT, KeyCode::ArrowLeft),
    (JOY_RIGHT, KeyCode::ArrowRight),
    (JOY_UP, KeyCode::ArrowUp),
    (JOY_DOWN, KeyCode::ArrowDown),
    (JOY_A, KeyCode::KeyZ),
    (JOY_B, KeyCode::KeyX),
    (JOY_X, KeyCode::KeyC),
    (JOY_L, KeyCode::KeyQ),
    (JOY_R, KeyCode::KeyE),
    (JOY_START, KeyCode::F1),
];

struct Input {
    // At entry a held action has already had its press edge. Directions
    // apply from the first update, just as in the core-only diagnostic.
    carried: u16,
}

impl Input {
    fn new(initial: u16) -> Self {
        Self {
            carried: initial & !(JOY_DOWN | JOY_UP | JOY_LEFT | JOY_RIGHT),
        }
    }

    fn keys(&mut self, pad: u16) -> Vec<KeyCode> {
        self.carried &= pad;
        let active = pad & !self.carried;
        KEYS.iter()
            .filter_map(|&(bit, key)| (active & bit != 0).then_some(key))
            .collect()
    }
}

fn validate(schedule: &Schedule<'_>, packs: &[PathBuf], out: &Path) -> Result<()> {
    let supported = KEYS.iter().fold(0, |mask, (button, _)| mask | button);
    if (schedule.buttons() & !supported) != 0 {
        return Err("unsupported input after entry (Select or Y)".into());
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    for pack in packs {
        if parent.starts_with(pack.canonicalize()?) {
            return Err("capture output must be outside the mounted packs".into());
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let plan = Plan::read(&args.tape)?;
    let schedule = Schedule::new(&plan, args.route.as_deref())?;
    validate(&schedule, &args.packs, &args.out)?;
    let pack_sha256 = pack_hashes(&args.packs)?;
    let binary_sha256 = sha256_reader(File::open(std::env::current_exe()?)?)?;
    let mut writer = Writer::create(&schedule, &args.out)?;
    let display = ClientDisplayOptions {
        show_status_banner: !args.hide_status_banner,
    };
    let mut client =
        Offscreen::with_display_options(&args.packs, &args.out.join("session"), display)?;
    let adapter = client.adapter_receipt();
    let producer = Producer {
        binary_sha256,
        pack_sha256,
        adapter: adapter.name.clone(),
        backend: adapter.backend.as_str().to_owned(),
        device_type: adapter.device_type.as_str().to_owned(),
        driver: adapter.driver.clone(),
        driver_info: adapter.driver_info.clone(),
        status_banner: display.show_status_banner,
    };
    let (initial, mut pads) = schedule.pads()?;
    let mut input = Input::new(initial);
    let mut current = 0;
    for (frame, update) in schedule.points() {
        for _ in current..update {
            let keys = input.keys(pads.next().ok_or("input ended before sample")?);
            client.step(&keys)?;
        }
        let state = client.sim().to_save_data();
        let tick = state.tick;
        let pixels = client.rgb24()?;
        if client.rerender_rgb24()? != pixels || client.sim().to_save_data() != state {
            return Err(format!("unstable readback at frame {frame}").into());
        }
        writer.sample(frame, &state, &pixels)?;
        let overlay = if client.settings_open() {
            ", settings open"
        } else if client.menu_open() {
            ", field menu open"
        } else {
            ""
        };
        println!("tape frame {frame}, native tick {tick}{overlay}");
        current = update;
    }
    if pack_hashes(&args.packs)? != producer.pack_sha256 {
        return Err("mounted files changed during capture".into());
    }
    writer.finish(producer)?;
    println!(
        "{} display frames written: {}",
        if args.route.is_some() {
            "Native route"
        } else {
            "From-entry"
        },
        plan.checkpoints().len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_actions_at_entry_need_release_but_directions_apply_immediately() {
        let mut keys = Input::new(JOY_A | JOY_LEFT);
        assert_eq!(keys.keys(JOY_LEFT | JOY_A), [KeyCode::ArrowLeft]);
        assert_eq!(keys.keys(0), []);
        assert_eq!(keys.keys(JOY_A | JOY_L), [KeyCode::KeyZ, KeyCode::KeyQ]);
        assert_eq!(keys.keys(JOY_X | JOY_START), [KeyCode::KeyC, KeyCode::F1]);
    }

    #[test]
    fn hide_status_banner_flag_defaults_false_and_parses() {
        let default_args = Args::try_parse_from([
            "pendulum-readback",
            "--tape",
            "tape.json",
            "--pack",
            "packs/sandbox",
            "--out",
            "out",
        ])
        .expect("default readback args");
        assert!(!default_args.hide_status_banner);

        let hidden_args = Args::try_parse_from([
            "pendulum-readback",
            "--tape",
            "tape.json",
            "--pack",
            "packs/sandbox",
            "--out",
            "out",
            "--hide-status-banner",
        ])
        .expect("hidden banner readback args");
        assert!(hidden_args.hide_status_banner);
    }
}
