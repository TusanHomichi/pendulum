# Agent guide

**Pendulum** is an MIT-licensed, 100% Rust + Bevy clean-room engine
reimplementation targeting *Chrono Trigger* (US SNES v1.0, user-supplied ROM
required), built to be modded top to bottom. Key docs:

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — workspace boundaries, pack layering, rendering stages, and roadmap.
- [docs/MODDING.md](docs/MODDING.md) — pack format, validation, rules/scripts/WASM/presentation modding, and Tiled round-tripping.
- [docs/ORACLE.md](docs/ORACLE.md) — local reference captures, offscreen readback, and state/frame verification.

<!-- house:rules v1 begin. Copied from FieldmouseWorks/burrow house/rules.md, verbatim. Change it there, not here. -->
## House rules

Repo-specific sections add to these and win where they are more specific.

- Fix root causes, not symptoms: avoid shims, silent fallbacks, or untracked half-migrations, and delete replaced paths in the same change.
- Extend existing shared code and docs instead of duplicating them; link to a fact's single home rather than restating it.
- Prefer making mistakes impossible in code, types, tests, or checks over adding more prose rules.
- Report only checks you actually ran and their results; keep local and CI results separate. New checks should be proven to fail on the bug they target.
- Keep going on authorized work without re-asking for what was already asked.
- Never commit secrets, tokens, personal data, or anything listed under this file's `Private` section.
- Use `Closes #N` only when an issue is fully done; otherwise `Refs #N`.
- Keep code files modular (1,000 non-test lines backstop, enforced by CI's `house/file-size` check unless waived in `file-size-allow`).

### Commits

Use `area: plain sentence` (lowercase after the colon, no trailing period, no `feat:`/`fix:`). PR titles use the same format. Keep the machine's git identity so commits stay verified.
<!-- house:rules end -->

## Working here

- **Clean-room & MIT only.** Never commit ROM bytes, extracted game assets,
  copyrighted script dumps, disassembly files, GPL/emulator source, or
  third-party trademarks in project, crate, or binary names/branding.
  Nominative compatibility mentions in documentation are allowed alongside a
  non-affiliation disclaimer. All in-repo packs (`packs/sandbox`,
  `packs/template`) must be 100% original MIT content.
- **100% Rust workspace (7 crates).** Keep the importer (`pendulum-importer`),
  schema (`pendulum-schema`), core simulation (`pendulum-core`), audio
  (`pendulum-audio`), Bevy client (`pendulum-client`), and dev-only
  verification tools (`pendulum-oracle`, `pendulum-readback`) in Rust sharing
  `pendulum-schema` and the `reborn-kit` crates pinned in [Cargo.toml](Cargo.toml).
  Never ship `pendulum-oracle` or `pendulum-readback` in release bundles.
- **Keep `pendulum-core` Bevy-free.** All game rules, VFS pack loading,
  `kit-expr` rules, `kit-runtime`/`kit-script` mod execution, `kit-wasm`
  providers, `kit-ui` presentation composition, and 60Hz simulation stay pure
  Rust and deterministically testable (enforced in CI).
- **Keep schemas in sync.** Whenever `pendulum-schema` types change, regenerate
  `schemas/*.schema.json` with `cargo run -p pendulum-schema --bin gen-schemas`
  (a workspace test checks they stay fresh).
- **Protect local inputs.** Honor [.gitignore](.gitignore) and never run broad
  cleanup (`git clean -fdx`); ignored directories may hold local ROMs,
  extracted `packs/base`, saves, or private `oracle-local` captures. Keep any
  out-of-tree GPL `jgenesis` / `snes-checkpoint` driver outside this repository.

## Build and test

Native CI ([.github/workflows/ci.yml](.github/workflows/ci.yml)) runs on the
pinned toolchain in [rust-toolchain.toml](rust-toolchain.toml) (no Nix
required): formatting, clippy with `-D warnings`, unit/integration tests,
software Vulkan (Mesa Lavapipe) ignored display tests, Bevy-free
`pendulum-core` check, strict bundled-pack validation, `cargo deny` license and
source checks, offline `lychee` Markdown link checks, plus
[.github/workflows/house.yml](.github/workflows/house.yml) house rules:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --locked check licenses sources
```

To run the software Vulkan display and GPU soak tests locally on Linux (with
Mesa Lavapipe installed):

```sh
VK_DRIVER_FILES=$(find /usr/share/vulkan/icd.d /etc/vulkan/icd.d /run/opengl-driver/share/vulkan/icd.d -name 'lvp_icd*.json' 2>/dev/null | head -n 1)
VK_DRIVER_FILES="$VK_DRIVER_FILES" VK_ICD_FILENAMES="$VK_DRIVER_FILES" \
  cargo test --workspace --locked --tests -- --ignored --skip local_recording_matches_native_snapshots --test-threads=1
```

<!-- house:prs v1 begin. Copied from FieldmouseWorks/burrow house/prs.md, verbatim. Change it there, not here. -->
## Pull requests

- One task, one PR: finish the task and open one ready-for-review PR (never draft, no stacks). Rule or workflow changes land in their own PR first.
- Answer every review finding, push fixes or explain why not, resolve all threads, and merge once CI is green.
<!-- house:prs end -->

## Code Review Rules

<!-- house:review v1 begin. Copied from FieldmouseWorks/burrow house/review.md, verbatim. Change it there, not here. -->
For reviewers, the review bot included. Flag as P1:

- a change that makes a check pass without fixing the thing it checks
- tests or checks weakened, skipped or deleted to get green
- secrets, tokens or personal data in the diff or the logs it adds
- behavior changed beyond what the PR says it does
<!-- house:review end -->

Also flag as P1:

- any copyrighted ROM data, extracted game assets, disassembly dumps,
  copyleft/emulator source, or third-party trademark branding committed to the
  repository, or a [.gitignore](.gitignore) rule for a private/local input
  loosened (nominative compatibility mentions in docs with a non-affiliation
  disclaimer are allowed)
- `pendulum-core` taking a dependency on `bevy`
- `pendulum-oracle` or `pendulum-readback` added to shipped release artifacts

## Private

Never committed, never quoted in issues, PRs, or logs:

- User ROM files, extracted `packs/base` assets, `oracle-local` captures/tapes/manifests,
  local saves or `settings.json`, out-of-tree emulator sources, or credentials of any kind.
