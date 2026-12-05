# Pendulum

An MIT-licensed, 100% Rust + Bevy native engine for classic 16-bit time-travel ATB JRPGs—built to run cleanly on modern hardware and be **modded top to bottom** so creators can tell brand-new stories in that universe.

> **No game assets are distributed in this repository.** Pendulum ships an original MIT `sandbox` demo pack so you can run and mod the engine immediately. Playing classic ROM content requires supplying your own legally obtained cartridge dump locally; Pendulum extracts it into the same open content-pack format used by mods.

## Features (Planned & In Progress)

- **100% Rust + Bevy 0.20**: Pure Rust workspace—no Python extraction pipeline, no engine FFI boundary.
- **Vanilla as "Mod #0"**: Open, layered Content Packs (`JSON` tables with auto-generated JSON Schemas, `PNG` sprites/tilesets, readable `.script` event files, and `.spc`/`.ogg` audio).
- **Lifted 1995 limits**: String IDs everywhere, arbitrary map sizes, named story flags, unlimited party/techs/endings, and both indexed-palette and RGBA artwork.
- **First-class player options**: 4:3 square pixels, authentic 8:7 SNES CRT aspect, or true widescreen with smart room pillarboxing; integer or sharp-bilinear scaling; optional CRT scanline shader; 60Hz pixel-snapped or smooth high-refresh interpolation; pixel vs. HD font; SPC700 vs. orchestrated audio overrides; full input remapping; and an in-game mod load-order manager.

## Architecture & Roadmap

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the crate layout, pack schema, rendering pipeline, and milestone roadmap.

## Quick Start

With Nix flakes enabled:

```sh
nix develop
cargo test --workspace
cargo run -p pendulum-client
```

Or run the full verification gate:

```sh
nix flake check
```

## License

MIT — see [LICENSE](LICENSE).
