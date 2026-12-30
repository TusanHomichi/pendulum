# Pendulum

An unofficial, MIT-licensed, 100% Rust + Bevy clean-room engine reimplementation targeting *Chrono Trigger* (US SNES v1.0, user-supplied ROM required)—built to play natively on modern hardware and be **modded top to bottom** so creators can remix vanilla or build brand-new stories.

> **Disclaimer & asset policy:** Pendulum is an independent clean-room project and is **not affiliated with or endorsed by Square Enix**. **No game assets or ROM data are distributed in this repository or in releases.** Pendulum ships original MIT `packs/sandbox` and `packs/template` packs so you can run, test, and mod the engine immediately. Playing *Chrono Trigger* requires supplying your own legally obtained US SNES v1.0 cartridge dump locally; Pendulum verifies and extracts it into the same open content-pack format used by mods.

| I want to… | Start here |
| --- | --- |
| **Play now** | [Quick Start](#quick-start) below |
| **Install or build mods / total conversions** | [Modding Guide](docs/MODDING.md) (`pendulum mods`, patches, `.script`, rules, WASM, themes, shaders) |
| **Build from source** | [Build from Source](#build-from-source) below |
| **Contribute code or docs** | [Contributing Guide](https://github.com/TusanHomichi/pendulum/blob/main/CONTRIBUTING.md) (works for humans & AI assistants) |
| **Understand the architecture** | [Architecture & Roadmap](docs/ARCHITECTURE.md) |
| **Verify against local cartridge captures** | [Oracle Verification Guide](https://github.com/TusanHomichi/pendulum/blob/main/docs/ORACLE.md) |
| **Work on it with a coding agent** | [AGENTS.md](https://github.com/TusanHomichi/pendulum/blob/main/AGENTS.md) |

## Features & Current State

- **Play *Chrono Trigger* natively (user ROM required)**: Pure-Rust US SNES v1.0 HiROM verifier and importer (`pendulum-import`) extracts characters, enemies, supported enemy AI rules, items, shops, techs, eras, maps, tilesets, palettes, sprites, 48×48 portraits, 12×12 VWF font, dialogue, decompiled Bank C0 `.script` events (with some opcodes approximated or metadata-only/unsupported), and SPC700 music/SFX alongside clean-room retail minigame and ending descriptors into an editable `base` pack. Full front-door flow (title, naming, continue, New Game+, branching endings), seamless on-map ATB combat, Mode 7 overworld/flight/racing, and pad-driven campaign verification chapters (continuous early chapters plus checkpoint-seeded late chapters) are implemented.
- **100% Rust + Bevy 0.20**: Native builds across Linux (`x86_64` / `aarch64`, including handhelds/Steam Deck), macOS (Apple Silicon / Intel), and Windows—no Python pipeline and no engine FFI boundary.
- **Shared `reborn-kit` modding stack (Phases 0–4)**:
  - Open layered Content Packs (`mod.json` + JSON tables with 35 auto-generated JSON Schemas, PNG sprites/tilesets, `.script` event DSL, Tiled `.tmj` round-tripping, and `.spc`/`.ogg`/`.flac`/`.wav` audio) supporting both addon overlays and standalone Total Conversions (`packs/template`).
  - Deterministic `kit-expr` formula & rule-table overrides (`rules/*.json`), `kit-runtime` 5-phase hooks & `kit-script` coroutines, atomic `kit-state` sidecar saves, and sandboxed `kit-wasm` (`wasmi`) subsystem providers.
  - Presentation-only `themes/*.json` (with immutable `UiTrustZone::TrustedOverlay` isolation for recovery/launcher/mod-manager screens), `audio_cues/*.json`, and Naga-validated `shaders/*.wgsl` (`post.crt`, `battle.effect`) that preserve vanilla save slots.
  - Unified `pendulum mods <inspect|validate|scaffold>` CLI alongside multi-error `validate --strict --json`, `inspect --json`, and event-driven `--dev` hot-reload.
- **Authentic audio & modern display/controls**: Pure-Rust `s-apu` SPC700/S-DSP synthesis sharing one live N-SPC APU between music and bank SFX, plus `kit-audio` `.ogg`/`.flac`/`.wav` overrides; 4:3 square, 8:7 SNES CRT, or widescreen aspect with smart room pillarboxing; integer or sharp-bilinear scaling; WGSL CRT post-process shaders (`Crisp Raw` / `CRT Subtle` / `CRT Classic`); 60Hz snapped or smooth high-refresh pacing; pixel vs. HD font; Turbo toggle (`F4` / `R2`, remappable); full keyboard (`Confirm`, `Cancel`, `Menu`, `Settings`, directions, `Turbo`) and gamepad remapping with Nintendo confirm/cancel auto-swap and configurable button glyphs; and an in-game Mod Load-Order Manager (`F3`).
- **Verifiable Bevy-free core**: All simulation and mod execution live in pure-Rust `pendulum-core` (enforced Bevy-free in CI), checked in CI with synthetic 65C816 model checks and software Vulkan (Mesa Lavapipe) display tests, and locally cross-checkable against out-of-tree `jgenesis` SNES captures ([docs/ORACLE.md](https://github.com/TusanHomichi/pendulum/blob/main/docs/ORACLE.md)).

## Quick Start

### Play Chrono Trigger (Pre-built Release)

1. Download the release archive for your platform from [GitHub Releases](https://github.com/TusanHomichi/pendulum/releases) and extract it.
2. Verify and extract your own legally obtained US SNES v1.0 ROM (`*.sfc` / `*.smc`) into `packs/base` alongside the binaries (use `pendulum-import.exe` / `pendulum.exe` on Windows):

```sh
./pendulum-import import <path/to/rom.sfc> --out packs/base
./pendulum
```

Launching `./pendulum` without an existing `packs/base` opens the first-launch ROM launcher overlay over the bundled MIT `sandbox` demo pack, where you can import a ROM placed in `roms/`, open the Mod Manager, or launch the `sandbox` demo directly (or pass `--pack packs/sandbox` to skip the launcher).

### Build from Source

You need [rustup](https://rustup.rs/) (automatically activates the pinned Rust toolchain in [`rust-toolchain.toml`](https://github.com/TusanHomichi/pendulum/blob/main/rust-toolchain.toml)) and a system C linker. On Linux, install the audio, input, Wayland, and Vulkan development libraries listed in [`.github/workflows/ci.yml`](https://github.com/TusanHomichi/pendulum/blob/main/.github/workflows/ci.yml) (`pkg-config`, `libasound2-dev`, `libxkbcommon-dev`, `libudev-dev`, `libvulkan-dev`, `libwayland-dev`, plus `mesa-vulkan-drivers` for software Vulkan tests).

```sh
cargo test --workspace --locked
cargo run -p pendulum-client
```

To verify, audit, or extract a locally supplied US SNES v1.0 ROM into a gitignored `packs/base` from source:

```sh
cargo run -p pendulum-importer --bin pendulum-import -- verify <path/to/rom.sfc>
cargo run -p pendulum-importer --bin pendulum-import -- import <path/to/rom.sfc> --out packs/base
```

### Modding, Inspection & Hot-Reload

```sh
# Unified reborn-kit mod catalog CLI
cargo run -p pendulum-client -- mods scaffold packs/my_addon --id my_addon --name "My Addon" --kind overlay --base-id sandbox --schemas-path ../../schemas
cargo run -p pendulum-client -- mods validate --pack packs/sandbox --pack packs/my_addon
cargo run -p pendulum-client -- mods inspect --pack packs/sandbox --pack packs/my_addon --json

# Full starter pack scaffold (includes sample maps, scripts, and data)
cargo run -p pendulum-client -- new-pack packs/my_story --id my_story --name "My Story" --total-conversion
cargo run -p pendulum-client -- validate packs/my_story --strict
cargo run -p pendulum-client -- --dev --pack packs/my_story
```

Inside the running client, press `Esc` / `F1` to open tabbed Settings (`General`, `Keyboard`, `Gamepad` — display shader, scaling, aspect ratio, pixel vs. HD font, fullscreen, VSync, audio source/volumes, Wait/Active ATB, text speed, plus full keyboard and gamepad remapping); `F2` for the Launcher; `F3` for the Mod & Load-Order Manager (`--packs-dir` defaults to `packs/`); `F4` (default, remappable) for Turbo; and in `--dev` mode, `F5` to force reload or `F6` to toggle auto-reload. Gamepads and handheld controllers work out of the box (D-pad/left stick, face-button confirm/cancel with Nintendo auto-swap and automatic glyphs, shoulder tab switching, `Start` for Settings, `Select` for Launcher, `R2` for Turbo — all customizable in Settings -> Gamepad).

Pass `--hide-status-banner` to omit the top-left status banner for a single run without modifying `settings.json`.

With `--dev`, the debounced watcher filters paths **inside** each mounted pack (ignoring `target/`, editor backup/temp suffixes such as `.bak`/`.tmp` case-insensitively, caches, and OS metadata while reloading on renames into pack files).

To author or edit pack maps visually in Tiled (`.tmj`):

```sh
cargo run -p pendulum-client -- tmj export packs/sandbox/maps --out target/tmj
cargo run -p pendulum-client -- tmj import target/tmj --out packs/my_mod/maps
```

### Local Verification

Run the native CI checks locally (see [`.github/workflows/ci.yml`](https://github.com/TusanHomichi/pendulum/blob/main/.github/workflows/ci.yml) and [CONTRIBUTING.md](https://github.com/TusanHomichi/pendulum/blob/main/CONTRIBUTING.md)):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check licenses sources
```

### Release Packaging & Native Builds

Tagging `v*` (or dispatching [`.github/workflows/release.yml`](https://github.com/TusanHomichi/pendulum/blob/main/.github/workflows/release.yml)) builds native portable bundles across Linux (`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`), macOS (`aarch64-apple-darwin` and `x86_64-apple-darwin`), and Windows (`x86_64-pc-windows-msvc`), alongside `SHA256SUMS.txt`.

Each bundle ships `pendulum`, `pendulum-import`, `packs/sandbox`, `packs/template`, `schemas/`, `docs/ARCHITECTURE.md`, `docs/MODDING.md`, `README.md`, and `LICENSE`—strictly excluding dev-only `pendulum-oracle` and `pendulum-readback` binaries and any ROM or `packs/base` assets. When neither `packs/sandbox` nor `packs/base` exists in the current working directory, `pendulum` automatically falls back to resolving `packs/`, `roms/`, `saves/`, and `settings.json` relative to the executable directory (when `packs/sandbox` or `packs/base` is present there) unless overridden on the CLI.

## License

MIT — see [LICENSE](LICENSE).
