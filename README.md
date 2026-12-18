# Pendulum

An unofficial, MIT-licensed, 100% Rust + Bevy clean-room engine reimplementation for *Chrono Trigger* (US SNES v1.0, user-supplied ROM required)—built to run natively on modern hardware and be **modded top to bottom** so creators can remix vanilla or tell brand-new stories.

> **Disclaimer & asset policy:** Pendulum is an independent clean-room project and is **not affiliated with or endorsed by Square Enix**. **No game assets or ROM data are distributed in this repository or in releases.** Pendulum ships an original MIT `sandbox` demo pack so you can run and mod the engine immediately. Playing *Chrono Trigger* requires supplying your own legally obtained US SNES v1.0 cartridge dump locally; Pendulum verifies and extracts it into the same open content-pack format used by mods.

## Features

- **Play *Chrono Trigger* natively (user ROM required)**: Pure-Rust US SNES v1.0 ROM verifier and importer (`pendulum-import`) extracts characters, enemies, items, shops, techs, maps, tilesets, palettes, sprites, dialogue, decompiled `.script` events, and SPC700 music/SFX into an editable `base` pack, validated by `pendulum validate --strict` (with core simulation behavior cross-checked in CI via synthetic ROM fixtures against a dev-only 65c816 oracle).
- **100% Rust + Bevy 0.20**: Native builds across Linux (`x86_64` / `aarch64`), macOS (Apple Silicon / Intel), and Windows—no Python extraction pipeline, no engine FFI boundary.
- **Vanilla as "Mod #0"**: Open, layered Content Packs (`JSON` tables with auto-generated JSON Schemas, `PNG` sprites/tilesets, readable `.script` event files, Tiled `.tmj` round-tripping, and `.spc`/`.ogg`/`.flac`/`.wav` audio) supporting both *Chrono Trigger* addon mods and standalone Total Conversions (`packs/template`).
- **Lifted 1995 SNES limits**: String IDs everywhere, arbitrary map sizes, named story flags, unlimited party/techs/endings, and both indexed-palette and full RGBA artwork.
- **Modern display, audio, and controller support**: 4:3 square pixels, authentic 8:7 SNES CRT aspect, or true widescreen with smart room pillarboxing; integer or sharp-bilinear scaling; WGSL CRT post-process shaders (`Crisp Raw` / `CRT Subtle` / `CRT Classic`); 60Hz pixel-snapped or smooth high-refresh interpolation; pixel vs. HD font; SPC700 synthesis or orchestrated audio overrides; Turbo toggle; keyboard + gamepad/handheld controller remapping with automatic button glyphs; and an in-game Mod & Load-Order Manager.

## Architecture & Roadmap

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the crate layout, pack schema, rendering pipeline, and milestone roadmap, and [docs/MODDING.md](docs/MODDING.md) for creating *Chrono Trigger* addon mods, standalone Total Conversions (`packs/template`), `.script` authoring, and validation.

## Quick Start

### Play Chrono Trigger (Pre-built Release)

1. Download the release archive for your platform from GitHub Releases and extract it.
2. Verify and extract your own legally obtained US SNES v1.0 ROM (`*.sfc` / `*.smc`) into `packs/base` alongside the binaries (use `pendulum-import.exe` / `pendulum.exe` on Windows):

```sh
./pendulum-import import <path/to/rom.sfc> --out packs/base
./pendulum
```

Launching `./pendulum` without an existing `packs/base` opens the first-launch ROM launcher overlay over the bundled MIT `sandbox` demo pack, where you can import a ROM placed in `roms/`, open the Mod Manager, or launch the `sandbox` demo directly (or pass `--pack packs/sandbox` to skip the launcher).

### Build from Source

```sh
cargo test --workspace
cargo run -p pendulum-client
```

To verify and extract a locally supplied US SNES v1.0 ROM into a gitignored `base` pack from source:

```sh
cargo run -p pendulum-importer --bin pendulum-import -- verify <path/to/rom.sfc>
cargo run -p pendulum-importer --bin pendulum-import -- import <path/to/rom.sfc> --out packs/base
```

To scaffold, validate, live-reload, or manage a *Chrono Trigger* addon mod or standalone Total Conversion pack:

```sh
cargo run -p pendulum-client -- new-pack packs/my_story --id my_story --name "My Story" --total-conversion
cargo run -p pendulum-client -- validate packs/my_story --strict
cargo run -p pendulum-client -- --dev --pack packs/my_story
```

Inside the running client, press `Esc` / `F1` to tune display (`Crisp Raw` / `CRT Subtle` / `CRT Classic` WGSL post-process shader, scaling, aspect ratio, pixel vs. HD font, fullscreen, VSync), audio, Wait/Active ATB, text speed, and keybindings; press `F4` to toggle Turbo speed; press `F3` to open the in-game Mod & Load-Order Manager (`--packs-dir` defaults to `packs/`); or launch with `--dev` (`F5` force reload, `F6` toggle auto-reload) for event-driven hot-reload while editing JSON, scripts, maps, or audio. Gamepad/handheld controllers work out of the box (D-pad/left stick, face-button confirm/cancel with Nintendo swap and automatic controller glyph detection, shoulder tab switching, `Start` for Settings, `Select` for Launcher, and `R2` for Turbo).

Pass `--hide-status-banner` to omit the top-left status banner for this run.
The in-game menus and dialogue stay visible, and the option leaves your
saved settings unchanged.

With `--dev`, the watcher filters paths **inside** each mounted pack. A pack under `target/` still reloads. A `target/` directory inside that pack is ignored, along with editor files, caches, OS metadata and temporary downloads. Backup and temporary suffixes such as `.bak` and `.tmp` match regardless of ASCII case. A rename to a real pack file triggers a reload.

To author or edit pack maps visually in Tiled (`.tmj`):

```sh
cargo run -p pendulum-client -- tmj export packs/sandbox/maps --out target/tmj
cargo run -p pendulum-client -- tmj import target/tmj --out packs/my_mod/maps
```

Or run the full CI checks locally (see `.github/workflows/ci.yml`):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

### Release Packaging & Native Builds

Tagging `v*` (or triggering [`.github/workflows/release.yml`](.github/workflows/release.yml) manually via `workflow_dispatch`) builds native release binaries across Linux (`x86_64-unknown-linux-gnu` desktop/handhelds and `aarch64-unknown-linux-gnu`), macOS (`aarch64-apple-darwin` and `x86_64-apple-darwin`), and Windows (`x86_64-pc-windows-msvc`), alongside `SHA256SUMS.txt`.

Each portable bundle ships `pendulum`, `pendulum-import`, `packs/sandbox`, `packs/template`, `schemas/`, `docs/`, `README.md`, and `LICENSE`—strictly excluding the dev-only `pendulum-oracle` crate and any user-supplied ROM or extracted `base` pack data. When launched from outside a source tree (such as double-clicking a release bundle), `pendulum` automatically falls back to resolving `packs/`, `roms/`, `saves/`, and `settings.json` relative to the executable directory unless overridden on the CLI.

## License

MIT — see [LICENSE](LICENSE).
