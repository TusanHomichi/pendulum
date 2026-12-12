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
or release bundles. Keep cartridge images, inputs, manifests and all
captured data private and outside the checkout too.

## Repeat a local run

Set `SNES_DRIVER` to the local driver executable, `SNES_TAPE` to a local
input file and export `SNES_ROM` with the path to your verified image.
The driver checks the same US v1.0 payload as the importer after removing
an optional copier header. It boots with no save file and keeps writes in
memory. Each output directory must be new.

```sh
set -eu
umask 077
work=$(mktemp -d)
"$SNES_DRIVER" "$SNES_TAPE" "$work/first"
"$SNES_DRIVER" "$SNES_TAPE" "$work/repeat"
diff -qr "$work/first" "$work/repeat"
```

The driver counts the first `FrameRendered` return as frame 1. Player
one's pad is held through every poll up to and including that tick.
At each requested frame the driver captures the image delivered to the
renderer and reads memory immediately after the tick returns. These
frame numbers count emulator outputs. Align events separately before
comparing with Pendulum's fixed simulation steps.

Each checkpoint has a frame number and name in its filename. The
[checkpoint reader](../crates/pendulum-oracle/src/checkpoint.rs) accepts
the 131,072-byte `.wram` and 8,192-byte `.srm` files. The `.rgb` file is
the full, unscaled frame in row-major RGB24. Read its width and height
from `manifest.json`. The manifest also records the seed, core revision
and SHA-256 digests of the image payload, input, driver binary, lockfile
and each output. Compare runs with those inputs and builds pinned.

From the workspace, set `point` to the checkpoint path without an extension
and decode the two memory views locally. Slot 0 may be empty on a fresh boot.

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
