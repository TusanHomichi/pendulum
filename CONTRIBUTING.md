# Contributing to Pendulum

> **Disclaimer & asset policy:** Pendulum is an independent clean-room project and is **not affiliated with or endorsed by Square Enix**. No copyrighted ROM data, extracted assets, scripts, audio, or artwork are distributed in this repository.

Thanks for helping build Pendulum. Pendulum is an MIT-licensed, 100% Rust + Bevy clean-room engine reimplementation targeting *Chrono Trigger* (US SNES v1.0, user-supplied ROM required) with first-class layered modding powered by `reborn-kit`.

For architectural boundaries, see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). For modding specs, see [docs/MODDING.md](docs/MODDING.md). For coding-agent rules, see [AGENTS.md](AGENTS.md).

## Non-Negotiable Clean-Room Rules

- **MIT & permissive dependencies only:** Never add copyleft (`GPL`/`LGPL`/`AGPL`) crates or emulator source to this repository or workspace (`cargo deny --locked check licenses sources` enforces this in CI).
- **Never commit copyrighted or private inputs:** Never commit ROM bytes (`*.sfc`/`*.smc`), extracted `packs/base/` assets, copyrighted script/disassembly dumps, `oracle-local/` captures/tapes/manifests, local `saves/`, or `settings.json`, and never quote ROM paths or extracted bytes in issues, PRs, or logs.
- **Original bundled content only:** Everything under `packs/sandbox/` and `packs/template/` must be 100% original MIT content.
- **Keep `pendulum-core` Bevy-free:** All game rules, pack loading, `kit-expr` rules, `kit-runtime`/`kit-script` hooks & coroutines, `kit-wasm` providers, `kit-ui` presentation composition, and 60Hz simulation stay pure Rust (enforced in CI across `--target all --all-features`).
- **Keep dev-only verification tools unshipped:** `pendulum-oracle` and `pendulum-readback` must never be depended on by shipped crates or staged into release bundles.

## Workspace Layout

| Crate | Purpose | Shipped? |
| --- | --- | --- |
| `pendulum-schema` | Serde + JSON Schema types and `reborn-kit` `PackSpec`/`ContentSpec` | Yes |
| `pendulum-core` | Pure-Rust, Bevy-free 60Hz simulation, VFS, `.script` VM, `kit-expr`/`kit-runtime`/`kit-script`/`kit-state`/`kit-wasm`/`kit-ui` | Yes |
| `pendulum-importer` | US SNES v1.0 HiROM verifier, LZSS decompressor, and `base` pack extractor (`pendulum-import`) | Yes |
| `pendulum-audio` | Pure-Rust `s-apu` SPC700/S-DSP + `kit-audio` external audio mixer | Yes |
| `pendulum-client` | Bevy 0.20 renderer, shaders, UI overlays, hot-reload watcher, and CLI (`pendulum`) | Yes |
| `pendulum-oracle` | Synthetic 65C816 model checks, campaign runner, and local cartridge recording verifier | Dev-only |
| `pendulum-readback` | Headless software-Vulkan Bevy display capture driver | Dev-only |

## What Works With vs. Without a ROM

- **Without a ROM:** You can run the entire hosted CI suite locally—formatting, Clippy, all unit/integration tests, synthetic 65C816 model checks (`pendulum-oracle self-test`), software Vulkan Lavapipe display/GPU soak tests, strict `packs/sandbox` and `packs/template` validation, schema freshness checks, and `cargo deny`. You can also boot and play `packs/sandbox` and `packs/template` interactively.
- **With your own US SNES v1.0 ROM:** Import into gitignored `packs/base` via `pendulum-import import <rom> --out packs/base` to test retail campaign playback, run `pendulum-import audit-events <rom>`, run `pendulum-oracle verify-all --strict packs/base`, or cross-check against out-of-tree `jgenesis` reference captures ([docs/ORACLE.md](docs/ORACLE.md)).

## Setup & Local Checks

Install [rustup](https://rustup.rs/) (reads [rust-toolchain.toml](rust-toolchain.toml) automatically) and `cargo-deny`. On Linux, install the native audio, input, Wayland, Vulkan, and Mesa Lavapipe packages listed in [.github/workflows/ci.yml](.github/workflows/ci.yml).

Before opening a pull request, run the checks that apply to your change:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check licenses sources
```

If you changed `pendulum-schema` types, regenerate the committed schemas:

```sh
cargo run -p pendulum-schema --bin gen-schemas
```

To run the bundled MIT pack validations (matching CI):

```sh
cargo build --locked -p pendulum-client --bin pendulum
./target/debug/pendulum validate packs/sandbox --strict
./target/debug/pendulum validate packs/template --strict
./target/debug/pendulum mods validate --pack packs/sandbox
./target/debug/pendulum mods validate --pack packs/template
```

## Software Vulkan

Linux display and GPU soak tests use Mesa Lavapipe. The dynamic linker must
be able to load `libvulkan.so.1`. If it is installed outside the system search
path, add its directory to `LD_LIBRARY_PATH` for the test process. To select a
specific driver, set `VK_DRIVER_FILES` to its absolute `lvp_icd*.json` path.
Run this setup in the same shell as the tests or the readback tools.

```sh
lvp=
for candidate in "${VK_DRIVER_FILES:-}" "${VK_ICD_FILENAMES:-}" \
    /etc/vulkan/icd.d/lvp_icd*.json /usr/local/share/vulkan/icd.d/lvp_icd*.json \
    /usr/share/vulkan/icd.d/lvp_icd*.json; do
  case "$candidate" in
    */lvp_icd*.json)
      if [ -f "$candidate" ] && [ -r "$candidate" ]; then
        lvp=$candidate
        break
      fi
      ;;
  esac
done
export VK_DRIVER_FILES="${lvp:?Set VK_DRIVER_FILES to the Mesa Lavapipe lvp_icd manifest}" \
  VK_ICD_FILENAMES="$lvp"
```

Run the ignored display and soak tests with a temporary cache.

```sh
(
  set -eu
  : "${VK_DRIVER_FILES:?Select Lavapipe first}"
  XDG_RUNTIME_DIR=$(mktemp -d)
  trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
  export XDG_RUNTIME_DIR
  export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache"
  unset DISPLAY WAYLAND_DISPLAY WGPU_ADAPTER_NAME WGPU_ADAPTER_NAME_SECONDARY
  cargo test --workspace --locked --tests -- --ignored --skip local_recording_matches_native_snapshots --test-threads=1
)
```

## Pull Request & Commit Conventions

CI's [.github/workflows/house.yml](.github/workflows/house.yml) checks PR metadata and code-hygiene rules automatically:

- **One task, one ready-for-review PR** (no draft PRs or stacks; workflow/rule changes land in their own PR first).
- **Commit subjects & PR titles:** `area: plain lowercase sentence` — lowercase after the colon, no trailing period, and no `feat:`/`fix:` prefix (for example, `docs: document reborn-kit modding stack`, `battle: clamp elemental absorb heal`).
- **Keep code files modular:** non-test code stays under 1,000 lines per file (`house/file-size`).
- **PR body:** Fill out [.github/pull_request_template.md](.github/pull_request_template.md), listing the exact local checks you ran and keeping local results separate from CI. Use `Closes #N` only when an issue is completely resolved; otherwise use `Refs #N`.
- **Using an AI coding agent?** Point it at [AGENTS.md](AGENTS.md) before starting work.
