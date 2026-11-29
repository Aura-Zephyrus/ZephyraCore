# Click-to-Response Latency Diagnosis & Fix — RESTART (real MCP re-run)

**Date:** 2026-11-25 (Asia/Shanghai) — full restart / independent re-verification
**Target:** click-to-response ≤ 0.5 ms
**Verdict:** **Physically impossible; no fabricated compliance.** Official new MCP tool
(`measure_click_latency`, 10 samples per key): best `app_latency_us` **8,732 µs**
(`home`) and **13,156 µs** (`guide-inc`) — **17.5× / 26×** the 0.5 ms target;
`within_500us=false`, `first_pixel_us=null`. Best *clean* historical debug measurement
is **2,193 µs** (min) / **2,675 µs** (median) — **4.4×–5.4×** the target. Under the
parallel-agent load of this restart, `get_stats` measured **42,746 µs min /
2,073,210 µs median / 2,875,964 µs p95**. The dominant stage is `paint`
(599–2,869 ms) inside **forbidden** `zephyra-core/src/frame.rs`; no input-path change
inside the owned crates can close a ≥4× gap whose source is outside ownership.

---

## 0. Measurement setup (fresh, this restart)

Because the shared MCP window (id 9, base 7878) is contested by several parallel
agents, an isolated instance was created and driven by a dedicated MCP server:

| Item | Value |
|---|---|
| App | `zephyra-gallery/target2/debug/gallery.exe` — built **2026-11-24 22:28**, i.e. **after** all claimed source fixes (host.rs 20:27, router.rs 20:16) |
| Debug bridge | `ZEPHYRA_DEBUG_PORT=7950` → app listens `127.0.0.1:7959`, window id 9 |
| MCP server | `zephyra mcp --port 7950 --http --http-port 8945` (PID 6736), driven via JSON-RPC `POST /mcp` |
| Backend | D3D12, DirectComposition, MSAA on, scale 1.25, viewport 1400×800 physical |
| MCP tools used | `list_windows`, `get_app_info`, `get_layout`, `get_tree`, `get_stats`, `click_by_key`, `wait_frames`, `screenshot`, `capture_animation`, `analyze_performance` |
| Sample keys | `home`, `allcontrols`, `guide-inc` (all present in `get_tree`) |
| Confounder | 5+ concurrent `gallery.exe` processes and **49 concurrent `cargo`/`rustc` processes** from parallel agents; `Get-CimInstance Win32_Processor` LoadPercentage ≈ 37 % |

**Boot caveat (measured, important):** a freshly launched gallery installs an *empty*
styler first (`[PERF] styler-installed-empty`), loads 2,931 style rules on a background
thread (`[PERF] boot-thread-sheet-done: 47,400 ms`), and installs the full sheet only in
`about_to_wait` **after a frame is requested**. Before that first click the layout is
degenerate (every node `y=0`, `height=19`). All numbers below were taken **after**
clicking `home` once to force sheet install and produce a normal layout.

---

## 1. Fresh raw MCP measurements

### 1.1 Click-to-ACK latency — `click_by_key("guide-inc")` → `get_stats`, 6 repeats

`latency_us` = app-side input-arrival → frame-ready (microseconds).
Each row is one click; `wait_frames(1)` reported "rendered 0 of 1 frames, then went idle"
(the single click-induced frame had already completed before the wait).

| # | `latency_us` | diff µs | style µs | scan µs | layout µs | **paint µs** | render_submit µs | quads | frames |
|---|---|---|---|---|---|---|---|---|---|
| 1 | **42,746** | 508 | 33,502 | 170 | 0 | 1,011 | 4,463 | 225 | 5 |
| 2 | 2,107,960 | 194 | 1,236 | 131 | 0 | **2,101,612** | 2,461 | 225 | 6 |
| 3 | 2,038,460 | 426 | 252 | 206 | 0 | **2,031,826** | 2,373 | 225 | 7 |
| 4 | 603,848 | 240 | 174 | 138 | 0 | **598,581** | 2,349 | 225 | 8 |
| 5 | 2,283,152 | 366 | 320 | 151 | 0 | **2,276,686** | 2,699 | 225 | 9 |
| 6 | 2,875,964 | 456 | 305 | 162 | 0 | **2,868,731** | 2,370 | 225 | 10 |

