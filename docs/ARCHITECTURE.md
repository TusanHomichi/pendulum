# Pendulum — Architecture & Milestone Plan

> An independent, MIT-licensed, 100% Rust + Bevy clean-room engine reimplementation targeting *Chrono Trigger* (US SNES v1.0, user-supplied ROM required)—designed to play the classic campaign **and** be modded top to bottom so creators can build brand-new stories.

---

## 1. Non-Negotiable Design Principles

1. **Zero Copyrighted Assets or Third-Party Branding in the Repo**
   - Strictly MIT-licensed clean-room engine, independent and **not affiliated with or endorsed by Square Enix**. No ROM bytes, no copyrighted graphics/audio/scripts, no disassembly dumps, and no third-party trademarks in the project name, crates, binaries, or branding (nominative compatibility references in documentation are paired with a non-affiliation disclaimer).
   - Users supply their own legally obtained **US SNES v1.0 4 MB HiROM** dump of *Chrono Trigger* (headered `.smc` and unheadered `.sfc` auto-detected and verified by SHA-256).
2. **100% Rust End-to-End**
   - No Python extraction pipeline to maintain or port later, and no external engine FFI bridge.
   - The ROM importer and the game engine share the exact same `serde` data structs (`pendulum-schema`)—compiler-enforced schema parity and zero external runtime dependencies for players.
3. **Vanilla Is Just "Mod #0" (The `base` Pack)**
   - The importer compiles a user-supplied ROM into an open, human-readable **Content Pack** on disk—the exact same format third-party mods and total conversions use.
   - The repo ships an original MIT **`packs/sandbox`** pack so contributors and modders can run, test, and clone a working project with no ROM at all.
4. **Lifted 1995 Hardware Ceilings**
   - Internal engine data models use string IDs (`"hero"`, `"map.town_square"`, `"tech.whirlwind"`) rather than ROM offsets or byte indices.
   - No 4 MB bank limits, no 64 KB VRAM caps, arbitrary map sizes, unlimited named story flags/party members/techs/endings, and support for both **indexed-palette** assets (for authentic SNES palette cycling/fades) and full **RGBA** assets (for custom mod art).
5. **First-Class Player Options from Day 1**
   - Graphics, scaling, aspect ratio, shaders, audio, fonts, input remapping, and mod load order are built into the rendering and config pipeline from Milestone 0.
6. **Deterministic & Verifiable Core**
   - All game simulation runs in a pure-Rust, Bevy-free 60Hz fixed-timestep core (`pendulum-core`) that runs headlessly in `cargo test` and can be cross-checked against [local SNES reference captures](ORACLE.md).

---

## 2. Cargo Workspace Layout

Target stack: **Rust 1.100.0** (edition 2024, resolver 3) + **Bevy 0.20** (pinned in `renovate.json`; `mold` available in `nix develop`).

```text
pendulum/
├── Cargo.toml                  # Workspace manifest & shared dependency pins
├── flake.nix                   # Nix dev shell & CI gate (burrow.lib.project)
├── rust-toolchain.toml         # Pinned Rust toolchain
├── crates/
│   ├── pendulum-schema/        # Shared serde + schemars types for packs, maps, tables, scripts, settings
│   ├── pendulum-core/          # Pure Rust 60Hz deterministic sim (VFS, maps, script VM, ATB combat, saves)
│   ├── pendulum-importer/      # Pure Rust ROM verifier, LZSS decompressor & base-pack extractor
│   ├── pendulum-audio/         # Pure Rust SPC700/S-DSP interface + OGG/FLAC/WAV override mixer
│   └── pendulum-client/        # Bevy 0.20 frontend (SNES PPU render pipeline, post-process, settings UI, input)
├── packs/
│   └── sandbox/                # 100% original MIT demo/test pack (runs out of the box)
├── schemas/                    # Auto-generated *.schema.json (VS Code autocomplete for modders)
└── docs/
    └── ARCHITECTURE.md
```

