# Agent guide

**Pendulum** is an MIT-licensed, 100% Rust + Bevy clean-room engine
reimplementation targeting *Chrono Trigger* (US SNES v1.0, user-supplied ROM
required), built to be modded top to bottom. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
is the design spec and milestone map.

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
  copyrighted script dumps, disassembly files, or third-party trademarks in
  project, crate, or binary names/branding. Nominative compatibility mentions in
  documentation are allowed alongside a non-affiliation disclaimer. All in-repo
  packs (`packs/sandbox`) must be 100% original MIT content.
- **100% Rust workspace.** Do not add Python extraction pipelines; keep the
  importer, schema, core simulation, audio, and Bevy client in Rust sharing
  `pendulum-schema`.
- **Keep `pendulum-core` Bevy-free.** All game rules, VFS pack loading,
  scripting, and 60Hz simulation stay pure Rust and deterministically testable.
- **Keep schemas in sync.** Whenever `pendulum-schema` types change, regenerate
  `schemas/*.schema.json` with `cargo run -p pendulum-schema --bin gen-schemas`
  (a workspace test checks they stay fresh).

## Build and test

`nix flake check` is the gate locally and in CI: `rustfmt`, `clippy` on all
targets with `-D warnings`, workspace tests on the toolchain in
`rust-toolchain.toml`, secrets scan, and offline `lychee` link check.
Inside `nix develop`:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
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

- any copyrighted ROM data, extracted game assets, disassembly dumps, or
  third-party trademark branding committed to the repository (nominative
  compatibility mentions in docs with a non-affiliation disclaimer are allowed)
- `pendulum-core` taking a dependency on `bevy`

## Private

Never committed, never quoted in issues, PRs, or logs:

- User ROM files, extracted `base` packs, or credentials of any kind.