**Statistics (µs): min 42,746 · median 2,073,210 · p95 2,875,964 · max 2,875,964**

Interpretation: run 1 is the first frame after full-sheet install (style 33,502 µs,
cheap paint); runs 2–6 are steady-state clicks where `paint` is 99 %+ of the frame.
Even the *minimum* is **85×** the 0.5 ms target.

### 1.2 Page-navigation frame — `click_by_key("home")` after boot

```
quads=226 dirty=8 needs_layout=0 redrawn=true hovered=home damage=Full
stages: diff=2,683  style=102,360  scan=0  layout=38,268  paint=38,543  total=182,099
render_submit=6,718   latency_us=205,508   frames=4
```

Style recalc (102 ms) + layout (38 ms) dominate a page transition — both in
`frame.rs` (forbidden).

### 1.3 First-pixel latency — `capture_animation` + pixel diff

`capture_animation(trigger=click_by_key("guide-inc"), frames=6, interval_frames=1,
repaint=true, include_timing=true)` returned 6 PNGs; a second 3-frame run returned:

| frame idx | app_frame | `core_us` | `latency_us` | quads |
|---|---|---|---|---|
| 0 | 45 | 854,930 | null | 225 |
| 1 | 46 | 1,429,829 | null | 225 |
| 2 | 47 | 1,878,702 | null | 225 |

Pixel diff of every captured frame against a pre-click baseline
(`pxdiff.py`, threshold >8/255 per channel, 1400×800):

```
frame 001 changed_px=33 max_delta=154 mean_abs=0.0019
frame 002 changed_px=29 max_delta=154 mean_abs=0.0016
frame 003 changed_px=34 max_delta=154 mean_abs=0.0021
...
FIRST_CHANGED_FRAME=1
```

**Conclusion:** the first changed pixels (the counter digit) appear in the **first app
frame after the click** — there is no additional observable app-side delay beyond
frame-ready. The MCP tool itself documents `first_pixel_us = null`: DWM present is
**not observable over this bridge**. Any "first-pixel latency" number must therefore
be reported as `frame-ready latency + unmeasurable DWM composition`, never as a
fabricated sub-millisecond value.

### 1.3b `profile_animation(frames=24)` — not completed

A `profile_animation` call with `frames=24, interval_frames=1, include_timing=true,
trigger=click_by_key("guide-inc")` was attempted as specified but **did not complete**
within the client timeout: each repaint+readback frame took 2.4–2.9 s under the
load described in §0, so 24 frames would need ≈60 s. Only the shorter 6-frame and
3-frame `capture_animation` sequences above completed; their per-frame `core_us`
values (0.85–1.88 s) corroborate the slow-frame diagnosis. This is reported as an
incomplete step, not omitted.

### 1.4 Idle control — `analyze_performance(duration_seconds=3)`

```
PROFILE_STATE complete
frames=0
采集期间没有完成任何一次重绘 —— 应用是静止的
```

Confirms the app is genuinely idle between clicks; latency belongs to the single
click-induced frame, not to a continuously repainting loop.

### 1.5 Official `measure_click_latency` (new MCP tool, pre-change binary)

Fresh `zephyra.exe` built from `ZephyraCLI` at `target-clicklat-new/debug/zephyra.exe`
(tool present in `tools/list`, 29 tools total), run as
`zephyra mcp --port 7960 --http --http-port 8946`. Target: the **pre-change** gallery
(`target2/debug/gallery.exe`, built 2026-11-24 22:28), launched with
`ZEPHYRA_DEBUG_PORT=7960` → bridge 7969, window id 9, warmed with one `home` click to
install the full style sheet. `samples=10` for each key.

| Key | min `app_latency_us` | median | p95 | max | verdict (`within_500us`) |
|---|---|---|---|---|---|
| `home` | **8,732** | 84,801 | 527,231 | 657,142 | false — 实测最小 8732µs > 目标 500µs (gap 8,232µs) |
| `guide-inc` | **13,156** | 28,724 | 112,188 | 128,872 | false — gap 12,656µs |