### Crate Dependency Rules
* reborn-kit's `kit-diag`, `kit-pack` and `kit-settings` (pinned by commit in the workspace `Cargo.toml`) own the pack format, load order, save scoping and the settings file; they depend on no Pendulum crate.
* `pendulum-schema` → `serde`, `serde_json`, `schemars` and the kit crates only. Zero engine or Bevy deps.
* `pendulum-core` → uses `pendulum-schema`, `png`, `kit-diag`, `kit-pack`, `kit-tiled` and `kit-viewport`. It chooses SNES pixel aspect, crops the logical view to the room before fitting and centers the rounded rectangle. The kit handles fit and camera-axis arithmetic. The Tiled importer uses the kit to read properties and decode tile cells. The core owns the map schema, layer roles, bounds and integer conversion rules. **Never depends on Bevy.**
* `pendulum-importer` → depends on `pendulum-schema` and `kit-pack` (plus `sha2`, `png`). Callable both from CLI and directly inside the client launcher.
* `pendulum-audio` → wraps the clean-room `s-apu` SPC700/S-DSP crate for authentic synthesis alongside `kit-audio` for streaming stereo blocks, looping music from disk, and decoding reusable effect buffers. Pendulum selects the optional FLAC decoder alongside WAV and Ogg Vorbis.
* `pendulum-client` → thin Bevy 0.20 presentation/input shell binding `pendulum-core`, `pendulum-importer`, `pendulum-audio`, and `kit-watch` for shared hot-reload path filtering. The client owns the `notify` watcher, event-kind rules and `--dev` activation. The desktop binary and the development-only [display capture tool](ORACLE.md#read-the-native-display) use the same camera, input, and UI systems. The tool drives them with `kit-bevy-host`, which feeds key edges, steps the fixed clock and reads back the display target. Adapter selection and capture policy stay with the client. Only the tool depends on the oracle.
* The development-only `pendulum-oracle` crate checks recordings against native state. It uses `kit-oracle` from the same reborn-kit revision for RGB frame comparisons and receipts. Neither crate ships with the client.

---

## 3. Content Pack Format & Layered Modding (VFS)

Every campaign or mod—including an extracted `base` pack—is a pack in the shared reborn-kit format (the `kit-pack` crate): a `mod.json` descriptor (`id`, `version`, `kind`, `requires`, `load_after`/`load_before`, `conflicts`, and Pendulum's `game.pendulum` entry point), with roots holding their documents at their own paths:

```text
<pack_name>/
├── mod.json                    # Descriptor: id, version, kind, requires, ordering rules, entry point
├── data/
│   ├── characters.json         # Base stats, growth curves, sprite refs, tech lists
│   ├── enemies.json            # Stats, resistances, drops, AI rule refs, multi-part links
│   ├── techs.json              # Single/Dual/Triple techs, MP costs, AoE geometry, FX scripts
│   ├── items.json              # Weapons, armor, accessories, consumables, key items
│   ├── shops.json              # Shop inventories & price tables
│   ├── flags.json              # Named story flag definitions & bit-flag mappings
│   └── dialogue/
│       └── *.json              # Keyed localized string tables (easy retranslations & new scripts)
├── maps/
│   └── <map_id>.json           # 3 visual tile layers, tile priority/flip flags, collision, exits, spawns
├── scripts/
│   └── <scene_id>.script       # Human-readable event scripts (compiled to deterministic VM IR)
├── tilesets/*.png              # Indexed PNG (palette cycling) or RGBA PNG (mods)
├── sprites/                    # Sprite sheets (*.png) + animation documents (*.json)
├── palettes/*.json             # Named 16-color/256-color palettes & cycling definitions
├── fonts/                      # Pixel bitmap font + optional TTF/OTF HD font
└── audio/
    ├── music/                  # Extracted .spc / N-SPC banks OR mod .ogg/.flac overrides
    └── sfx/                    # Extracted BRR/SPC SFX OR mod .wav/.ogg overrides
```

### How Pack Layering Works
The kit's resolver alone decides the load order: the root (base, sandbox, or an enabled total conversion replacing it), then enabled overlays in the player's order, moved only as far as their rules demand; a list breaking a rule, missing a requirement, or naming two packs with one ID is refused with the reason (see [MODDING.md](MODDING.md#3-load-order)). `pendulum-core` describes Pendulum's content to the kit (tables, dialogue, the open map/palette/sprite-animation families, record-key rules) and decodes what the kit composes:
* **Overlays** change earlier packs through `patches/<path>` (sparse, field-level patches with `$add`/`$delete`; a new family member or dialogue file is added whole) and `assets/<path>` (file replacements). Edits to an unknown ID, `$add` of an existing one, `$delete` of a missing one, and two unordered overlays writing one field (or replacing one asset with different bytes) are refused, located to file, line and column.
* **Saves** are kept per pack set: the kit's save plan keeps the base (with presentation-only overlays) in `saves/` and anything that changes content in `saves/mods/<ids>`.
* **Modder DX**: `cargo run -p pendulum-schema --bin gen-schemas` regenerates `schemas/*.schema.json` directly from Rust structs so modders get instant autocomplete and validation in editors like VS Code.
* **Map Authoring**: Keep `maps/<map_id>.json` layer arrays structurally aligned with Tiled's `.tmj` JSON format so a thin converter lets story creators author maps visually in Tiled.

---

## 4. Rendering Pipeline & Player Options (`pendulum-client`)

Structured as a 3-stage pipeline in Bevy 0.20 (`wgpu` / WGSL / WESL) so every display option works cleanly without hacks:

### Stage 1 — SNES-Semantic World Pass (Offscreen Render Target)
* **3 Background Layers (BG1 / BG2 / BG3)** with per-tile priority bits, H/V flips, animated tiles, and parallax scroll offsets.
* **Custom 2D Sprite & Tile Materials** (using Bevy 0.20 custom sprite shader support): supports **indexed-palette textures** (for authentic palette cycling, hit flashes, and fades) and **direct RGBA textures** seamlessly in the same scene.
* **SNES Color Math**: Per-layer additive/subtractive translucency (clouds, fog, portals, spell overlays).
* **HDMA Scanline Uniforms**: Per-scanline scroll/tint/window masks (water shimmer, heat waves, gradients, spotlights).
* **Mode 7 Planar Projection Pass**: Dedicated shader mode for overworld flight, racing sequences, and time-warp tunnels.
* **World camera** — `pendulum-core` clamps the view to the map. A small room stays centered and wide outdoor maps can show more scenery. For 2D maps, `MainCamera` samples row `VOFS + y + 1` for screen row `y`. This moves world sprites and tile layers together. Parallax uses the camera center before the offset. HDMA, the UI and Mode 7 keep their screen coordinates. See the [scanline tests](ORACLE.md#world-camera-sampling).

### Stage 2 — Display & Post-Processing Pass
All exposed live in the in-game Settings overlay (persisted to `settings.json`):
* **Persistence**: a missing `settings.json` means defaults (first run). A file this build can't use is never overwritten: damaged JSON (including invalid UTF-8) is atomically moved to `settings.json.damaged` (`.damaged-2`, ... if taken) before starting on defaults, and an unreadable file or one written by a newer build (higher `format_version`, even if its layout fails to parse) stays untouched while saving is off for the session. A version 1 file is upgraded in memory (its `pack_order` becomes the `mods` list) and kept as `settings.json.v1.bak` on the first save. An upgrade needs a complete scan when settings open. The client also resolves [external folders in the old list](MODDING.md) and checks their availability again at mount before saving an order by id. The initial list built from defaults also needs a complete scan at boot, when the resolver checks the pack locations again. A scan is incomplete when it cannot read a location before learning the pack's id, including a broken link anywhere in the path. If a required scan is incomplete, changes last only for that session. The next complete launch starts with preinstalled overlays disabled on a fresh install and restores the choices in a version 1 file on upgrade. A folder that does not exist, a `mod.json` that fails to validate, or a `mod.json` symlink (refused as a symlink) leaves the scan complete, and a current file stays writable either way. The file's shape (`format_version`, `mods`, `game`) and its loading, migration and saving are reborn-kit's `kit-settings`; [settings.schema.json](../schemas/settings.schema.json) describes the whole file (the kit's `settings_schema` around Pendulum's `game` block). Startup load and save failures are logged, shown in the Settings overlay footer (and launcher on startup), and reported as session-only when switching packs. Saves follow symlinks, refuse read-only files, preserve permissions, and write a unique sibling temporary file before renaming over the target.
* **Aspect Ratio**: `4:3 Square (1:1 PAR)` | `4:3 SNES CRT (8:7 PAR)` | `Widescreen (16:9 / 16:10 / Auto-Fill)`
* **Scaling**: `Integer Sharp` | `Sharp-Bilinear` (pixel-aware anti-shimmer for non-integer screens such as 1080p or 800p handhelds)
* **Display Shader**: `Crisp Raw` | `CRT Subtle` | `CRT Classic` (scanlines, phosphor mask, optional curvature)
* **Frame Pacing**: `60Hz Pixel-Snapped` (purist) vs. `Uncapped / High-Refresh Interpolated` (smooth camera/sprite motion while `pendulum-core` stays locked to 60Hz).

### Stage 3 — UI, Menus & Overlays
* **In-Game JRPG UI** (dialog boxes, ATB battle HUD, character menus): Authentic tilemap window frames with a player toggle between **Classic Pixel Font** and **Crisp Modern HD Font**.
* **System / Launcher UI** (first-run ROM picker, Graphics/Audio/Input Settings, Mod Load-Order Manager): Built natively in Bevy UI.
* **Additional QoL Options**: Master/Music/SFX/Ambient volume sliders, **Authentic SPC700 vs. Mod/Orchestrated Audio** toggle, text speed / instant dialogue, turbo/fast-forward toggle, controller glyph selector (Xbox / PlayStation / Nintendo / Handheld / Keyboard), and full input remapping.

---

## 5. Core Engine Subsystems (`pendulum-core`)

1. **Fixed-Timestep World Simulation (60Hz)**
   - Explicit RNG state, deterministic entity update order, and serializable saves tied to string IDs + active mod metadata.
2. **Unified Event Script System (`.script` DSL ↔ Deterministic VM IR)**
   - Actor-based cooperative coroutine model (each map actor runs `init`, `activate`, `touch`, and custom slots) with no fixed actor limits.
   - `pendulum-importer` decompiles extracted SNES event bytecode into readable `.script` files.
   - The same parser/compiler compiles both extracted and modder-written `.script` files into the engine's deterministic VM IR.
3. **Seamless On-Map ATB Battle Engine**
   - Encounters begin directly on the active map with party/enemy repositioning.
   - Active & Wait ATB modes, live 2D positional AoE shapes (circle, line, caster-ring, full-screen), coordinated multi-actor combo techs, multi-part boss target linking, and data-driven enemy AI scripts.
4. **Audio Bridge (`pendulum-audio`)**
   - Pure-Rust SPC700 + S-DSP synthesis for authentic extracted music, ambient loops, and SFX channel sharing, with automatic per-track `.ogg`/`.flac`/`.wav` override lookup in the VFS.

---

## 6. Phased Milestone Roadmap

### Milestone 0 — Engine Skeleton, Options Pipeline & Sandbox Pack *(No ROM needed)*
- Cargo workspace (`pendulum-schema`, `pendulum-core`, `pendulum-importer`, `pendulum-audio`, `pendulum-client`) + Nix flake + CI workflows.
- `pendulum-schema` definitions + `gen-schemas` binary + staleness test for `schemas/*.schema.json`.
- Layered VFS pack loader with file overrides and record-level JSON merging by ID.
- Deterministic 60Hz simulation loop + `.script` parser/VM (flags, dialogue, actor movement, map transitions).
- Bevy 0.20 client with live **Graphics/Audio/Input/Mod Options** state & toggleable Settings overlay, 3-layer tilemap renderer, camera clamping + aspect/scaling viewport math, and playable MIT **`packs/sandbox`** demo pack.

### Milestone 1 — ROM Importer Foundation (`pendulum-importer`)
- US SNES v1.0 4 MB HiROM auto-detection (headered/unheadered) + SHA-256 verification.
- Pure-Rust SNES LZSS decompressor.
- Export palettes, tilesets, sprites (indexed PNG + anim JSON), map tile layers/collision, text tables, RPG data tables, and SPC audio banks into a valid `base` pack.
- Wire into CLI (`pendulum import <rom>`) and the Bevy first-launch screen.

### Milestone 2 — Vertical Slice 1 *(Opening Town → Fairground → First Portal & Seamless ATB Battle)*
- Multi-layer SNES PPU rendering with tile depth priority, palette cycling, and color math.
- Event script VM covering early-game opcodes (movement, camera pans, dialog, flags, transitions, party followers).
- Portal distortion effect + SPC700 music/SFX playback.
- First **seamless on-map ATB battle** (positioning, ATB gauges, basic attack/tech, damage popups, victory rewards).

### Milestone 3 — Oracle Verification Harness & Core RPG Systems
- Dev-only `pendulum-oracle` (synthetic 65C816 model checks in CI plus local reference-emulator capture verification against real cartridge dumps; see [ORACLE.md](ORACLE.md)).
- Complete JRPG menus (Items, Equip, Techs, Party Switch, Status, Save/Load).
- Overworld map + Mode 7 flight, combo techs, shops, status effects, and full enemy AI coverage.

### Milestone 4 — Full Campaign Parity
- Systematic era-by-era parity across all maps, scripts, bosses, minigames (including Mode 7 racing and wind-hazard climbs), multi-phase endgame encounters, New Game+, and branching endings.

### Milestone 5 — Story Creator & Modding Release Polish
- Tiled (`.tmj`) map round-trip converter.
- `.script` compiler diagnostics, live dev hot-reload, and a starter Total Conversion template.
- Packaged native builds for Linux (including handhelds), Windows, and macOS.
