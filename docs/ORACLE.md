# SNES reference captures

Pendulum reads local snapshots to check its simulation. Its MIT-licensed
`pendulum-oracle` tool can decode dumps and run synthetic tests without
access to a cartridge or emulator.

For local reference runs we use the Rust `snes-core` library from
[jgenesis](https://github.com/jsgroth/jgenesis/tree/f4558c40f1852fe497c90472011acc60acf64fc5/backend/snes-core)
(GPL-3.0). Pendulum is independent of the emulator project. The upstream
base is `f4558c40f1852fe497c90472011acc60acf64fc5`. Our private development
fork at `69ffc4a44051c08a0b17beb5e6e89529c53ebaf0` adds seeded power-on
work RAM and read access to live work RAM and cartridge RAM. The normal
save callback checks for changes only every 30 frames.

A separate headless driver, `snes-checkpoint`, links the core in its own
process. Keep the driver, its lockfile and the emulator checkout outside
this repository. No GPL code enters the MIT workspace, dependency graph
or release bundles. Keep the image, tapes, manifests and all outputs
private. Use the ignored `oracle-local/` directory or a location outside
the checkout.

## Input tapes

Use `pendulum-oracle capture-schema` with `tape`, `manifest`, `frame-receipts`,
`client` or `native-route` to print the corresponding JSON Schema. The tools
also check the relationships between frames, inputs, files and hashes.

A version 1 tape has four fields.

- `version` is 1. `seed` is an unsigned 64-bit power-on RAM seed.
- `runs` holds consecutive `{frames, pad}` objects starting at frame 1.
  Each run lasts a positive whole number of frames. Player one's mask
  uses bits 0 through 11 for R, L, X, A, Right, Left, Down, Up, Start,
  Select, Y and B. Release all buttons with zero. Opposite directions
  on the same axis are invalid.
- `checkpoints` holds one or more `{frame, name}` objects in strictly
  increasing frame order within the tape. Use 1–64 ASCII letters,
  digits, underscores or hyphens. Names must be unique ignoring case.

The first `FrameRendered` return counts as frame 1. Hold that frame's pad
through every poll up to and including the returning tick. The driver
captures the renderer's image and samples memory immediately after the
tick, before the new vertical blank's interrupt handler runs. Automatic joypad
reading, when enabled, follows that return. By then the driver has switched
to the next pad. The emulator latches player one at the end of the read
(`$4212` bit 0 clears and `$4218–19` hold the result). This establishes
when the value is available. The game may read it later, skip a read or
poll manually. Align events separately before comparing simulation steps.

## Repeat a local run

Set `SNES_DRIVER` to the trusted local executable, `SNES_TAPE` to the
input file and export `SNES_ROM` with the path to your verified image.
The driver checks the same US v1.0 payload as the importer after removing
an optional copier header. It boots with no save file and keeps writes in
memory. Each output directory must be new. Use a private parent
directory on a filesystem that supports hard links. The verifier
stages each seal and frame receipt in its output directory and links
the complete file into place without replacing an earlier result.

```sh
(
  set -eu
  umask 077
  mkdir -p oracle-local
  work=$(mktemp -d oracle-local/run.XXXXXXXX)
  echo "$work"
  for run in first repeat; do
    cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
      record --driver "$SNES_DRIVER" --tape "$SNES_TAPE" --out "$work/$run"
  done
  diff -qr "$work/first" "$work/repeat"
  cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
    verify-recording --tape "$SNES_TAPE" --dir "$work/first"
)
```

The recorder checks the driver binary's SHA-256 against its report.
The manifest also records the seed, core revision, compiler, clock,
dimensions and SHA-256 digests of the cartridge payload, input file,
driver source, lockfile and every output. Pin these inputs and builds
when repeating a run. Only a verified run gets a `manifest.sha256`.
Discard incomplete runs. Offline verification needs just the original
tape and recording. The checksum detects changes to the manifest but
doesn't authenticate its author.

Each checkpoint filename starts with its frame number and name. The
[checkpoint reader](../crates/pendulum-oracle/src/checkpoint.rs) accepts
the 131,072-byte `.wram` and 8,192-byte `.srm` files. The `.rgb` file is
the full, unscaled frame in row-major RGB24. Read its width and height
from `manifest.json`.

Set `work` to the directory printed above and `point` to a checkpoint's
path without its extension. Choose a slot written by a menu save. The
reader rejects an entirely erased slot (all `0xff`). It does not validate
a save checksum. Compare the two snapshots at the save itself, before
play changes the live state.

```sh
cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
  dump-checkpoint --wram "$point.wram" --out "$work/live.json"
cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
  dump-checkpoint --sram "$point.srm" --slot 0 --out "$work/slot.json"
```

Matching runs establish repeatability for that build. To check input
delivery, repeat with the same seed and all buttons released. Check for
agreement before the first press and a difference after the game reacts.
Native parity needs a separate comparison at the same event.

## Pinned frame receipts

Set `work` to the private run directory printed above. The two exports
verify the complete recordings independently. Each output file must be new.

```sh
(
  set -eu
  umask 077
  for run in first repeat; do
    cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
      frame-receipts --tape "$SNES_TAPE" --dir "$work/$run" --out "$work/$run.json"
  done
  cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
    compare-frames --tape "$SNES_TAPE" --dir "$work/first" --repeat "$work/repeat"
  cmp "$work/first.json" "$work/repeat.json"
)
```

`capture-schema frame-receipts` describes the version 1 document. The
SHA-256 of the verified manifest identifies the recording. The tape hash,
seed, clock and pixel format apply to every receipt. Each entry in tape
order identifies the frame number, width, height and SHA-256 of the full
RGB24 image. The MIT `kit-oracle` crate defines the per-frame receipt and
compares RGB bytes. Pendulum restricts the allowed video modes and checks
the tape, clock, producer and recording seal. Keep the document with the
private recordings.

`compare-frames` requires two distinct directories and verifies both
sealed recordings against one input tape. Only independent boots establish
repeatability. The tool cannot distinguish a copied recording from a replay.
For each frame the tool checks the dimensions and the verified RGB hashes.
If the hashes differ it scans the pixels in raster order and reports the
first differing frame and zero-based coordinates from the top left.
Differences print `FAIL` on stdout. Invalid recordings
produce errors on stderr. Both exit with status 1. Compare the receipts as
well to check the full manifest, including RAM hashes and driver provenance.
If the earlier directory diff failed, this sequence can locate the first
pixel difference before checking whether the receipts agree.

## Read the native display

The importer rounds each BGR555 channel to the nearest 8-bit value. Reimport
older base packs before comparing them. The earlier bit expansion differs by
one level at 5-bit values 3, 7, 24 and 28. Existing RGB8 mod colours pass
through unchanged. Comparisons still require an exact match.

Reimport older packs to update location tiles and layer order. The first
property byte selects the upper half of the 512-entry metatile table.
The US routine at `$C0:A5F5` expands it into `$7E:30C0` for the layer
readers at `$C0:762D` and `$C0:79EA`.
Bit 0 adds 256 to the first layer's index and bit 1 does the same for the
second layer. The third layer keeps its own 8-bit index. For tiles of equal
priority, the importer now puts `bg1` in front of `bg2`. Custom maps keep
their authored grids and `z_order` values.

The location header selects the third layer's blend. The US routine at
`$C0:A40B..$C0:A458` expands byte 4 into the main and sub screen masks and
copies byte 5 to `CGADSUB`. When the two backgrounds participate in full
addition, the importer chooses [five-bit addition](MODDING.md#8-authoring-maps-in-tiled-tmj).
A comparison that only checks layer order can miss this error. For example,
5-bit levels 1 and 2 add to level 3, which expands to 25.
Adding their already expanded values gives 24.

### Imported map edits

Reimport a pack to get event-driven map changes. The US handlers for
`0xE4` and `0xE5` (`$C0:3D97`, `$C0:3DC5`) use the plane flags at
`$C0:AF4E`. The importer converts inclusive source bounds into
[`copy_tiles`](MODDING.md) operations. It keeps the original 64×64
metatile coordinate space, including source cells outside the playable
crop. One 16×16 metatile covers four 8×8 tiles. Both opcodes update the
native map on execution. Separate timing of transfers to VRAM remains
unmodeled.

The load hook at `$C0:595C` also runs object zero's second function.
The importer keeps its tile copies, local setup and conditions. When a
prior actor action would yield, the importer can run the copies first
only if the statements commute. Conflicting writes, condition changes
or a blocking action keep the original order. Check
`ExtractedEvents::tile_copy_audit` for these cases, skipped instructions
and partial properties.

An expanded tile needs both its low byte and bank bit. Collision needs
both shape and terrain. A disjoint copy can establish that a later
instruction already has the missing property at the destination. That
evidence expires when either region changes and must hold on every
incoming branch. When a location's raw map and event script statically
prove that every cell in a copy's source and destination rectangles keeps
its initial `p0 >> 2` elevation shape (`$C0:9AE3`) invariant across all
`P0` writes, a terrain-only or visual-plus-terrain copy (`P2` without full
`P0`) also projects cleanly onto single-plane collision. The importer skips
remaining combinations it cannot represent. Explicit `0x8E` actor sprite
priority flags (`$C0:4C74` / `$C0:B334`) now place OAM priority-3 actors
above high-priority background tiles (`BG1`/`BG2` hi) and respect OAM
queue order (`0x04` back, `0x00` normal, `0x08` front) within each band;
automatic per-tile sprite priority (`0x80` bit 7 via `$7E:7000`) and the
separate `0xE4`/`0xE5` VRAM transfer schedule remain unmodeled.

### World camera sampling

On 2D maps, including overlays and conversions, the [world camera](ARCHITECTURE.md)
applies a one-row offset after clamping. The synthetic scanline test places a
stripe on map row 23 and checks display row 22 and its neighbors. It also checks
sprite alignment, parallax, screen-space effects and Mode 7.

The comparison target stays 256×224. A sample below a map's south edge
shows the black background. Separately, seven sampled indoor field and
battle views on the reference route have black rows 211 through 223.
All six sampled overworld views retain content in those rows. The importer
uses this boundary for indoor locations. Other locations and scene modes
still need individual verification.

The [map setting](MODDING.md#8-authoring-maps-in-tiled-tmj) masks the world after sprites
and before the UI. A centered 208-line room already has eight rows of
padding below it, so only its last five rows are hidden. The GPU tests
check the adjacent scanlines, an actor straddling the boundary, a room
change and overlay transitions. A matching boundary does not establish
actor or camera parity.

The `pendulum-readback` tool uses the desktop client's Bevy systems and renders
without a window. The world camera feeds the normal post-process material.
The display and UI cameras draw into one 256×224 sRGB target in that order.
The client reads it after submission, removes alpha and row padding, and
writes RGB24. By default this includes the top-left desktop status banner,
menus and fades. Pass `--hide-status-banner` (shared with the `pendulum`
desktop client) to omit only the banner for this run. Both clients keep the
UI camera, dialogue, menus, battle HUD, settings and display effects.
The option leaves `settings.json` unchanged.
A menu sized for a desktop window can wrap or clip at this resolution. The
`smoke` command checks individual outputs such as map planes.

The default clock is an **entry diagnostic**. The first sample is the booted
client at native tick zero. It skips the intro. A button already held
at entry needs a release before its next press. Each subsequent pad from
the tape drives one fixed update, with ordinary keyboard input. Directions
apply in that update. Confirm and Cancel reach the next fixed update
through the desktop input latch. A menu can pause simulation, so the
receipt records each actual tick separately. At each sample the client
writes its full live state with `to_save_data()`. The two reads of the
display must leave that state unchanged. The seed belongs to the
reference emulator. Establish equivalent gameplay events and animation
phases independently before claiming cartridge timing or visual parity.

The host uses the default bindings. A and B press Confirm and Cancel,
X opens the menu, L and R move between tabs and Start opens Settings.
Select and Y are unsupported. Graphics start with square pixels, integer
scaling, snapped pacing, the raw shader and the classic font. Render
preparation waits for the embedded shaders, textures and pipelines with
zero fixed updates. Two reads of each sample must agree. Audio, physical
devices, launcher ROM discovery and live reload are disabled. The host mounts the
specified packs in order and isolates settings and saves in the output.

The Linux CI job (`.github/workflows/ci.yml`) uses Mesa's software Vulkan
driver (Lavapipe) for the client and readback display tests on synthetic packs.
Comparing a cartridge recording still requires local inputs.

On Linux, install the pinned Rust toolchain via `rustup` and the system audio,
input, Vulkan loader, and Mesa Lavapipe packages (`mesa-vulkan-drivers`; see
`.github/workflows/ci.yml` for the exact Ubuntu package list). Set `work` to
the private directory printed by the recorder, `SNES_TAPE` to its input and
`PENDULUM_PACK` to the installed pack. Repeat `--pack` for overlays. Use a
fresh directory for each run. Both the recording and its session must be
outside every mounted input. The readback tool resolves the output parent and
checks the location against the base pack, overlays and links used to mount
them before creating it. The capture and session directories are private on
Unix. The native writer uses the [same publication rules](#repeat-a-local-run)
for samples, manifests and seals. A stopped run can leave complete samples
without a seal.

```sh
(
  set -eu
  umask 077
  lvp=""
  for dir in /usr/share/vulkan/icd.d /etc/vulkan/icd.d /run/opengl-driver/share/vulkan/icd.d; do
    [ -d "$dir" ] || continue
    for candidate in "$dir"/lvp_icd*.json; do
      if [ -r "$candidate" ]; then
        lvp="$candidate"
        break 2
      fi
    done
  done
  test -n "$lvp"
  export VK_DRIVER_FILES="$lvp"
  export VK_ICD_FILENAMES="$lvp"
  XDG_RUNTIME_DIR=$(mktemp -d "$(realpath "$work")/runtime.XXXXXXXX")
  export XDG_RUNTIME_DIR
  export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
  unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
  cargo test --locked -p pendulum-readback --test display -- --ignored
  cargo test --locked -p pendulum-client --test ppu_scanline --test bottom_blank_rows -- --ignored --test-threads=1
  cargo build --locked -p pendulum-readback -p pendulum-oracle
  bin=${CARGO_TARGET_DIR:-target}/debug/pendulum-readback
  for run in native native-repeat; do
    "$bin" --pack "$PENDULUM_PACK" --tape "$SNES_TAPE" --out "$work/$run"
  done
  cmp "$work/native/client.json" "$work/native-repeat/client.json"
  verifier=${CARGO_TARGET_DIR:-target}/debug/pendulum-oracle
  result=0
  "$verifier" compare-recording --tape "$SNES_TAPE" --dir "$work/first" \
    --client "$work/native" "$PENDULUM_PACK" || result=1
  "$verifier" compare-frames --tape "$SNES_TAPE" --dir "$work/first" \
    --client "$work/native" || result=1
  exit "$result"
)
```

`capture-schema client` describes `client.json`. Its seal is
`client.sha256`. Each sample records the tape frame, native tick and
shared frame receipt, plus the digest of the adjacent
`<frame>.state.json` snapshot. Both commands verify all image and state
pins before giving a verdict. The state comparison also requires the same
ordered pack contents, including overlays. Pass their paths after the
base pack in the same order used for capture. Producer metadata pins the
executable, the ordered pack contents, the graphics adapter and driver, and
whether the desktop status banner was enabled (`producer.status_banner`,
defaulting to `true` for earlier v1 captures that omit the field). Restrict exact
repeatability claims to the tested build and driver. The comparator
verifies both complete sets before reporting the earliest dimension or
pixel difference. It uses no scaling, clipping or tolerance. A changed
file invalidates its seal or receipt. Keep the whole directory private.

### Pair events reached with different inputs

A menu or a walk may take different numbers of updates on the two systems.
To test the state and picture at events you have identified independently,
keep a separate private native route. Start at the fresh client boot with
all buttons released. Supply these fields in a JSON object.

- `version` is 1. `tape_sha256` is the lowercase SHA-256 of the exact tape file.
- `runs` uses the tape's `{frames, pad}` format and button numbering. Here
  one frame means one fixed client update. Select and Y remain unsupported.
- `updates` gives one cumulative update count per tape checkpoint, in tape
  order. Count even the updates that leave the world tick paused. Zero
  selects the initial display. Counts must never decrease and the last
  must equal the sum of the run lengths.

For example, `[0, 2, 2, 15]` pairs four checkpoints with a 15-update
route. The middle two must have identical state and pixels. A simulation
tick may advance by at most one per update. A route with no input runs
can only sample the boot state.

Use the same isolated shell as above and set `route` to this file.
Pass it to the capture tool and to both comparators.

```bash
"$bin" --pack "$PENDULUM_PACK" --tape "$SNES_TAPE" --route "$route" \
  --out "$work/paired"
result=0
"$verifier" compare-recording --tape "$SNES_TAPE" --dir "$work/first" \
  --client "$work/paired" --route "$route" "$PENDULUM_PACK" || result=1
"$verifier" compare-frames --tape "$SNES_TAPE" --dir "$work/first" \
  --client "$work/paired" --route "$route" || result=1
exit "$result"
```

The `native_route` clock in `client.json` pins both the route file's
SHA-256 and the update counts. Omitting or changing the route invalidates
the comparison. Entry captures keep their original clock and require
the route option to be absent. A match with a route supports only the
caller-selected event pairs. It does not establish cartridge timing,
prove who generated the inputs or explain a difference in animation phase.

## Compare a recording with native state

Use a private directory of native `SaveData` snapshots from
`WorldSim::to_save_data()`. Capture each at the corresponding gameplay
event and name it `<checkpoint-name>.json`. Supply the pack directories
in the order used to produce those saves. Use current snapshots with
explicit gold, party and vitals. The writer omits an empty variables map.

```sh
cargo run --locked -p pendulum-oracle --bin pendulum-oracle -- \
  compare-recording --tape "$SNES_TAPE" --dir "$PENDULUM_RECORDING" \
  --states "$PENDULUM_STATES" "$PENDULUM_PACK"
```

The command verifies the whole recording, then compares every WRAM sample
at zero tolerance. Missing files, invalid states, different pack IDs and
any disagreement fail the run. The report uses point numbers in tape
order and counts differences by field. It omits names and values. Native
snapshots are local inputs. The recording seal covers only the reference
side, so the caller must establish that events line up.

To diagnose where a route splits, replace `--states "$PENDULUM_STATES"`
with `--from-entry`. This aligns tick zero of a fresh native simulation
with the first sample's frame. It never loads cartridge state. Pad k+1 drives
the tick from k to k+1. The first checkpoint's pad seeds A/B edge detection.
The last checkpoint's pad drives the final tick. Directions are held,
A and B use press edges. Other buttons have no core binding. Any such tick
fails the diagnostic even if all compared fields agree.
A held direction starts as a new movement
at entry. The diagnostic cannot establish that the two games reached
the same event.

The comparison covers map, gold, ordered party, the 512-byte story bank
at `$7F:0000` and decoded character fields. A nonzero ROM variable or
set ROM flag outside this bank fails the check. The summary counts
named keys with no cartridge address separately. Storyline, bytes and
bits overlap. The reader
checks stored stats at the native level before equipment bonuses. It
reports missing vitals instead of substituting character definitions.
Checkpoint EXP is cumulative, including in JSON. Native saves keep
progress within the current level. The projection adds the cost of each
completed level using the battle reward curve.
It does not check gear, current HP/MP, tech points or learned techs.
Raw dumps include empty slots and clear bits. Explicit JSON references
to `verify-checkpoint` still select only the fields they specify.

The workspace suite lists the real comparison as ignored. To run it,
export the four paths above and run the following command.

```sh
cargo test --locked -p pendulum-oracle --test compare_recording \
  local_recording_matches_native_snapshots -- --ignored --exact
```

### Opening route

Reimport the verified US v1 image to pick up the first-control entry
([#61](https://github.com/TusanHomichi/pendulum/issues/61)). The importer
follows the naming transition, uses the lead object's last move and turn,
and projects the preceding wallet and story writes into `new_game`.
The intro itself is skipped. The observed handoff puts the player's
feet in the lower-right 8-pixel cell of the last move's metatile.
Ordinary imported move targets still use the upper-left cell.

For a state comparison, sample after entry setup settles. Walk through
the first exit, continue down to the actor's row and confirm the prompts.
Sample again when control returns. Compare those snapshots with
`--states`. The two walks can take different numbers of ticks.
The cartridge polls the player's vertical position. The native event
uses the first 8-pixel row reached on the recorded downward crossing.
Spawning beyond the threshold or approaching from below can behave
differently. The native event keeps the default name at the naming
prompt and sets the story bit after the first dialogue. Actor choreography
and frame timing remain unverified.

The two traced rooms use a static terrain projection. A metatile is
solid when no applicable region admits any player elevation. Split
terrain, elevation changes and live map edits can cause differences.
Other indoor locations retain their existing collision grids, even
when they share raw map data with these rooms.

At both opening stops, all seven records at `$7E:2600` match the starting
levels and experience in the US v1 records at file offset `0x0C0000`
(stride `0x50`, level at +18, 24-bit EXP at +19). The sum of the earlier
level costs at `0x0C2634` equals each starting total. New simulations
therefore start every playable character at zero progress within their
level. Only the starting party joins. Loading an older save fills missing
records from the pack without recruiting anyone. Slots and hot reload
omit unchanged, unequipped future recruits so a pack can remove or edit
them. Use full snapshots for comparisons, since a slot may omit them.

Reimport to pick up the scroll origin for location opcode `$E7`. The
handler at `$C0:3E30` doubles the operands into eight-pixel units, and the
importer emits two-argument `camera_scroll(tile_x, tile_y)`. Matching
`$C0:91AC` (`$10` subpixels per tick per axis), the simulation begins pans
from the edge-clamped follow camera (`$C0:99DE`), advances X and Y
independently at 1 pixel per tick (`max(|dx|, |dy|)` ticks), preserves the
requested override coordinates for `$C0:0617` field-enemy collection, and
clamps the rendered viewport to map bounds. Compare the camera when
`$C0:0617` collects the first encounter's actors. By the active battle
sample the game has cleared the scroll words.

### Field encounters

Reimport to use the [live roster command](MODDING.md) for supported
`$D8` encounters. The request at `$C0:3A83` stores two battle parameters.
The collector at `$C0:0617` walks objects in descending index order,
excluding object zero. It checks visibility and position against the
settled scroll. The builder at `$C0:04ED` uses the first six qualifying
objects, so a lower object index wins a slot collision within those six.
For ordinary `$83` loads, subtract three from the low nibble of the second
operand to get the record index (`$C0:4799`). The battle loader reads the
records in slot order (`$FD:B2A6`).

The importer needs an explicit scroll and an unambiguous set of positioned
enemy actors. Without those, or with a reload, special visibility
(`$7E`), a type-6 load or an unsupported slot, it keeps the earlier
`start_battle` approximation of up to four distinct types. Look for
`start_field_battle` in the generated script to identify live selection.
The simulation samples when the command executes. It skips the cartridge's
scroll-settling delay, considers only real objects, uses ordinary actor
visibility and compacts occupied slots for battle. It does not interpret
the two request flags. The first recorded fight had stationary candidates
during the delay. Other fights can still differ.

On battle exit, `$C1:845A` calls `$FD:AAB0` to replace `$7F:01EE`
with the eight removal marks at `$7E:AE85+k`, one bit per original
battle slot, while `$7F:01EC` records `0` on victory (`$C1:817A`) and
party flee (`$C1:81F9`) and `1` on party defeat (`$C1:813F`). The
recorded fight shows one removal during combat and both at the reward,
with the byte updated only by the latter sample. Reimport to get the
`removed_slots` argument on live encounters. The simulation tracks
per-slot removals live across enemy KO, multipart collapse, enemy AI flee,
and revive/phase replacement, and commits both `$7F:01EE` and `$7F:01EC`
on victory, party escape, and party defeat. Non-lethal statuses (`Poison`
clamped at 1 HP, `Stop`, `Sleep`) leave slot bits clear. Fixed lineups
still lack slot information, and `$D8` request flags remain unmodeled.

The entry diagnostic misses menu inputs and the battle. Use
`--states` with snapshots taken at corresponding events to compare
rewards and saves ([#63](https://github.com/TusanHomichi/pendulum/issues/63)).