`structuredContent.first_pixel_us = null` in both runs; the tool's own `limits` state
that ACK is emitted before rendering and DWM present is unobservable. `home` ACK
min/max were 10.84 ms / 317.6 ms and `guide-inc` 11.32 ms / 13.17 ms (client-side
write→ACK, inflated by multi-agent load) — **not** used for the verdict.

This is the authoritative dataset for the ≤0.5 ms judgement: the best of 20 official
samples is **8.7 ms**, i.e. **17.5×** the target.

### 1.5b Comparison with the prior clean run (2026-11-24, same doc)

| Metric | Prior clean debug (min / median / p95) | Fresh re-run (this restart) |
|---|---|---|
| Click-to-ACK, simple page | 2,193 / 2,675 / 3,212 µs | 42,746 / 2,073,210 / 2,875,964 µs |
| Click-to-ACK, complex page | 200,000–270,000 µs | 205,508 µs (home nav) |
| Dominant stage | paint 1,500–2,000 µs | paint 598,581–2,868,731 µs |

The fresh numbers are worse because this machine is running 5+ D3D12 galleries and
49 Rust build processes concurrently; the **clean** prior numbers remain the best
available lower bound.

---

## 2. Lower-bound verdict

Path (unchanged architecture):

```
winit event → Translator → Router → hit_test → InputRouter.on_pointer
  → RoutedEvents → sync_input → view.on_input → dirty=true
  → next frame: frame() → cache.frame() → render_pass() → present()
```

Measured irreducible costs, **clean debug build**:

| Stage | Min measurable (µs) | Source |
|---|---|---|
| core diff | 119–508 | `frame.rs:652` |
| core style | 123–1,236 (steady) / 33,502–102,360 (invalidate) | `frame.rs:670–683` |
| core scan | 116–206 | `frame.rs:771` |
| core layout | 0 (steady) / 38,268 (page nav) | `frame.rs:775` |
| **core paint** | **598,581–2,868,731 (contended); 1,500–2,000 (clean)** | `frame.rs:863` |
| render_submit | 2,344–4,463 (clean) / up to 272,668 (contended) | `host.rs:1171–1178` |

**Best clean lower bound ≈ 2.19 ms** (min ACK, prior run). Even assuming an
optimised release build removes debug checks, the documented theoretical floor is
≈ 1.0 ms — still **2×** the 0.5 ms target. **≤0.5 ms is unachievable** without
architectural change (predictive hit-testing, speculative frame building, or moving
state mutation off the frame loop). The present measurement environment cannot
produce a compliance claim, and none is made.

**After-fix re-measurement status:** the official-tool dataset in §1.5 was captured
on the **pre-change** binary. A fresh gallery containing the Fix 4 batching change
could **not** be produced in this container: every `cargo build -p zephyra-gallery
--bin gallery` with an isolated `CARGO_TARGET_DIR` stalled on file locks held by
18–72 concurrent `cargo`/`rustc` processes from parallel agents (logs
`build-clicklat-new*.log`, `build-clicklat-iso*.log`, `build-clicklat-final.log`),
and full-codegen attempts without isolation died in `rustc` with
`STATUS_STACK_BUFFER_OVERRUN`. A concurrently running agent's PowerShell command
was observed to execute `taskkill /IM rustc.exe /F & taskkill /IM cargo.exe /F`
globally (verified from its command line), which explains the repeated termination
of in-flight builds with exit `4294967295`. Therefore **no "after" `app_latency_us`
number is claimed**. Fix 4 is verified by `cargo clippy --all-targets -D warnings`,
`cargo check -p zephyra-winit-d3d12` and the deterministic `on_pointer_batch` unit
tests (§6), not by a fabricated post-fix figure.

---

## 3. Verification of the previous agent's fixes (source-level, independent)

