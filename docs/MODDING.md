# Pendulum Modding & Total Conversion Guide

> **Disclaimer & asset policy:** Pendulum is an independent, MIT-licensed clean-room engine project and is **not affiliated with or endorsed by Square Enix**. No copyrighted ROM data, scripts, audio, or artwork are distributed in this repository. All bundled sample packs (`packs/sandbox` and `packs/template`) are 100% original MIT-licensed content.

This guide explains how to scaffold, validate, edit, and run custom addon mods layered atop an extracted *Chrono Trigger* `base` pack as well as standalone Total Conversion campaigns in Pendulum. For crate boundaries and rendering stages, see [ARCHITECTURE.md](ARCHITECTURE.md).

---

## 1. Quick Start (`new-pack` and `validate`)

Create a new standalone Total Conversion pack (replaces earlier packs cleanly via `"replaces_base": true`):

```sh
cargo run -p pendulum-client -- new-pack packs/my_story \
  --id my_story \
  --name "My Original Story" \
  --author "Your Name" \
  --total-conversion
```

Or create an addon mod layered atop an existing pack (defaults to `base` unless `--dependency` is passed):

```sh
cargo run -p pendulum-client -- new-pack packs/my_addon \
  --id my_addon \
  --name "My Addon" \
  --dependency sandbox
```

Validate one or more packs in mount order (and optionally fail on warnings with `--strict`):

```sh
cargo run -p pendulum-client -- validate packs/template
cargo run -p pendulum-client -- validate packs/sandbox packs/my_addon --strict
```

Boot Pendulum with your pack mounted:

```sh
cargo run -p pendulum-client -- --pack packs/my_story
cargo run -p pendulum-client -- --pack packs/sandbox --pack packs/my_addon
```

---

## 2. Content Pack Layout & VFS Layering

Every campaign or mod uses the exact same directory structure:

```text
<pack_dir>/
├── .vscode/
│   └── settings.json         # Maps pack JSON files to schemas/*.schema.json
├── pack.json                 # Manifest: id, name, dependencies, replaces_base, entry_map
├── data/
│   ├── characters.json       # Party members, base stats, starting/learnable techs, equipment
│   ├── enemies.json          # Enemy stats, affinities, loot, AI refs, multi-phase transitions
│   ├── enemy_ai.json         # Turn and counter rule scripts for enemies
│   ├── techs.json            # Single, Dual, and Triple techs + AoE geometry
│   ├── items.json            # Weapons, armor, helms, accessories, consumables, key items
│   ├── shops.json            # Merchant item inventories
│   ├── eras.json             # Timeline eras, overworld maps, default spawns, unlock flags
│   ├── minigames.json        # Mode 7 race and timed reflex minigames
│   ├── endings.json          # Branching campaign endings, epilogues, credits, NG+ flags
│   ├── flags.json            # Declared story flags and default values
│   └── dialogue/
│       └── *.json            # Keyed speaker + line tables for scenes & localization
├── maps/
│   └── <map_id>.json         # Layers (bg2/bg1/bg3), tile_animations, collision, spawns, exits, effects
├── scripts/
│   └── <script_id>.script    # Human-readable event handlers compiled to VM IR
└── assets/
    ├── palettes/*.json       # Sub-palettes and color-cycling animation ranges (GPU LUT on indexed planes)
    ├── tilesets/*.png        # Optional tile sheets (falls back to palette swatches if absent)
    ├── sprites/*.png         # Optional sprite sheets + *.anim.json frame metadata
    ├── fonts/                # Optional pixel.{ttf,otf} and hd.{ttf,otf} UI font overrides
    └── audio/{music,sfx}/    # Optional .spc/.ogg/.flac/.wav overrides
```

### How Packs Merge

