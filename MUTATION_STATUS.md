# Mutation testing status

## Status: FULL SUITE DEFERRED (environment resource exhaustion)

Full mutation testing across all 24 workspace crates is **deferred**. The shared
build machine repeatedly hit file-lock deadlocks, out-of-memory rustc failures,
`rustc-LLVM ERROR: no space on device`, and test/build timeouts while several
agents ran cargo simultaneously. Continuing the per-crate loop produced no new
usable signal and saturated disk I/O for other agents, so it was stopped by an
explicit resource-emergency throttle.

No scores in this file are estimated or fabricated. The numbers below are the
only campaigns that actually completed with a terminal `end_time` in
`mutants.out/<crate>/mutants.out/outcomes.json` at the time of the throttle.

## Repo infrastructure (intact, do not delete or weaken)

- Master config: `.cargo/mutants.toml` (zephyra-core; `copy_target = true`).
- Per-crate configs: `.cargo/mutants/<crate>.toml` (23 files).
- CI matrix: `.github/workflows/ci.yml` lines 40–114 (24 crates, 4 jobs each).
- Process / verdict rules: `zephyra-core/MUTATION_TESTING.md`.

These configs and the CI workflow were not modified or removed. The only
config change made was adding two **precisely justified** `exclude_re` entries
to `.cargo/mutants/zephyra-style.toml` for mutants proven equivalent by
analysis (documented inline in that file).

## Completed campaigns (factually measured)

| crate | mutants generated | caught | survived | unviable | score (viable) |
|---|---:|---:|---:|---:|---:|
| zephyra-app-config | 29 | 29 | 0 | 0 | 100% |
| zephyra-style | 63 | 57 | 0 | 6 | 100% |
| zephyra-ext | 85 | 44 | 3 | 38 | 93.6% |

`zephyra-ext` survivors (3) are platform/build gated and unkillable here:
- `debug.rs:59` is inside `#[cfg(not(debug_assertions))]` — not compiled in test builds.
- `hook_registry.rs:81` and `:148` are `#[cfg(target_os = "linux")]` Vulkan wrappers — not compiled on Windows.

All other crates (including zephyra-core, zephyra-fx, zstyle-compile,
zephyra-render-ext, zephyra-window, and the platform/device crates) were **not**
campaign-completed before the throttle. Their previous output directories may
contain partial outcomes; do not treat those as results.

## Tooling caveats learned (important for the next run)

1. Do **not** run `cargo mutants -j 2` against a shared `CARGO_TARGET_DIR`:
   two mutants compile to the same test-binary filename and overwrite each
   other, producing false survivors. Use `-j 1`.
2. Do **not** use `--in-place` with a warm shared target dir: after the tool
   restores the source, cargo can consider the crate Fresh and re-run a stale
   mutated binary. Verified manually: a mutant reported as surviving was
   killed once the crate's target artifacts were purged.
3. A stable run needs an isolated target dir plus:
   `CARGO_BUILD_JOBS=1`, `CARGO_INCREMENTAL=0`, `TEMP/TMP=E:\tmp`,
   and a test timeout floor of 600 s (machine contention otherwise reports
   false Timeouts).

## Exact command to run later

From `E:\zephyra-workspace\ZephyraCore`, for each crate in the CI matrix:

```powershell
$env:TEMP='E:\tmp'; $env:TMP='E:\tmp'
$env:CARGO_TARGET_DIR='E:\tmp\zc-core-mut-target'
$env:CARGO_BUILD_JOBS='1'; $env:CARGO_INCREMENTAL='0'
# core uses the master config; every other crate uses its per-crate config
cargo mutants -p <crate> --config .cargo/mutants/<crate>.toml `
  -j 1 --minimum-test-timeout 600 --build-timeout 600
```

For CI (Linux, clean runner) the repo's own command is authoritative:

```bash
cargo mutants -p <crate> --config .cargo/mutants/<crate>.toml --jobs 4
```