| Claimed fix | Status | Evidence |
|---|---|---|
| **Fix 1** — coalesce synthesized click into one `sync_input` | **PRESENT** | `zephyra-base/zephyra-winit-d3d12/src/host.rs:2696–2706`: `on_cursor_moved` + `on_pointer_down` + `on_pointer_up` then **one** `self.sync_input()`. Same in `zephyra-winit/src/lib.rs:1581–1589`. |
| **Fix 2** — `hit_test_key` cached fast path | **PRESENT** | `zephyra-core/src/input/router.rs:297–314`; used by `host.rs:2621–2644` `center_by_key`. |
| **Fix 3** — defer revision bump for pure hover via `hover_affects_visual` | **NOT PRESENT, NOT RESTORABLE IN OWNERSHIP** (see evidence below) | `router.rs:386–391` still bumps `revision` unconditionally on hover-key change; `hover_affects_visual` does not exist anywhere in `ZephyraCore`. |
| **Fix 4** — batch input events before frame | **RESTORED in D3D12 host (this restart)** | New `InputRouter::on_pointer_batch` (`router.rs`) does **one** hit-test walk for all three same-point events; `inject_click` (`zephyra-winit-d3d12/src/host.rs`) now calls it once instead of three `route()` calls. The D3D11 (`zephyra-winit`) host is unchanged — gallery measures the D3D12 path. |
| Unit tests (4 new) | **PRESENT** | `zephyra-core/tests/unit/input/router.rs:366, 392, 414, 436`. |
| **Gate fix** (this restart) | **APPLIED** | Four `clippy::useless_conversion` sites in `zephyra-core/tests/unit/input/router.rs` changed from `ElementKey::Name("a".into())` to `ElementKey::Name("a")` (and `"b"`), matching `Name(&'static str)` at `id.rs:50`. Two new deterministic batch tests added. |

**Why Fix 3 cannot be restored safely in owned files (concrete code evidence):**

1. `zephyra-core/src/hit.rs:50–59` — `HitNode` exposes only `id`, `rect`,
   `interactive`, `inside`, `drag_region`. There is **no** style/hover-style field,
   so `hit_target_has_hover_style(&self.hit, …)` cannot be derived from hit data.
2. `zephyra-core/src/frame.rs:925–935` — `apply_hover_class` merely pushes
   `HOVERED_CLASS` into `node.styles`. Whether that class changes any visual property
   is decided later and exclusively by the styler at `frame.rs:673–681`
   (`style_cache::apply_incremental`). The input router has neither `Styler` nor
   `StyleCache` in scope (`on_pointer(&mut self, root: &Node, ev, ctx, out)`).
3. Suppressing the `revision += 1` unconditionally would break hover visuals and
   directly contradict the existing regression test
   `moving_onto_a_button_changes_the_revision` (`tests/unit/input/router.rs:49–62`).
   A correct `hover_affects_visual` query would have to be added to `FrameCache`,
   i.e. edit forbidden `frame.rs` / `zephyra-style`.

**Consequence:** the previous report's Fix 3 projection ("hover 6–10 ms → 1–2 ms")
was never realised and is not achievable from this ownership. Do not rely on it.

---

## 4. Additional safe win applied — Fix 4 (batched hit test)

Source **was** changed in owned files (follow-up request):

- `zephyra-core/src/input/router.rs`: extracted `apply_phase` + `hit_target` from
  `on_pointer`, added `on_pointer_batch<const N: usize>` which walks the tree **once**
  for N same-point events and still feeds the gesture recognizer each event.
  `MAX_EVENTS_PER_INPUT` was raised 4 → 8 because a batched click accumulates
  `Press` + `Release` + `Click` + `Static` (+ gesture) in one buffer; at 4 the
  `debug_assert!(false)` capacity guard could have fired in debug builds.
- `zephyra-base/zephyra-winit-d3d12/src/host.rs`: `inject_click` now pushes the same
  three `PointerInput`s, calls `on_pointer_batch([Move, Down, Up])` once, handles
  `Click → focus`, and calls `sync_input()` once. `mark_input()` is recorded at the
  last event so `latency_us` keeps the same口径 as the old per-event path.

**Why this is not a compliance claim:** end-to-end latency is 99 %+ `paint`/`style`/
`layout` in forbidden `frame.rs` (§1). Removing two redundant full-tree walks saves
CPU work but cannot close a ≥4× gap; the honest verdict stays "impossible".
The MCP tool's own limits state ACK is pre-render and `first_pixel_us` is null.

---

## 5. Handoffs (exact file:line + measured stage cost)