1. **Dependencies & Reset (`replaces_base`)**: Packs mount left-to-right (`--pack A --pack B`). If a pack manifest sets `"replaces_base": true`, earlier packs in the stack are dropped before mounting it—ideal for standalone Total Conversions like [packs/template/pack.json](../packs/template/pack.json).
2. **Asset Files**: Maps (`maps/*.json`), scripts (`scripts/*.script`), palettes (`assets/palettes/*.json`), sprites (`assets/sprites/*.anim.json`), and media resolve with **last pack wins by relative path**.
3. **JSON Record Tables (`data/*.json`, `data/dialogue/*.json`)**: Entries merge **record-by-record by string ID** across mounted packs. Set `"_delete": true` on any key to tombstone an entry from an earlier pack without copying whole files.

---

## 3. Standalone Starter Template (`packs/template/`)

Pendulum includes a clean, minimal Total Conversion pack in `packs/template/` ([pack.json](../packs/template/pack.json)):

- Replaces earlier packs with `"replaces_base": true` and boots straight into `starlight_clearing`.
- Includes one hero (`hero.wayfarer`), one tech, starter equipment, flags, dialogue, a two-layer clearing map with a high-priority overhang (`starlight_clearing`), and an interactive event script ([starlight_clearing.script](../packs/template/scripts/starlight_clearing.script)) leading to `ending.first_dawn`.
- Compare with the fuller feature showcase in [packs/sandbox/pack.json](../packs/sandbox/pack.json) when adding Mode 7 overworlds, multi-part bosses, wind hazards, or shops.

---

## 4. Editor Schema Autocomplete

Opening any scaffolded pack (or `packs/template/`) in VS Code picks up `.vscode/settings.json`, binding every pack JSON file to the generated schemas under `schemas/` (including [pack.schema.json](../schemas/pack.schema.json) and [map.schema.json](../schemas/map.schema.json)). If you extend engine structs in `pendulum-schema`, keep schemas in sync with:

```sh
cargo run -p pendulum-schema --bin gen-schemas
```

---

## 5. Multi-Error Pack Validation & Diagnostics

`pendulum validate` checks JSON syntax, `.script` syntax, pack dependencies, entry points, database cross-references, map geometry, Mode 7 / HDMA / wind hazard bounds, and script-to-data links across the entire stack—collecting all diagnostics in one pass with source snippets and closest-match suggestions:

```text
error[script.unknown_command]: unknown script command `sayy`
  --> packs/my_story/scripts/opening_clearing.script:4:3
   |
 4 |   sayy("guide.greeting")
   |   ^^^^
   = help: did you mean `say`?
```

Undocumented flags tested in `if flag(...)` without a matching entry in `data/flags.json`, `set_flag(...)`, era `unlock_flag`, wind hazard `calm_flag`, or minigame `win_flag`/`result_flag` emit `script.unknown_flag` warnings, and unknown actors on bound maps emit `script.unknown_actor` warnings.

---

## 6. Authoring Maps in Tiled (`.tmj`)

Export Pendulum maps to editable Tiled JSON (`.tmj`) alongside materialized tileset PNG atlases, edit visually in Tiled, and re-import cleanly:

```sh
cargo run -p pendulum-client -- tmj export packs/template/maps --out target/tmj
cargo run -p pendulum-client -- tmj import target/tmj --out packs/my_story/maps
```

- Visual tilelayers preserve `z_order`, `blend`, `tileset`, `opacity`, `parallax_x`/`parallax_y`, per-cell sub-palettes (`palettes`), H/V tile flips, and `*:priority` high-priority overlays.
- Collision uses the hidden `collision` layer; spawns, exits, actors, Mode 7 `landing_zones`, and wind `wind_shelters`/`wind_slips` map to Tiled `objectgroup` layers in pixel coordinates aligned to `tile_size`.

---

## 7. `.script` DSL Reference

Scripts live in `scripts/<script_id>.script`, use `#` for line comments, and group event instructions inside actor/map handlers:

```text
handler init("map_id") { ... }
handler activate("actor_id") { ... }
handler touch("actor_id") { ... }
handler custom_slot("target_id") { ... }
```

