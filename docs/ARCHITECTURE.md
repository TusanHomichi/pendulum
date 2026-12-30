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
   - No 4 MB bank limits or 64 KB VRAM caps; large maps (up to the Tiled importer's 4,194,304-cell cap), unlimited named story flags/roster characters/techs/endings (with the classic 3-member active battle party), and support for both **indexed-palette** assets (for authentic SNES palette cycling/fades) and full **RGBA** assets (for custom mod art).
5. **First-Class Player Options from Day 1**
   - Graphics, scaling, aspect ratio, shaders, audio, fonts, input remapping, and mod load order are built into the rendering and config pipeline from Milestone 0.
6. **Deterministic & Verifiable Core**
   - All game simulation runs in a pure-Rust, Bevy-free 60Hz fixed-timestep core (`pendulum-core`) that runs headlessly in `cargo test` and can be cross-checked against [local SNES reference captures](ORACLE.md).

---

## 2. Cargo Workspace Layout

Target stack: **Rust** (toolchain pinned in [`rust-toolchain.toml`](https://github.com/TusanHomichi/pendulum/blob/main/rust-toolchain.toml), edition 2024, resolver 3) + **Bevy 0.20** (major/minor pinned in [`renovate.json`](https://github.com/TusanHomichi/pendulum/blob/main/renovate.json)).

```text
pendulum/
├── Cargo.toml                  # Workspace manifest & shared dependency pins
├── rust-toolchain.toml         # Pinned Rust toolchain (read by rustup locally and in CI)
├── deny.toml                   # cargo-deny permissive-license & source policy
├── crates/
│   ├── pendulum-schema/        # Shared serde + schemars types & reborn-kit pack/content specs
│   ├── pendulum-core/          # Pure-Rust Bevy-free 60Hz sim, VFS, script VM, kit-expr/runtime/wasm/ui
│   ├── pendulum-importer/      # Pure-Rust ROM verifier, LZSS decompressor & base-pack extractor
│   ├── pendulum-audio/         # Pure-Rust s-apu SPC700/S-DSP + kit-audio OGG/FLAC/WAV mixer
│   ├── pendulum-client/        # Bevy 0.20 frontend (PPU shaders, CRT post-process, UI, mods CLI)
│   ├── pendulum-oracle/        # Dev-only 65C816 model checks, campaign runner & cartridge capture verifier
│   └── pendulum-readback/      # Dev-only offscreen Bevy display capture driver (software Vulkan)
├── packs/
│   ├── sandbox/                # 100% original MIT demo/test pack (runs out of the box)
│   └── template/               # 100% original MIT Total Conversion starter pack
├── schemas/                    # Auto-generated *.schema.json (VS Code autocomplete for modders)
└── docs/
    ├── ARCHITECTURE.md
    ├── MODDING.md
    └── ORACLE.md
```

### Crate Dependency Rules
* `reborn-kit` crates (all pinned to one Git commit in [`Cargo.toml`](https://github.com/TusanHomichi/pendulum/blob/main/Cargo.toml)) provide shared modding, runtime, presentation, audio, viewport, Tiled, watcher, and oracle infrastructure; they depend on no Pendulum crate.
* `pendulum-schema` → `serde`, `serde_json`, `schemars`, `kit-diag`, `kit-expr`, `kit-pack`, and `kit-settings` only. Owns Pendulum's serde/schema types and `PackSpec`/`ContentSpec` definitions. Zero engine or Bevy deps.
* `pendulum-core` → `pendulum-schema`, `png`, `wasmparser`, `kit-diag`, `kit-io`, `kit-pack`, `kit-expr`, `kit-runtime`, `kit-script`, `kit-state`, `kit-ui`, `kit-wasm`, `kit-tiled`, and `kit-viewport`. Owns bounded pack reads (`BoundedPackSource`), `kit-expr` formula/rule compilation, 5-phase mod hooks & `kit-script` coroutines, `kit-wasm` provider staging/execution, `kit-ui` theme/audio-cue/shader-slot composition, paired save + `kit-state` sidecar transactions, Tiled map schema/bounds, SNES pixel-aspect viewport cropping, and 60Hz deterministic simulation. **Never depends on Bevy (enforced in CI across all targets and features).**
* `pendulum-importer` → `pendulum-schema`, `kit-pack`, `sha2`, and `png`. Callable both from CLI (`pendulum-import`) and directly inside the client launcher.
* `pendulum-audio` → wraps the clean-room `s-apu` SPC700/S-DSP crate for authentic synthesis alongside `kit-audio` for streaming stereo blocks, looping music from disk, and decoding reusable effect buffers (OGG Vorbis, FLAC, WAV).
* `pendulum-client` → thin Bevy 0.20 presentation/input shell binding `pendulum-core`, `pendulum-importer`, `pendulum-audio`, `kit-bevy-shell` (`ThemePalette`, `ShaderOverrides`, audio assets), `kit-bevy-host` (shared offscreen readback), `kit-watch-notify` (debounced hot-reload path filtering), and `naga` (WGSL parse + semantic/binding validation). The desktop binary and dev-only [display capture tool](ORACLE.md#read-the-native-display) share the same camera, input, and UI systems; only `pendulum-readback` depends on `pendulum-oracle`.
* Dev-only `pendulum-oracle` and `pendulum-readback` run synthetic 65C816 model checks, pad-driven chapter sweeps, and real-cartridge recording comparisons via `kit-oracle`. Neither crate links into shipped crates or enters release bundles (verified in tests and `.github/workflows/release.yml`).

---

## 3. Content Pack Format & Layered Modding (VFS)

Every campaign or mod—including an extracted `base` pack—is a pack in the shared reborn-kit format (the `kit-pack` crate): a `mod.json` descriptor (`id`, `version`, `kind`, `requires`, `load_after`/`load_before`, `conflicts`, and Pendulum's `game.pendulum` entry point), with roots holding their documents at their own paths:

```text
<pack_name>/
├── mod.json                    # Descriptor: id, version, kind, requires, ordering rules, entry point
├── data/
│   ├── characters.json         # Base stats, growth curves, sprite refs, tech lists
│   ├── enemies.json            # Stats, resistances, drops, AI rule refs, multi-part links
│   ├── enemy_ai.json           # Turn and counter rule scripts for enemies
│   ├── techs.json              # Single/Dual/Triple techs, MP costs, AoE geometry, FX scripts
│   ├── items.json              # Weapons, armor, accessories, consumables, key items
│   ├── shops.json              # Shop inventories & price tables
│   ├── eras.json               # Timeline eras, overworld maps, default spawns, unlock flags
│   ├── minigames.json          # Mode 7 race and timed reflex minigames
│   ├── endings.json            # Branching campaign endings, epilogues, credits, NG+ flags
│   ├── flags.json              # Named story flag definitions & bit-flag mappings
│   └── dialogue/
│       └── *.json              # Keyed localized string tables (easy retranslations & new scripts)
├── maps/
│   └── <map_id>.json           # 3 visual tile layers, tile priority/flip flags, collision, exits, spawns
├── rules/
│   └── *.json                  # Optional kit-expr formula slots, rule tables & wasm_providers
├── themes/
│   └── *.json                  # Optional presentation-only moddable UI themes (kit-ui)
├── audio_cues/
│   └── *.json                  # Optional presentation-only logical audio cue routing (kit-ui)
├── scripts/
│   └── <scene_id>.script       # Human-readable event scripts (compiled to deterministic VM IR)
├── shaders/                    # Optional Naga-validated WGSL overrides (post.crt, battle.effect)
├── wasm/                       # Optional sandboxed .wasm modules for rules/*.json providers
├── tilesets/*.png              # Indexed PNG (palette cycling) or RGBA PNG (mods)
├── sprites/                    # Sprite sheets (*.png) + animation documents (*.json)
├── palettes/*.json             # Named 16-color/256-color palettes & cycling definitions
├── fonts/                      # Pixel bitmap font + optional TTF/OTF HD font
└── audio/
    ├── music/                  # Extracted .spc / N-SPC banks OR mod .ogg/.flac/.wav overrides
    ├── ambient/                # Ambient audio loops
    └── sfx/                    # Extracted BRR/SPC SFX OR mod .wav/.ogg/.flac overrides
```

### How Pack Layering Works
The kit's resolver alone decides the load order: the root (base, sandbox, or an enabled total conversion replacing it), then enabled overlays in the player's order, moved only as far as their rules demand; a list breaking a rule, missing a requirement, or naming two packs with one ID is refused with the reason (see [MODDING.md](MODDING.md#3-load-order)). `pendulum-schema` defines Pendulum's `PackSpec`/`ContentSpec` (tables, dialogue, and the open `maps`/`palettes`/`sprite_anims`/`rules`/`themes`/`audio_cues` families), and `pendulum-core` mounts, bounds (`BoundedPackSource`), validates, and decodes what the kit composes:
* **Overlays** change earlier packs through `patches/<path>` (sparse, field-level patches with `$add`/`$delete`; a new family member or dialogue file is added whole) and `assets/<path>` (file replacements). Edits to an unknown ID, `$add` of an existing one, `$delete` of a missing one, and two unordered overlays writing one field, semantic slot, or asset with different bytes are refused, located to file, line and column.
* **Saves** are kept per pack set: the kit's save plan keeps the base (with presentation-only overlays covering art, fonts, audio, `themes/*.json`, `audio_cues/*.json`, and `shaders/*.wgsl`) in `saves/` and anything that changes gameplay content (`data/`, `maps/`, `scripts/`, `rules/*.json`, `wasm/*.wasm`, or non-base roots) in `saves/mods/<ids>`, paired atomically with `kit-state` mod-state sidecars.
* **Modder DX**: `cargo run -p pendulum-schema --bin gen-schemas` regenerates `schemas/*.schema.json` directly from Rust structs so modders get instant autocomplete and validation in editors like VS Code; `pendulum mods <inspect|validate|scaffold>` provides the unified `reborn-kit` mod catalog CLI.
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
* **Additional QoL Options**: Master/Music/SFX/Ambient volume sliders, **Authentic SPC700 vs. Mod / Orchestrated** audio toggle, text speed / instant dialogue, remappable turbo/fast-forward toggle (`F4` / `R2`), controller glyph selector (Xbox / PlayStation / Nintendo / Handheld / Keyboard), Nintendo confirm/cancel auto-swap for gamepads, and tabbed keyboard (`Confirm`, `Cancel`, `Menu`, `Settings`, directions, `Turbo`) and gamepad (`Confirm`, `Cancel`, `Menu`, `Settings`, `Turbo`, `Prev Tab`, `Next Tab`, `Launcher`) remapping persisted in `settings.json`.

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
4. **Programmable Mod Runtime (`kit-expr`, `kit-runtime`, `kit-script`, `kit-state`, `kit-wasm`)**
   - Deterministic `kit-expr` formula slots and ordered rule tables (`rules/*.json`), falling back to compiled Rust defaults with zero VM overhead when unoverridden.
   - `PendulumModRuntime` with 5-phase ordered event hooks, capability-gated command buffers, cooperative `kit-script` coroutines, paired atomic `kit-state` sidecar saves, and sandboxed `kit-wasm` (`wasmi`) subsystem providers with per-call instantiation and fail-closed vanilla fallback.
   - Pure-Rust `kit-ui` presentation composition (`themes/*.json`, `audio_cues/*.json`, validated `.wgsl` shader slot overrides) enforcing `UiTrustZone::Moddable` vs immutable `UiTrustZone::TrustedOverlay` isolation.
5. **Audio Bridge (`pendulum-audio`)**
   - Pure-Rust `s-apu` SPC700 + S-DSP synthesis sharing one live N-SPC APU between music and bank SFX, paired with `kit-audio` streaming and automatic per-track/cue `.ogg`/`.flac`/`.wav` override lookup in the VFS.

---

## 6. Milestone Status & Roadmap

Milestones 0–5 and the shared `reborn-kit` modding architecture (Phases 0–4) are implemented on `main`. Ongoing work focuses on deeper real-cartridge verification ([`docs/ORACLE.md`](https://github.com/TusanHomichi/pendulum/blob/main/docs/ORACLE.md)) and release polish.

### Milestone 0 — Engine Skeleton, Options Pipeline & Sandbox Pack *(Complete)*
- Cargo workspace (`pendulum-schema`, `pendulum-core`, `pendulum-importer`, `pendulum-audio`, `pendulum-client`, plus dev-only `pendulum-oracle` and `pendulum-readback`) and native GitHub Actions CI workflows.
- `pendulum-schema` definitions + `gen-schemas` binary + staleness test for `schemas/*.schema.json`.
- Layered VFS pack loader with file overrides and record-level JSON merging by ID.
- Deterministic 60Hz simulation loop + `.script` parser/VM (flags, dialogue, actor movement, map transitions).
- Bevy 0.20 client with live **Graphics/Audio/Input/Mod Options** state & toggleable Settings overlay, 3-layer tilemap renderer, camera clamping + aspect/scaling viewport math, and playable MIT **`packs/sandbox`** demo pack.

### Milestone 1 — ROM Importer Foundation (`pendulum-importer`) *(Complete)*
- US SNES v1.0 4 MB HiROM auto-detection (headered/unheadered) + SHA-256 verification.
- Pure-Rust SNES LZSS decompressor.
- Export palettes, tilesets, sprites (indexed PNG + anim JSON), 48×48 portraits, 12×12 VWF font, map tile layers/collision, text tables, RPG data tables, supported enemy AI rules, decompiled Bank C0 `.script` events (with some opcodes approximated or metadata-only/unsupported), SPC audio banks, and clean-room retail minigame/ending descriptors into a valid `base` pack.
- Wired into CLI (`pendulum-import import <rom>`) and the Bevy first-launch screen.

### Milestone 2 — Vertical Slice 1 *(Complete)*
- Multi-layer SNES PPU rendering with tile depth priority, 5-bit color math, palette cycling, and HDMA scanlines.
- Event script VM covering early- and late-game opcodes (movement, camera pans/scrolls, dialog, choices, flags, vars, tile copies, transitions, party followers).
- Portal distortion effect + live `s-apu` SPC700 music/SFX playback.
- Seamless on-map ATB battles (positioning, ATB gauges, attacks/techs/combos, flee/charm/switch, damage popups, victory rewards).

### Milestone 3 — Oracle Verification Harness & Core RPG Systems *(Complete)*
- Dev-only `pendulum-oracle` (synthetic 65C816 model checks in CI plus local reference-emulator capture verification against real cartridge dumps; see [ORACLE.md](ORACLE.md)) and `pendulum-readback` offscreen display capture driver.
- Complete JRPG menus (Title/Naming/Continue/Game Over, Items, Equip, Techs, Party Switch, Status, Save/Load).
- Overworld map + Mode 7 flight, combo techs, shops, status effects, and data-driven enemy AI rules.

### Milestone 4 — Era-by-Era Campaign Support *(Playable; ongoing cartridge fidelity)*
- Era-by-era extraction and pad-driven verification chapters (continuous early chapters plus checkpoint-seeded late chapters) spanning maps, scripts, bosses, clean-room minigames (Mode 7 racing and wind-hazard climbs), multi-phase endgame encounters, New Game+, and branching endings.
- Ongoing refinement of unsupported/approximated retail event opcodes, skipped enemy AI behaviors, and real-cartridge frame/state parity edge cases tracked in [`docs/ORACLE.md`](https://github.com/TusanHomichi/pendulum/blob/main/docs/ORACLE.md).

### Milestone 5 — Story Creator, Shared `reborn-kit` Modding & Release Packaging *(Complete)*
- Tiled (`.tmj`) map round-trip converter, multi-error JSON diagnostics, stack inspection, event-driven `--dev` hot-reload, and standalone Total Conversion template (`packs/template`).
- Full `reborn-kit` modding stack (Phases 0–4): `PackCatalog` & stack fingerprints, `kit-expr` rules, `kit-runtime`/`kit-script`/`kit-state` hooks, coroutines & sidecar saves, sandboxed `kit-wasm` providers, `kit-ui` themes/audio-cues/Naga-validated shaders, and unified `pendulum mods <inspect|validate|scaffold>` CLI.
- Automated native release bundles for Linux (`x86_64` / `aarch64`), Windows (`x86_64`), and macOS (`aarch64` / `x86_64`).