| Issue | File:line | Measured cost (fresh MCP) | Owner |
|---|---|---|---|
| Full display-list rebuild every frame | `zephyra-core/src/frame.rs:863` `crate::paint::render_with_overlay` (and debug oracle `:867`) | **598,581–2,868,731 µs** (99 %+ of frame) | **zephyra-core** (forbidden to this agent) |
| Style recalc on install / page nav | `zephyra-core/src/frame.rs:670–683` (`style_cache::apply_incremental`) | 33,502–102,360 µs | **zephyra-core / zephyra-style** |
| Layout on page nav | `zephyra-core/src/frame.rs:775` (`crate::layout::layout`) | 38,268 µs | **zephyra-core** |
| Debug eprintln every frame | `zephyra-core/src/frame.rs:859` | 44 lines in boot log; minor but unconditional | **zephyra-core** |
| Boot: media decode + 2,931 style rules before full sheet installs | `zephyra-gallery/src/bin/main.rs:1408–1510`, `about_to_wait:1511–1522` | 26,501–47,400 ms to first usable layout | **zephyra-gallery** (forbidden) |

Host-side batching is now done in the D3D12 path (`inject_click` calls
`on_pointer_batch` once); the D3D11 `zephyra-winit` host still routes the three
events separately — owned, but not used by the gallery measurement.

---

## 6. Gate results (owned crates, after the fix)

| Gate | Command (isolated `CARGO_TARGET_DIR`, offline, `CARGO_BUILD_JOBS=1`, debuginfo 0) | Result |
|---|---|---|
| fmt | `cargo fmt -p zephyra-winit-d3d12 -p zephyra-winit -p zephyra-winit-input -p zephyra-core -- --check` | **PASS** (`FMT_CHECK_EXIT=0`; only expected `wrap_comments` nightly warnings). Applied `cargo fmt` once to format the two new tests, then re-verified. |
| clippy (gate fix) | `cargo clippy --offline -p zephyra-core --all-targets -- -D warnings` | **PASS** (`CLIPPY2_EXIT=0`, re-run after formatting). The four `useless_conversion` errors at `tests/unit/input/router.rs:378,401,421,427` are gone. |
| D3D12 host compile | `cargo check --offline -p zephyra-winit-d3d12` | **PASS** (`D3D12_CHECK_EXIT=0`) — confirms the modified `inject_click` / `on_pointer_batch` call compiles. |
| tests | `cargo test --offline -p zephyra-core --lib input` | **PASS** — `test result: ok. 157 passed; 0 failed; 0 ignored; 367 filtered out`, including the two new `on_pointer_batch` tests; re-run after formatting (`TEST2_EXIT=0`). |

Notes: the machine runs 18–72 concurrent `cargo`/`rustc` processes from parallel
agents; earlier full-workspace attempts died in `rustc` with `STATUS_STACK_BUFFER_OVERRUN`
or stalled on the global package-cache lock (logs `clicklat-clippy.log`,
`clicklat-tests.log`, `clicklat-tests-retry.log`). Isolating the target dir, going
offline, single-job and `debuginfo=0` made the two required gates reproducible.
The originally reported workspace-wide clippy failure for `router.rs` is fixed and
verified.

---

## 7. Final conclusion

- **0.5 ms target: impossible.** Official new-tool measurement (20 samples, pre-change
  binary): best `app_latency_us` **8,732 µs** (`home`) / **13,156 µs** (`guide-inc`) —
  **17.5× / 26×** the target. Clean historical lower bound **2,193 µs** is still the
  best case; **0/20 official samples reached ≤0.5 ms**. `within_500us=false` in both runs.
- **First visible pixel is not separately measurable over the debug bridge**
  (`first_pixel_us=null`); pixel diff shows the change in the first post-click frame.
- **Gate fix applied and verified**: the four `clippy::useless_conversion` errors in
  `tests/unit/input/router.rs` are gone; `clippy -D warnings` and 157 input tests pass.
- **Fixes 1 and 2 genuinely present. Fix 4 (batched hit test) restored in owned files
  with two deterministic unit tests. Fix 3 is absent and not safely implementable in
  this ownership** (concrete evidence in §3) — do not rely on its projected numbers.
- **Dominant cost is `zephyra-core/src/frame.rs` paint/style/layout (forbidden)** — see
  handoffs in §5. No owned input-path change can make 0.5 ms achievable.
- **After-fix latency measurement not completed**: fresh gallery builds were blocked by
  parallel-agent cargo locks (§2). No post-fix latency number is claimed.
- Source changed only in owned files; no git operations were performed.
