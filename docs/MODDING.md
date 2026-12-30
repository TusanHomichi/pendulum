# Pendulum Modding & Total Conversion Guide

> **Disclaimer & asset policy:** Pendulum is an independent, MIT-licensed clean-room engine project and is **not affiliated with or endorsed by Square Enix**. No copyrighted ROM data, scripts, audio, or artwork are distributed in this repository. All bundled sample packs (`packs/sandbox` and `packs/template`) are 100% original MIT-licensed content.

This guide explains how to scaffold, validate, edit, and run custom addon mods layered atop an extracted *Chrono Trigger* `base` pack as well as standalone Total Conversion campaigns in Pendulum. For crate boundaries and rendering stages, see [ARCHITECTURE.md](ARCHITECTURE.md).

---

## 1. Quick Start (`mods`, `new-pack`, and `validate`)

Use the unified `pendulum mods` CLI (shared across `reborn-kit` games) to scaffold, validate, or inspect packs with catalog resolution and deterministic stack fingerprints (see [section 15](#15-unified-pendulum-mods-cli)):

```sh
cargo run -p pendulum-client -- mods scaffold packs/my_addon \
  --id my_addon --name "My Addon" --kind overlay --base-id sandbox \
  --schemas-path ../../schemas
cargo run -p pendulum-client -- mods validate --pack packs/sandbox --pack packs/my_addon
cargo run -p pendulum-client -- mods inspect --pack packs/sandbox --pack packs/my_addon --json
```

Or use `new-pack` to generate a richer starter pack with sample maps, scripts, and data:

Create a new standalone Total Conversion pack (it replaces the base game: `"kind": "total_conversion"`):

```sh
cargo run -p pendulum-client -- new-pack packs/my_story \
  --id my_story \
  --name "My Original Story" \
  --author "Your Name" \
  --total-conversion
```

Or create an overlay mod for an existing root (it requires `base` unless `--dependency` names another pack):

```sh
cargo run -p pendulum-client -- new-pack packs/my_addon \
  --id my_addon \
  --name "My Addon" \
  --dependency sandbox
```

Validate one or more packs in load order (fail on warnings with `--strict`, or emit structured JSON with `--json`):

```sh
cargo run -p pendulum-client -- validate packs/template
cargo run -p pendulum-client -- validate packs/sandbox packs/my_addon --strict
cargo run -p pendulum-client -- validate packs/sandbox packs/my_addon --json
```

Inspect a composed pack stack (resolved load order, overlay patches, added vs overridden assets, save-slot isolation scope, and composed database counts). Note that `inspect` exits `0` whenever the pack stack composes (reporting `validation_errors` and `validation_warnings`), whereas `validate` exits non-zero on validation errors (or warnings with `--strict`):

```sh
cargo run -p pendulum-client -- inspect packs/sandbox packs/my_addon
cargo run -p pendulum-client -- inspect packs/sandbox packs/my_addon --json
```

Boot Pendulum with your pack mounted:

```sh
cargo run -p pendulum-client -- --pack packs/my_story
cargo run -p pendulum-client -- --pack packs/sandbox --pack packs/my_addon
```

---

## 2. Pack Format

Packs use the shared reborn-kit pack format: one `mod.json` descriptor,
and a layout that depends on the pack's `kind`.

### `mod.json`

```json
{
  "schema_version": 1,
  "id": "my_addon",
  "name": "My Addon",
  "version": "0.1.0",
  "kind": "overlay",
  "authors": ["Your Name"],
  "description": "Cheaper tonics.",
  "requires": { "base": "*" },
  "load_after": [],
  "load_before": [],
  "conflicts": {},
  "capabilities": []
}
```

A root also names where a new game starts:
`"game": { "pendulum": { "entry_map": "opening_clearing", "entry_spawn": "start" } }`.

- `id`: lowercase letters, digits, `_` and `-`. `version` is semver; `requires` and `conflicts` take semver ranges (`"*"` for any).
- `kind`: `base` (the game extracted from your ROM), `sandbox` (the bundled MIT demo), `total_conversion` (a root that replaces the base), or `overlay` (a mod over the active root).
- `load_after`/`load_before` order this pack against others when both are enabled; a root cannot declare `requires` or ordering (it always loads first).
- `capabilities`: optional list of host capability strings requested by hooks, scripts, or WASM providers (see [section 13](#13-runtime-hooks-capabilities--sandboxed-wasm-providers)).
- Unknown fields are refused, so a typo is an error rather than ignored.
- Bounded pack mounting (`load_bounded_plan`) and mounted pack reads (`AssetConflict`, `stack_fingerprint`, scripts, fonts, shaders, and `.wasm` modules) run through `BoundedPackSource` with pre-allocation byte caps (`mod.json` ≤ 1 MiB, `.wasm` ≤ 2 MiB, `.wgsl` ≤ 64 KiB, general pack assets ≤ 16 MiB) and non-regular file / escaping-symlink rejection; runtime audio playback reads resolved files through `ContentStack::read_bounded_regular_file` with the same 16 MiB cap and regular-file confinement (initial catalog discovery reads manifests via `kit-pack`'s directory source before bounded mounting reopens them).

### Roots (`base`, `sandbox`, `total_conversion`)

A root holds every document at its own path:

```text
<pack_dir>/
├── .vscode/settings.json     # Binds pack JSON files to schemas/*.schema.json
├── mod.json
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
│   └── dialogue/*.json       # Keyed speaker + line tables for scenes & localization
├── maps/<map_id>.json        # Layers (bg2/bg1/bg3), tile_animations, collision, spawns, exits, effects
├── rules/*.json              # Optional kit-expr formulas, rule tables & wasm_providers
├── themes/*.json             # Optional presentation-only moddable UI themes
├── audio_cues/*.json         # Optional presentation-only logical audio cue routing
├── palettes/*.json           # Sub-palettes and color-cycling ranges (GPU LUT on indexed planes)
├── sprites/*.json            # Sprite animations (frames, `sheet` = a pack path like sprites/hero.png)
├── scripts/<id>.script       # Event handlers compiled to VM IR
├── shaders/*.wgsl            # Optional Naga-validated WGSL overrides (`post.crt.wgsl`, `battle.effect.wgsl`)
├── wasm/*.wasm               # Optional sandboxed WebAssembly provider modules
├── tilesets/*.png            # Optional tile sheets (falls back to palette swatches if absent)
├── sprites/*.png             # Optional sprite sheets
├── fonts/                    # Optional pixel.{ttf,otf} and hd.{ttf,otf} UI font overrides
└── audio/{music,sfx,ambient}/ # Optional .spc/.ogg/.flac/.wav overrides
```

Each `data/*.json` table is an object keyed by record ID. Maps, palettes,
sprite animations, `rules/*.json`, `themes/*.json`, `audio_cues/*.json`, and
`data/dialogue/*.json` files sit directly inside their directories; nested
subfolders are refused as `vfs.layout` errors. Maps, palettes and sprite
animations are one document per file; their file names are their IDs.

### Overlays

An overlay changes the root (and earlier overlays) through two folders:

- `patches/<path>`: a patch to the document at `<path>`, or a whole new
  map, palette, sprite animation, rules, theme, audio-cue, or dialogue file
  placed directly under `patches/data/dialogue/`, `patches/maps/`,
  `patches/palettes/`, `patches/sprites/`, `patches/rules/`, `patches/themes/`,
  or `patches/audio_cues/` (no nested subfolders).
- `assets/<path>`: a file replacing the one at `<path>` (art, audio, fonts,
  scripts, shaders, `.wasm` modules), or a new one.

A table patch edits records in place, field by field; only the fields you
write change. `$add` adds new records (this `patches/data/items.json`
validates over the sandbox):

```json
{
  "item.tonic": { "price": 5 },
  "$add": { "item.mega_tonic": { "name": "Mega Tonic", "kind": "consumable", "price": 40 } }
}
```

`"$delete": ["item.old_key"]` removes records; `pendulum validate` then
reports anything that still refers to them (a script's `give_item`, a shop).

Every mistake is refused, with its file, line and column, instead of being
guessed at: editing an ID no earlier pack has (write it under `$add`),
adding an ID that exists, deleting an ID that does not, an unknown field,
and the old `"_delete": true` marker. A patch to a map or other single
document writes only the fields it names; a whole tile or collision grid is
replaced at once.

[packs/template](../packs/template) is a total conversion; the overlay
scaffold (`new-pack` without `--total-conversion`) shows `patches/` with `$add`.

---

## 3. Load Order

One rule decides what loads, for the launcher, `--pack`, `validate`, the
Load-Order Manager and saved settings alike:

1. The root is the player's chosen root, else the extracted base, else the
   sandbox. An enabled total conversion replaces it (at most one may be enabled).
2. Enabled overlays load after the root in the order the player listed them,
   moved only as far as `requires`, `load_after` and `load_before` demand.
   A list that breaks one of those rules is refused with the order that
   would fix it, never reordered silently.
3. A missing or disabled requirement, a version outside a `requires` range,
   a declared conflict, or two packs with one ID (a mod reusing a root's
   ID included) refuses the whole list, naming why; the game then starts on
   the base (or sandbox) alone and the launcher shows why. A pack folder,
   in `packs/` or kept from elsewhere, whose `mod.json` does not open never
   loads and never blocks the others: the game names it and why, its entry
   keeps its place in the list while the file still names its ID, and a
   pack requiring it is missing it. A `--pack` folder that does not open is
   refused.
4. Two overlays that write the same field, or replace the same asset with
   different bytes, must say which goes first (`load_after`/`load_before`);
   otherwise they are refused as a conflict. The later of two ordered
   overlays wins.

Packs found in `packs/` since the list was saved start enabled, except a
total conversion, which starts disabled (enabling it replaces the root);
entries whose pack is gone are dropped, and the game says so. If `packs/`
or a pack's `mod.json` fails to read due to an I/O error, the game names it,
keeps saved mod entries (and their enabled flags) untouched across unrelated
settings saves, and refuses to apply mod-list changes until it can be read
again. You can still save other preferences in a current-format settings file.

On a fresh install, every total conversion and overlay starts disabled so
the bundled template does not replace the game. When Pendulum builds this
first list, it needs to read the packs both when it opens settings and
when it starts the game. If either scan cannot read a pack, changes last
only for that session. Restore access and restart to save your preferences.

`--pack A --pack B` mounts exactly those folders in that order under the same rules.

---

## 4. Saves

Each set of packs keeps its own save slots. The base alone, or with
overlays that change only presentation (tileset, sprite, and font images,
music/ambient/SFX audio, `themes/*.json`, `audio_cues/*.json`, and
`shaders/*.wgsl`), saves in `saves/` (`SaveScope::Vanilla`). Anything that
changes gameplay content (a data patch, a new map, palette, sprite animation,
or dialogue file, a script, `rules/*.json`, `.wasm` providers, or a sandbox or
total conversion root) saves in `saves/mods/<ids>` (`SaveScope::Profile`), so a
modded save never lands in the base game's slots. Mod-authored persistent flags
and counters (`kit-state`) are committed atomically in a sidecar file paired
with each save slot, namespaced by `<pack_id>:`.

---

## 5. Upgrading from `pack.json`

- **Base pack:** a base extracted by an earlier version still has
  `pack.json` and is refused. Import your ROM again from the launcher
  (`F2`) or with `pendulum import`; the importer writes `mod.json` and
  removes the old files.
- **Your own packs:** rename `pack.json` to `mod.json` and give it
  `schema_version`, `kind`, `authors` and `requires` as above (move
  `entry_map`/`entry_spawn` into `game.pendulum`). In a root, move
  `assets/<dir>` up to `<dir>`. In an overlay, move edited data, maps,
  palettes and sprite animations under `patches/` (new IDs under `$add`,
  `"_delete": true` entries into `$delete`), and art, audio and scripts
  under `assets/`. Sprite animation `sheet` paths drop their `assets/` prefix.
- **Settings:** a version 1 `settings.json` is upgraded on load: the old
  `pack_order` becomes the mod list (the first root listed becomes the
  chosen root). The client reads external folders listed by path before
  choosing the root and overlay order. It keeps their locations so the
  next launch can find the same packs without `--pack`.
  The original file is kept as `settings.json.v1.bak` on the first save.
  An unreadable pack, an unresolved folder path, or two installed packs
  with the same selected id keep the upgrade in memory. The next launch
  retries the original file ([persistence](ARCHITECTURE.md#stage-2--display--post-processing-pass)).
- **Sandbox saves** made before this change stay in `saves/`; the sandbox
  now saves in `saves/mods/sandbox`. Move slot files across to keep them out of
  the base game's `saves/`.

---

## 6. Editor Schema Autocomplete

Opening any scaffolded pack (or `packs/template/`) in VS Code picks up
`.vscode/settings.json`, binding every root document to its schema under
`schemas/` (for example [map.schema.json](../schemas/map.schema.json)) and
every file under `patches/` to its patch schema (for example
[items.patch.schema.json](../schemas/items.patch.schema.json)). If you
extend engine structs in `pendulum-schema`, keep schemas in sync with:

```sh
cargo run -p pendulum-schema --bin gen-schemas
```

---

## 7. Multi-Error Pack Validation, JSON Diagnostics & Stack Inspection

`pendulum validate` checks JSON syntax, `.script` syntax, pack dependencies, entry points, database cross-references, map geometry, Mode 7 / HDMA / wind hazard bounds, and script-to-data links across the entire stack—collecting all diagnostics in one pass with source snippets and closest-match suggestions:

```text
error[script.unknown_command]: unknown script command `sayy`
  --> packs/my_story/scripts/opening_clearing.script:4:3
   |
 4 |   sayy("guide.greeting")
   |   ^^^^
   = help: did you mean `say`?
```

- Pass `--json` to `pendulum validate` to emit a structured JSON envelope (`ok`, `strict`, `error_count`, `warning_count`, `pack_ids`, `diagnostics`) for editor integrations and CI checks.
- Run `pendulum inspect <packs...> [--json]` to print the resolved mount order, per-overlay patched/added documents and asset overrides, whether saves stay in `saves/` or isolate to `saves/mods/<slug>` (and which files caused isolation), entry point, and effective database counts.
- Undocumented flags tested in `if flag(...)` without a matching entry in `data/flags.json`, `set_flag(...)`, era `unlock_flag`, wind hazard `calm_flag`, or minigame `win_flag`/`result_flag` emit `script.unknown_flag` warnings, unknown actors on bound maps emit `script.unknown_actor` warnings, unknown sprite IDs in `set_actor_sprite(...)` emit `script.missing_sprite` errors (the built-in `"trigger"` sprite is always allowed), and unknown button names in `input_held(...)` / `input_pressed(...)` emit `script.unknown_input` errors.

---

## 8. Authoring Maps in Tiled (`.tmj`)

Export Pendulum maps to editable Tiled JSON (`.tmj`) alongside materialized tileset PNG atlases, edit visually in Tiled, and re-import cleanly:

```sh
cargo run -p pendulum-client -- tmj export packs/template/maps --out target/tmj
cargo run -p pendulum-client -- tmj import target/tmj --out packs/my_story/maps
```

- Visual tilelayers preserve `z_order`, `blend`, `tileset`, `opacity`, `parallax_x`/`parallax_y`, per-cell sub-palettes (`palettes`), H/V tile flips, and `*:priority` high-priority overlays.
- Use the optional integer property `bottom_blank_rows` (0–223) to mask the
  bottom of the 224-line world image during field play and on-map battles.
  Zero is the default and is omitted on export. Mode 7 and full-screen
  overlays temporarily restore the full height. Imported indoor locations
  use 13. This changes neither the camera bounds nor walkability.
- Set `blend` to `additive_5bit` for full-strength addition on a shared background grid. At full opacity each channel adds two five-bit values, clamps at 31, then expands to RGB8. The GPU path does this below actors when the preceding planes are normal and stationary relative to the map. Independently scrolling layers, above-actor planes and earlier GPU effects keep the client's additive blending. The existing `additive` mode is unchanged.
- Collision uses the hidden `collision` layer; spawns, exits, actors, Mode 7 `landing_zones`, and wind `wind_shelters`/`wind_slips` map to Tiled `objectgroup` layers in pixel coordinates aligned to `tile_size`.
- Optional `tile_copy` backing-canvas settings, off-screen layer patches, and off-screen patch `collision` round-trip through the map's `tile_copy_json` string property (alongside `mode7_json`, `wind_hazard_json`, and `hdma_json`). Leaving `tile_copy_json` unset or empty omits `tile_copy`. Omitted JSON fields use `TileCopyConfig` defaults (`cell_tiles: 1`, `crop_origin_x/y: 0`, empty `patches`/patch `layers`/patch `collision`), and invalid, duplicate, or mistyped values are rejected on import.
- A spawn defaults to the center of its tile. Use `"anchor": "origin"` to
  stand on the top-left corner of the tile. The player's collision box then
  spans four tiles, so both tile coordinates must be positive. Imported
  exits from locations to the overworld use this placement. Scripted
  warps keep their centered placement. Tiled uses the same optional
  `anchor` string property on spawn objects.

---

## 9. `.script` DSL Reference

Scripts live in `scripts/<script_id>.script`, use `#` for line comments, and group event instructions inside actor/map handlers:

```text
handler new_game("map_id") { ... }
handler enter_row("map_id", 5) { ... }
handler init("map_id") { ... }
handler activate("actor_id") { ... }
handler touch("actor_id") { ... }
handler custom_slot("target_id") { ... }
```

On a fresh simulation the entry map's `new_game` handler runs before
`init`. Returning to the map runs only `init`. Restoring a save replaces
the initial state with the saved one.

For packs with a `new_game` handler, New Game+ starts with the flags and
variables from fresh startup, captured before the first tick. Put starting
story writes before any dialogue or wait. New Game+ keeps the cleared
save's gold and does not award starting gold again. Packs without this
handler still reset to their declared flag defaults and empty variables.

`enter_row` runs when player movement enters the given zero-based tile row
from either direction, before ordinary interactions and exits. Spawning,
scripted movement and walking along a row do not trigger it. Guard one-time
events with a saved flag.

### Control Flow & Conditions

- `if [not] <condition> { ... } [else { ... }]`
  - `flag("flag_id")`
  - `var("var_id", "==|!=|<|>|<=|>=|&||", value)`
  - `var_cmp("lhs_var", "==|!=|<|>|<=|>=|&||", "rhs_var")`
  - `has_item("item_id"[, min_count])`
  - `in_party("character_id")`
  - `has_gold(amount)`
  - `era("era_id")`
  - `actor_active("actor_id")` — true when the actor exists on the current map and is visible
  - `actor_near("actor_id")` — true when the actor is adjacent to the player
  - `input_held("button")` / `input_pressed("button")` — `"button"` must be one of `"confirm"`, `"cancel"`, `"dash"`, `"up"`, `"down"`, `"left"`, `"right"`, or `"any"`
- `choice("dialogue_id") { option("Label") { ... } ... }` (`2..=8` options)

### Commands

| Category | Commands |
| --- | --- |
| **Dialogue, Flags & Vars** | `say("dialogue_id")`, `choice("dialogue_id")`, `set_flag("flag_id", true\|false)`, `set_var("var_id", value)`, `add_var("var_id", delta)`, `sub_var("var_id", delta)`, `copy_var("dst_var", "src_var")`, `set_bits("var_id", mask)`, `clear_bits("var_id", mask)`, `add_var_var("dst_var", "src_var")`, `sub_var_var("dst_var", "src_var")`, `and_var("var_id", mask)`, `xor_var("var_id", mask)`, `shr_var("var_id", shift)`, `random_var("var_id")` |
| **Spatial Queries** | `get_actor_pos("actor_id", "dst_x_var", "dst_y_var")`, `get_player_pos("dst_x_var", "dst_y_var")`, `get_actor_facing("actor_id", "dst_var")`, `get_player_facing("dst_var")` |
| **Inventory, Gear & Gold** | `give_item("item_id", count)`, `give_item_var("var_name")`, `equip_item("character_id", "item_id")`, `take_item("item_id", count)`, `count_item("item_id", "dst_var")`, `give_gold(amount)`, `take_gold(amount)` |
| **Party & Healing** | `add_party("character_id")`, `remove_party("character_id")`, `set_party_leader("character_id")`, `heal_party()`, `heal_party_hp()`, `heal_party_mp()`, `regroup_party()` |
| **Movement & Facing** | `move_actor("actor_id", x, y[, speed_subpx])`, `move_player(x, y[, speed_subpx])`, `move_actor_vector("actor_id", angle, steps[, speed_subpx])`, `move_player_vector(angle, steps[, speed_subpx])`, `move_actor_to_actor("actor_id", "target_actor_id"[, speed_subpx])`, `move_actor_to_player("actor_id"[, speed_subpx])`, `move_actor_vars("actor_id", "x_var", "y_var"[, speed_subpx])`, `face_actor("actor_id", "up\|down\|left\|right")`, `face_player("up\|down\|left\|right")`, `face_actor_player("actor_id")`, `face_actor_actor("actor_id", "target_actor_id")` |
| **Actor Presentation** | `set_actor_visible("actor_id", true\|false)`, `set_actor_sprite("actor_id", "sprite_id")`, `set_actor_solid("actor_id", true\|false)`, `play_actor_anim("actor_id", anim_id, looping)`, `set_actor_pose("actor_id", pose_id)`, `reset_actor_anim("actor_id")`, `set_actor_priority("actor_id", priority)`, `set_actor_palette("actor_id", palette_slot)`, `set_actor_speed_var("actor_id", "var_name")` |
| **Map Edits** | `copy_tiles(src_x, src_y, width, height, dst_x, dst_y, mask)` |
| **Camera & FX** | `camera_pan(x, y, ticks)`, `camera_scroll(x, y[, ticks])`, `camera_reset(ticks)`, `fade_screen(alpha_pct, ticks[, r, g, b])`, `screen_shake(intensity_px, ticks)`, `portal_effect(ticks)`, `wait(ticks)` |
| **Audio** | `play_music("track_id")`, `stop_music()`, `set_music_volume(volume_pct[, ticks])`, `play_sfx("sfx_id")` |
| **Maps, Encounters, Screens & Endings** | `warp("map_id", "spawn_id")`, `set_era("era_id")`, `travel_era("era_id"[, "spawn_id"])`, `start_battle("encounter_id", "enemy_1"[, ...])`, `start_field_battle("encounter_id", "actor", "enemy", slot[, ...])`, `start_minigame("minigame_id")`, `open_shop("shop_id")`, `open_party_switch()`, `open_save_menu()`, `rename_character("character_id")`, `rename_vehicle()`, `board_vehicle()`, `trigger_ending(["ending_id"])` |

Use `copy_tiles(1, 2, 3, 1, 6, 4, 9)` to copy a three-cell row
from (1, 2) to (6, 4) on both `bg1` and the collision grid. Add the
mask values for the planes to copy.

| Plane | Value |
| --- | ---: |
| `bg1` | 1 |
| `bg2` | 2 |
| `bg3` | 4 |
| Collision | 8 |

Coordinates start at zero. By default a cell is one tile, and both
rectangles must fit on the map. A map can set `tile_copy` to include
off-screen cells. Its `canvas_width`, `canvas_height`, `crop_origin_x`
and `crop_origin_y` use cells, each `cell_tiles` tiles on a side.
Patches can supply initial off-screen tiles. The visible map takes
precedence where it overlaps a patch. The canvas can hold 262,144
tiles, with up to 1,024 patches and 1,048,576 patch tiles across
all planes.

Copies run in place, left to right and then down. Copying a row one
cell to the right repeats its first cell across the destination.
Edits last until you leave the map. Saves keep up to 256 operations
after removing overwritten edits. A copy that exceeds the limit
stops that script before it can apply dependent changes.

A hot reload keeps valid interactive edits. If all edits came from
the initial, synchronous part of `init`, changing that handler or
its progression conditions makes the game evaluate it again.
An unrelated reload keeps a one-time edit even if the script has
already set its own flag.

Both camera commands take map-local tile coordinates. `camera_pan` centres
the view on the middle of that tile. `camera_scroll` aligns the top-left
corner of the logical 256×224 frame with the top-left corner of the tile;
omitting `ticks` pans each axis independently at `1 px/tick` (matching
`$C0:91AC`), while `0` snaps immediately and a positive count interpolates
over that many ticks. Pans starting from player follow mode begin at the
map-edge-clamped camera position, and the client still fits the displayed
view to the map and window.

Use `start_battle` for a fixed lineup. For a live group, pass one or more
actor, enemy and slot triples to `start_field_battle`. Name each actor
once. The command considers visible actors in argument order, using the
logical camera (centred on the player if no camera command is active).
Measure both the actor and the frame origin in whole 16-pixel cells.
Offsets 1–14 horizontally and 1–13 vertically qualify.

The first six qualifying actors write slots 0–7. A later write to the same
slot replaces the earlier one. The fight uses occupied slots in ascending
order and can include several actors of the same enemy type. With no
qualifying actors the script continues immediately.

An optional final argument such as `removed_slots="result"` names a
variable replaced on every battle exit (victory, flee, or defeat) with the
8-bit mask of field slots whose enemy was removed before exit (KO, multipart
collapse, or enemy flee; cleared again if revived or replaced, and unaffected
by non-lethal statuses), matching `$C1:845A` / `$FD:AAB0`. Victory resumes the
handler after writing the mask; flee and defeat clear remaining queued ops
after writing it, and an empty group leaves the variable alone. Omit the
argument to keep the fight independent of event variables. See the
[import limits](ORACLE.md#field-encounters) for cartridge events.

---

## 10. Live Dev Hot-Reload (`--dev`)

Launch the client with `--dev` to watch every mounted pack directory via native OS filesystem events (event-driven; no timers or background polling):

```sh
cargo run -p pendulum-client -- --dev --pack packs/my_story
```

- **Crash-proof validation**: whenever files change, Pendulum validates the mounted packs with `validate_packs` before swapping (a file added or removed is picked up by the reload, which mounts the folders afresh). Syntax or cross-reference errors appear in an on-screen toast while the active game keeps running untouched.
- **State preservation**: valid reloads snapshot and restore party, flags, inventory, gold, and player coordinates (automatically repositioning to the map's spawn if a map shrinks or moving back to the entry map if the active map was deleted).
- **Controls**: press `F5` to force a manual reload, or `F6` to pause/resume automatic reload on save.

---

## 11. In-Game Mod Load-Order Manager (`F3`)

Press `F3` at any time (or choose **Manage Mods & Load Order [F3]** in the `F2` Launcher) to edit the mod list:

- **List**: the chosen root, then every total conversion and overlay found in `--packs-dir` (default `packs/`), in folders kept from earlier `--pack` runs, and in the running game, each with its kind and requirements.
- **Editing**: toggle packs with `Space`/`Enter`, move them with `Shift+Up`/`Shift+Down` or `[`/`]`, and rescan with `R`. The panel shows what the load-order rules ([section 3](#3-load-order)) make of the list as you edit, including the order that would fix a refused one.
- **Apply**: `A` validates the list; only an accepted list mounts. The running game swaps to it (keeping the session when nothing changes) and the list is saved to `settings.json`. A refused list leaves the game and the saved list as they were.
- **Launcher**: *Launch Extracted Base Pack* and *Launch Sandbox Demo Pack* play that root unmodded: it becomes the chosen root and every mod is kept in the list, disabled.

---

## 12. Formulas & Rule Tables (`rules/*.json`)

Packs can override combat and progression formulas without writing code by placing `rules/<name>.json` in a root (or `patches/rules/<name>.json` in an overlay; schemas: [rules.schema.json](../schemas/rules.schema.json), [rules.patch.schema.json](../schemas/rules.patch.schema.json)). Every expression is parsed, type-checked, and lowered to deterministic `kit-expr` bytecode at mount/validation time; unoverridden slots execute Pendulum's compiled Rust defaults with zero VM overhead, and runtime faults (such as division by zero or budget exhaustion) fall back safely to compiled defaults.

```json
{
  "formulas": {
    "battle.physical_damage": "max(1, (power * 3 - defense) / 2)"
  },
  "rule_tables": {
    "battle.elemental_modifier_pct": [
      { "id": "weak", "priority": 10, "when": "affinity == \"weak\"", "value": "200" },
      { "id": "default", "priority": 0, "value": "100" }
    ]
  }
}
```

### Formula Slots (`formulas`)

| Slot ID | Signature |
| --- | --- |
| `battle.physical_damage` | `(power: int, defense: int) -> int` |
| `battle.tech_physical_damage` | `(tech_power: int, sum_power: int, target_defense: int, hit_count: int) -> int` |
| `battle.tech_magic_damage` | `(tech_power: int, sum_magic: int, target_magic_defense: int, hit_count: int) -> int` |
| `battle.tech_heal` | `(power: int, caster_magic: int) -> int` |
| `battle.crit_damage` | `(raw_damage: int, attacker_power: int, attacker_crit_rate: int) -> int` |
| `battle.evade_chance_pct` | `(attacker_hit: int, target_evade: int) -> int` |
| `battle.atb_increment` | `(speed: int, is_slow: bool, is_haste: bool) -> int` |
| `progression.exp_for_next_level` | `(level: int, table_exp: int) -> int` |

### Rule Tables (`rule_tables`)

| Table ID | Signature & Return Convention |
| --- | --- |
| `battle.elemental_modifier_pct` | `(affinity: str, has_protect: bool, has_barrier: bool, is_physical: bool, core_protected: bool) -> int` (`0` = immune, negative = absorb `-pct`, positive = percentage where `100` = `1.0x`) |
| `battle.ai_policy` | `(hp_pct: int, turn: int, times_hit: int, alive_allies: int, alive_party: int, has_status: bool) -> str` (`"attack"`, `"wait"`, `"tech:<id>"`, or `""` to defer to `data/enemy_ai.json`) |

Both `formulas` and `rule_tables` are per-slot patchable maps: two unordered overlays claiming the same slot or table with differing payloads are refused as a semantic conflict until ordered with `load_after`/`load_before` (identical writes are informational under `kit-pack`'s default conflict policy).

---

## 13. Runtime Hooks, Capabilities & Sandboxed WASM Providers

Pendulum embeds `kit-runtime`, `kit-script`, `kit-state`, and `kit-wasm` in `pendulum-core` (pure Rust, Bevy-free, deterministic):

- **Host capabilities (`mod.json` `capabilities`):** `mod_state.read`, `mod_state.write`, `sim.dialogue`, `sim.audio`, `sim.economy`, `sim.battle`, `sim.field`, `sim.progression`, `wasm_battle`, and `wasm_progression`. Cross-pack state capabilities (`mod_state.read_any`, `mod_state.cross_pack`) are disabled by default so packs stay confined to their own `<pack_id>:` namespace.
- **Rust-installed hooks & `kit-script` coroutines (`PendulumModRuntime`):** Distinct from pack-authored `.script` event handlers ([section 9](#9-script-dsl-reference)), `PendulumModRuntime` exposes a Rust API for 5-phase hooks (`Register` runs as a separate registration pass; gameplay events dispatch in `Observe → Before → Replace/default → After` order across `field.tick`, `field.map_enter`, `battle.start`, `battle.turn`, `battle.damage`, and `battle.victory`), capability-gated command buffers (`SetFlag`, `SetVar`, `QueueSfx`, `EmitNotice`, `GrantGold`, `GrantItem`) with transactional rollback, and cooperative `kit-script` coroutines. When mounting content packs from disk, the pack loader automatically stages and installs declared `wasm_providers` from `rules/*.json`.
- **Sandboxed WebAssembly providers (`rules/*.json` `wasm_providers`):**

```json
{
  "wasm_providers": {
    "battle.damage_model": {
      "module": "wasm/custom_damage.wasm",
      "export": "physical_damage",
      "call_fuel": 25000
    }
  }
}
```

  - **Slots & required capabilities:** `battle.damage_model` (`wasm_battle`) and `progression.curve` (`wasm_progression`). `call_fuel` is optional (default `100,000`, clamped to `1..=100,000`).
  - **ABI & host imports:** Exported functions must have exact signature `(i32, i32) -> i32` (checked at mount/validate time via `wasmparser`). Only the `"pendulum"` import namespace is allowlisted, exposing `read_context_field`, `read_flag` (requires `mod_state.read`), and `read_var` (requires `mod_state.read`).
  - **Determinism & isolation:** Powered by `wasmi` with no WASI, no floats, and no `start` function. Each call instantiates a fresh `WasmInstance` from the immutable staged module so mutable guest state never leaks across calls, UI queries, clones, or save restores. Every field (`module`, `export`, `call_fuel`) and the `.wasm` asset itself must belong to the same non-`base` pack layer (preserving `SaveScope::Profile`). On trap or fuel exhaustion during live gameplay, the provider poisons for that runtime instance and falls back directly to compiled Rust vanilla defaults without running competing formulas (observational read-only progression queries for UI or oracle checkpoints never poison the live gameplay provider).

---

## 14. Presentation Overrides (`themes`, `audio_cues`, `shaders`)

All three presentation seams preserve `SaveScope::Vanilla` (`saves/`):

- **UI themes (`themes/*.json` / `patches/themes/*.json`):** Per-token patchable `colors` (`#RRGGBB` or `#RRGGBBAA`), `spacing` (`0..=1024`), `borders` (`0..=1024`), and `fonts` stems (schemas: [themes.schema.json](../schemas/themes.schema.json), [themes.patch.schema.json](../schemas/themes.patch.schema.json)). Default tokens include `panel.outer_bg`, `panel.outer_border`, `panel.inner_bg`, `panel.inner_border`, `panel.battle_inner_bg`, `text.header`, `text.body`, `text.hint`, `hp.ok`, `hp.low`, `hp.ko`, `mp.accent`, `panel.padding`, and `panel.frame`. All default color, spacing, border, and font tokens (`"pixel"`, `"hd"`, or `"body"` fallback) actively restyle live `UiTrustZone::Moddable` gameplay windows and HUDs (dialogue, field menu, shop, battle HUD, title/session screens, ending/credits, reflex minigame, wind hazard banner, and Mode 7 HUD), updating immediately on pack swap or dev hot reload. Overrides apply **only** to `UiTrustZone::Moddable` gameplay UI; protected Settings, Launcher, Mod Manager, dev-reload toast, recovery, and fatal-error surfaces stay permanently locked to immutable `UiTrustZone::TrustedOverlay` palettes and built-in fonts.
- **Logical audio cues (`audio_cues/*.json` / `patches/audio_cues/*.json`):** Maps logical cue IDs (such as `"bgm.title"` or `"sfx.confirm"`) to `bus` (`music`, `sfx`, `voice`, `ambient`, `ui`), `asset_stem`, `volume_pct` (`0..=200`, default `100`), `pitch_cents` (`-1200..=1200`), `looping`, and optional `fallback_stem` (schemas: [audio_cues.schema.json](../schemas/audio_cues.schema.json), [audio_cues.patch.schema.json](../schemas/audio_cues.patch.schema.json)). Assets resolve layer-first across `ogg`, `wav`, `flac`, and `spc` and respect the player's audio source preference (`Authentic SPC700` vs `Mod / Orchestrated`).
- **WGSL shaders (`shaders/<slot_id>.wgsl` in roots, `assets/shaders/<slot_id>.wgsl` in overlays):**
  - `post.crt`: fragment post-process slot (`@fragment fn fragment(...) -> @location(0) vec4<f32>`, allowed bindings `@group <= 1` or `@group(2) @binding(0..=2)`).
  - `battle.effect`: fullscreen battle-effect overlay fragment slot (`@fragment fn fs_main(...) -> @location(0) vec4<f32>`, allowed bindings `@group <= 1`).
  - Shaders are read within the 64 KiB cap, validated via `kit-ui` + `naga` (syntax, semantics, fragment output type, and pipeline binding interface) with `ValidateShader::Enabled`, and fail closed to the built-in shader on any error.

---

## 15. Unified `pendulum mods` CLI

In addition to `pendulum validate`, `pendulum inspect`, and `pendulum new-pack`, Pendulum exposes the unified `reborn-kit` mod catalog CLI:

```sh
# Inspect discovered packs in packs/ (or explicit --pack dirs), load order, save scope & SHA-256 stack fingerprint
cargo run -p pendulum-client -- mods inspect --packs-dir packs --root sandbox
cargo run -p pendulum-client -- mods inspect --pack packs/sandbox --pack packs/my_addon --json

# Run full reborn-kit + Pendulum domain validation (including shader/WASM/rules checks)
cargo run -p pendulum-client -- mods validate --pack packs/sandbox --pack packs/my_addon --json

# Scaffold a minimal overlay or total conversion pack (pass --schemas-path to populate .vscode/settings.json)
cargo run -p pendulum-client -- mods scaffold packs/my_addon \
  --id my_addon --name "My Addon" --kind overlay --base-id sandbox --schemas-path ../../schemas
cargo run -p pendulum-client -- mods scaffold packs/my_tc \
  --id my_tc --name "My Story" --kind total-conversion --schemas-path ../../schemas
```

Omitting `--schemas-path` still creates `mod.json` (plus a starter `maps/opening_room.json` wired as `entry_map` for total conversions) without VS Code schema mappings.

License: MIT — see [LICENSE](../LICENSE).