### Control Flow & Conditions

- `if [not] <condition> { ... } [else { ... }]`
  - `flag("flag_id")`
  - `var("var_id", "==|!=|<|>|<=|>=|&||", value)`
  - `var_cmp("lhs_var", "==|!=|<|>|<=|>=|&||", "rhs_var")`
  - `has_item("item_id"[, min_count])`
  - `in_party("character_id")`
  - `has_gold(amount)`
  - `era("era_id")`
- `choice("dialogue_id") { option("Label") { ... } ... }` (`2..=8` options)

### Commands

| Category | Commands |
| --- | --- |
| **Dialogue, Flags & Vars** | `say("dialogue_id")`, `set_flag("flag_id", true\|false)`, `set_var("var_id", value)`, `add_var("var_id", delta)`, `sub_var("var_id", delta)`, `copy_var("dst_var", "src_var")`, `set_bits("var_id", mask)`, `clear_bits("var_id", mask)` |
| **Inventory & Gold** | `give_item("item_id", count)`, `take_item("item_id", count)`, `give_gold(amount)`, `take_gold(amount)` |
| **Party & Healing** | `add_party("character_id")`, `remove_party("character_id")`, `set_party_leader("character_id")`, `heal_party()` |
| **Movement & Actors** | `move_actor("actor_id", x, y[, speed_subpx])`, `move_player(x, y[, speed_subpx])`, `face_actor("actor_id", "up\|down\|left\|right")`, `face_player("up\|down\|left\|right")`, `set_actor_visible("actor_id", true\|false)` |
| **Camera & FX** | `camera_pan(x, y, ticks)`, `camera_reset(ticks)`, `fade_screen(alpha_pct, ticks[, r, g, b])`, `screen_shake(intensity_px, ticks)`, `portal_effect(ticks)`, `wait(ticks)` |
| **Audio** | `play_music("track_id")`, `stop_music()`, `play_sfx("sfx_id")` |
| **Maps, Encounters & Endings** | `warp("map_id", "spawn_id")`, `set_era("era_id")`, `travel_era("era_id"[, "spawn_id"])`, `start_battle("encounter_id", "enemy_1"[, ...])`, `start_minigame("minigame_id")`, `open_shop("shop_id")`, `board_vehicle()`, `trigger_ending(["ending_id"])` |

---

## 8. Live Dev Hot-Reload (`--dev`)

Launch the client with `--dev` to watch every mounted pack directory via native OS filesystem events (event-driven; no timers or background polling):

```sh
cargo run -p pendulum-client -- --dev --pack packs/my_story
```

- **Crash-proof validation**: whenever files change, Pendulum validates the pack stack with `validate_packs` before swapping. Syntax or cross-reference errors appear in an on-screen toast while the active game keeps running untouched.
- **State preservation**: valid reloads snapshot and restore party, flags, inventory, gold, and player coordinates (automatically repositioning to the map's spawn if a map shrinks or moving back to the entry map if the active map was deleted).
- **Controls**: press `F5` to force a manual reload, or `F6` to pause/resume automatic reload on save.

---

## 9. In-Game Mod Load-Order Manager (`F3`)

Press `F3` at any time (or choose **Manage Mods & Load Order [F3]** in the `F2` Launcher) to configure installed content packs visually:

- **Discovery**: scans `--packs-dir` (default `packs/`) plus any active CLI/base/sandbox directories for valid `pack.json` manifests.
- **Reordering & advisories**: toggle packs with `Space`/`Enter`, move priority up/down with `Shift+Up`/`Shift+Down` or `[`/`]`, rescan with `R`, and review live warnings before applying if a dependency or `replaces_base` pack is out of order.
- **Validation & persistence**: press `A` to run `validate_packs` on the chosen order; valid stacks swap cleanly in-game (clearing shadowed packs) and persist `pack_order` to `settings.json` for future launches without CLI `--pack` overrides.

License: MIT — see [LICENSE](../LICENSE).
