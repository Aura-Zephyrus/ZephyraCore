# ZSTYLE CSS-COVERAGE DESIGN — authoritative inventory + porting spec

**Status:** design / read-only analysis. One document, no source changes.
**Purpose:** drive multiple implementation agents that will port "all CSS-capable effects" into zstyle — **expressed in zstyle's own declarative conventions, not by copying CSS syntax verbatim**.
**Audience:** implementation agents, the integrator, and reviewers.

---

## 0. How to read this document

1. **§1** is the architecture map: which file owns what, and the exact conventions a new zstyle spelling must follow.
2. **§2** is the exhaustive **INVENTORY** (21 effect families) — what CSS has, whether zstyle already has it, and its zstyle spelling.
3. **§3** is the **GAP LIST** (66 concrete gaps, `G01`–`G66`) with subsystem classification `(a)–(e)` and a renderer-dependency flag.
4. **§4** is the **MAPPING SPEC**: the proposed zstyle-native spelling for every gap.
5. **§5** is **PRIORITIZATION** and the **6 disjoint work packages** with exact file ownership.
6. **§6** is the **parallelization plan**: how to split the `value.rs` hotspot, what the integrator does, merge order, and gates.

### Legend (used everywhere)

| Marker | Meaning |
|---|---|
| ✅ | Already supported end-to-end in zstyle. |
| ◐ | Partially supported: some members covered, some missing. |
| ❌ | No equivalent at all — a gap. |
| 🧭 | Deliberately modeled differently; port means "design a zstyle analogue", not "copy CSS". |
| 🟢 COMPILER | Gap closes entirely in `zstyle-compile` (parser/mapper/grammar). No core/renderer work. |
| 🟡 CORE | Gap closes in `zephyra-core` property/layout/style resolution; renderer already has the primitive. |
| 🔴 RENDERER | Needs shader / raster / GPU command / tree work in `zephyra-vector` or a backend. **Compiler can land syntax + data, but pixels need renderer work.** |

Subsystem codes requested by the task:

- **(a)** new `PropertyKey` (+ core value type) — `zephyra-core/src/props.rs`, `property.rs`.
- **(b)** new name mapping — `zstyle-compile/src/props_map.rs`.
- **(c)** new value parser — `zstyle-compile/src/value.rs` (in practice: a new `value_ext_*.rs` module, §6.1).
- **(d)** new style resolution / rendering — `zephyra-core/src/style.rs`, `paint.rs`, `visual.rs`, `layout.rs`.
- **(e)** new compiler grammar — `zstyle-compile/src/parse.rs`, `check.rs`, `fmt.rs` (and IR `zephyra-style/src/ir.rs`, `apply.rs`).

---

## 1. Architecture snapshot — the five layers and the conventions

### 1.1 Source files read (authoritative)

| File | Role | Key facts |
|---|---|---|
| `zephyra-core/src/property.rs` | `PropertyKey` identity/flags + `PropertyValue` enum | Identity is **address** (`ptr::eq`), never name. Flags fixed at construction: `new` (repaint), `inheritable`, `layout`, `inheritable_layout`. `PropertyValue` variants: `Float/Int/Bool/Str/StaticStr/Color/Direction/CrossAlign/MainAlign/AlignContent/AlignSelf/FlexWrap/FlexDirection/Layer/Position/Overflow/Anchor/Filter/BlendMode/Material/MaterialParams/Decorations/UvRect/CornerShape/Rect/Resource/Custom`. |
| `zephyra-core/src/props.rs` | PropertyKey registry | **94** `pub static` keys. |
| `zstyle-compile/src/props_map.rs` | CSS-name → key | **84** entries → **81 distinct keys** + **3 aliases** (`gap`→SPACING, `align-items`→CROSS_ALIGN, `justify-content`→MAIN_ALIGN). Single entry point; unknown name is a hard error with "nearest" hints. |
| `zstyle-compile/src/value.rs` | Value parser | 1477 lines. Dispatch by `std::ptr::eq(key, &props::X)` **before** `input.next()` for function/list values. Owns: generic scalars/colors/tokens; `filter` chain; `material-params`; `clip-rect`; `decoration`; `corner-shape`; 12 advanced-text keys; key-scoped `enum_value`. |
| `zstyle-compile/src/parse.rs` | Grammar | Implements cssparser `QualifiedRuleParser`/`DeclarationParser`/`AtRuleParser`. Selector = `Tag` + `.class` list only. **Explicitly rejects** descendant combinators, `:pseudo`, `::pseudo`, `@media`/`@layer`/`@keyframes`, `!important`, comma grouping — with load-time errors. |
| `zstyle-compile/src/check.rs` | Diagnostics | Error-level parse diagnostics + warning-level duplicate-declaration detection (key identity by address). |
| `zstyle-compile/src/fmt.rs` | Formatter | Whitespace-only; values are copied verbatim; 4-space indent; `{` at line end; LF. |
| `zephyra-style/src/ir.rs` | IR | `Selector { tag: Option<NodeTag>, names: Vec<&'static str> }`; `matches(tag, names)`; specificity = class count; rules pre-sorted by `(specificity, order)`. **No state field.** |
| `zephyra-style/src/apply.rs`, `anim.rs` | Apply + motion | `apply` matches by `(tag, names)` only, with a `MatchCache`. `anim.rs` computes official easing tiers and **quantizes progress into class names** `.enter-1`…`.enter-8` (this is zstyle's animation model — see G53/G54). |
| `zephyra-core/src/style.rs`, `paint.rs`, `visual.rs`, `layout.rs` | Resolution/render | `Node` getters read keys; `paint::render_rec` builds `DisplayList` with `opacity`, `filter`, `blend_mode`, `translate`, `scale`, `scroll`, `clip`. `Command` set (from `zephyra-vector`): `Quad`, `Path`, `Image`, `Text`, `PushClip(Rect)`, `PopClip`, `Custom`. |
| `zephyra-vector` (upstream git dep, rev `1f78de8`) | Effect contracts | `Filter` = `Blur`, `DropShadow`, `PixelOffset`, `Refraction`, `Lens`, `BackdropBlur` (**only 6**). `BlendMode` = **29** Skia modes (core + paint already consume it). `Material` = `Solid/Frosted/Glass/GlassRefract`. No color-matrix, no gradient shader, no generic transform matrix on `Quad`. |

Reference repositories consulted **read-only** for the "what a 2D/CSS-like system supports" checklist:
- `E:\example\chromium\third_party\blink\renderer\core\css\css_properties.json5` — **945 declarations, 830 unique CSS property names** (authoritative effect-property list).
- `E:\example\skia\include\core` — `SkImageFilter.h`, `SkShader.h`, `SkColorFilter.h`, `SkMaskFilter.h`, `SkPathEffect.h`, `SkBlender.h`, `SkBlendMode.h` (confirms color matrix/filter, morphology, turbulence, lighting, displacement, path effects, gradient shader families).
- `E:\example\AndroidLiquidGlass\backdrop` — `Blur.kt`, `Lens.kt`, `Highlight.kt`, `InnerShadow.kt`, `Shadow.kt`, `Outline.kt`, `ColorFilter.kt` (maps to zstyle `material`/`decoration`, and to core `Filter::Lens`).
- `E:\example\liquid-glass\backgrounds`, `E:\example\microsoft-ui-xaml`, `E:\example\WinUI-Gallery` — declarative brush/resource/state concepts (gradient brushes, `VisualState`-style state styling) informing the syntax designs below.

### 1.2 Coverage numbers (computed, not estimated)

- Chromium CSS properties: **830 unique** (945 raw names).
- zstyle mapped stylesheet names: **84** → **81 distinct PropertyKeys**.
- `PropertyKey`s in `props.rs`: **94**. Unmapped: **13**:
  - **2 genuine compiler gaps**: `FONT_FAMILY`, `FONT_WEIGHT` (keys exist; no map row, no parser).
  - **4 state/behavior keys** relevant to pseudo-state styling: `FOCUSED`, `FOCUSABLE`, `ACTIVATABLE`, `WINDOW_DRAG` (the `FOCUSED` doc explicitly wants `.zstyle` focus-ring styling — the selector side is missing).
  - **7 intentionally runtime/internal**: `CURSOR`, `SELECTION_BEGIN`, `SELECTION_END`, `SCROLL_CONTENT_WIDTH`, `SCROLL_CONTENT_HEIGHT`, `RENDER_SOURCE`, `PATH_DATA` (host/Custom values; **not** gaps — out of scope by design).
- **21 effect families inventoried**: 4 fully covered, 11 partial, 6 absent/differently-modeled.
- **66 concrete gaps** (`G01`–`G66`): **17 🟢 compiler-only**, **6 🟡 core-only**, **43 🔴 renderer-dependent** (of which several are "syntax lands now, pixels later").

### 1.3 zstyle naming/syntax conventions — MANDATORY for every proposal below

These are extracted from the existing code, not invented for this doc:

1. **Property names: kebab-case, lowercase.** `corner-radius`, `text-line-height`, `material-params`. Never `cornerRadius`, `CORNER_RADIUS`, `corner_radius`.
2. **Aliases share one key.** Two names may map to the same `PropertyKey` (proven by `gap`/`spacing`); never clone a key for a synonym.
3. **Enum keywords: lowercase kebab-case**, key-scoped (`enum_value` is per-key on purpose — the same word must not silently become legal in another property). Examples: `position: flow|parent|root`, `anchor: center|top-left|...`, `overflow: visible|hidden|scroll|auto`, `main-align: space-between`.
4. **Theme tokens: `@` + lowercase snake_case role** (`@accent_fill`, `@control_border_strong`, `@focus_ring`). Token names keep underscores; property names do not. Stored as `PropertyValue::Resource`.
5. **Lengths: bare number or `<number>px`**, both → DIP; unit is parsed and discarded. (New angle values must be explicit: `<number>deg` → radians at parse time; do not reuse the dimensionless path.)
6. **Colors: `#rgb` / `#rrggbb` / `#rrggbbaa` / `transparent` / `@token`.** Named colors are deliberately unsupported (148-name table conflicts with the token system).
7. **Function syntax is reserved for the `filter:` chain** (`blur(4px)`, `drop-shadow(0 4 6 #000000a0)`, `refraction(16px, 0.3)`, `superellipse(2)` for `corner-shape`). Elsewhere prefer **positional space/comma lists** (`clip-rect: x y w h`, `material-params: 24 20 0.3 1.5`, `text-shadow: dx dy blur color`).
8. **`none` clears a list.** Filter chain treats `none` as "clear collected so far" (lenient by design).
9. **Selectors:** `Type.class.class { prop: value; }`; `Type ∈ {box,text,image,control}`; class names are `.lower-or-unicode`; comments `/* … */`; specificity = number of classes; later rule wins ties.
10. **Fail loudly.** Unknown property, unknown keyword, or malformed value = one precise error with nearest candidates. There must be **no silent no-op** for any new spelling.
11. **`affects_layout` is chosen at key definition.** Effects must be `PropertyKey::new` (repaint only) unless they truly change layout boxes; getting this wrong is a silent layout bug.
12. **Motion model is class-quantized, not keyframes** (§1.1 `anim.rs`). Port CSS animation concepts into that model, not into an `@keyframes` block.

---

## 2. INVENTORY — CSS effect families × zstyle equivalent

Each row: CSS members (from the Chromium list) → status → zstyle spelling/equivalent → gap IDs (§3).

| # | Family | CSS members (representative) | Status | zstyle equivalent / spelling | Gaps |
|---|---|---|---|---|---|
| 1 | **Box sizing & spacing** | `width,height,min-*,max-*,padding,*,margin,*,box-sizing,aspect-ratio` | ◐ | `width`, `height`, `padding` (single uniform DIP); no min/max/margin/aspect | G55–G57, G60 |
| 2 | **Flexbox** | `flex,flex-direction,flex-wrap,flex-flow,flex-grow,flex-shrink,flex-basis,order,align-*,justify-*,gap,row-gap,column-gap` | ✅ (core) | `flex-direction`, `flex-wrap`, `flex-grow`, `flex-shrink`, `flex-basis`, `order`, `align-items`≡`cross-align`, `align-content`, `align-self`, `justify-content`≡`main-align`, `gap`≡`spacing`, `direction`. Shorthands `flex`/`flex-flow` missing. | (minor, non-goal) |
| 3 | **Grid** | `grid,grid-template*,grid-auto*,grid-area,grid-column*,grid-row*,grid-gap,grid-lanes*` | ❌ | none — layout engine is Stack/Flex only | G55 |
| 4 | **Positioning & stacking** | `position,inset*,top/left/right/bottom,z-index,float,clear,position-area,position-try*` | ◐ | `position: flow\|parent\|root` (intentionally different from `static/absolute/fixed`, with migration diagnostics), `left`, `top`, `anchor: <9-point>`. `right/bottom` via anchor. `z-index` ❌; `float/clear` non-goal (flex replaces). | G58 |
| 5 | **Overflow & clipping** | `overflow,overflow-x/y,clip,clip-path,clip-rule,overflow-clip-margin` | ◐ | `overflow: visible\|hidden\|scroll\|auto`; `clip-rect: x y w h` (rect only, repaint-only). Non-rect `clip-path` ❌. | G59, (clip-path in §3 F) |
| 6 | **Box decoration** | `border*,border-radius,border-image*,outline*,box-shadow,corner-shape` | ◐ | `border-color`, `border-width`, `corner-radius`, `corner-shape: round\|squircle\|bevel\|scoop\|square\|notch\|superellipse(K)`, `decoration: none\|glass\|control`. `outline` ❌; `box-shadow` expressible as filter sugar; `border-style`/`border-image` ❌. | G42, G63 |
| 7 | **Background fill & images** | `background,background-color,background-image,image-rendering,object-fit,object-position` | ◐ | `background: <color\|@token>` (also accepts transparent); `image-texture`, `image-src` (uv), `image-size`, `image-tint`, `icon-name`, `icon-color`. URL resolution / `object-fit` ❌. | G26, G64 |
| 8 | **Gradients** | `linear-gradient(),radial-gradient(),conic-gradient(),repeating-*,background-image` gradients | ❌ | none — no gradient value type, no gradient paint command | G23–G25 |
| 9 | **Blend, isolation & opacity** | `opacity,mix-blend-mode,background-blend-mode,isolation` | ◐ | `opacity` ✅ (inheritable, multiplies down the chain). `blend-mode` **key + 29-value core enum + paint consumption exist**, but **the value parser has no BlendMode branch** → `blend-mode: multiply` currently errors. `isolation` ❌. | G33, G45 |
| 10 | **Filters** | `filter,backdrop-filter` + `blur, brightness, contrast, drop-shadow, grayscale, hue-rotate, invert, opacity, saturate, sepia, url()` | ◐ | `filter:` chain with **`blur(<σ>[,<σy>])`, `drop-shadow(dx dy [blur] [color])`, `refraction(thickness[,bezel[,dispersion[,ior]]])`** (last is a zstyle extension). Core also has `PixelOffset`, `Lens`, `BackdropBlur` reachable only via `material:` presets. All CSS color-channel filters ❌. | G34–G41, G43–G44 |
| 11 | **Material / glass / backdrop** | `backdrop-filter` (CSS analogue); WinUI/ALG acrylic, mica, lens, highlight, inner/outer shadow | ✅ | `material: solid\|frosted\|glass\|glass-refract`, `material-params: <amount> <bezel> <dispersion> <ior>`, `decoration: none\|glass\|control`, `layer: background\|content\|overlay\|popup`. Strongest zstyle-specific area. Dedicated `backdrop-filter:` spelling ❌ (covered by G34 sugar). | (none major) |
| 12 | **Typography — core** | `font-family,font-size,font-weight,font-style,font-stretch,line-height,text-align,font-optical-sizing,font-size-adjust` | ◐ | `text-size`, `text-line-height`, `text-align` ✅. `font-family`/`font-weight` **keys exist but unmapped** → stylesheet cannot set them. `font-style` ❌. | G01–G03, G13 |
| 13 | **Typography — advanced** | `letter-spacing,word-spacing,text-transform,text-direction,max-lines,ellipsis,hyphens,font-variation-settings,font-feature-settings,text-decoration*,text-shadow,-webkit-text-stroke,text-emphasis,tab-size,lcd,rotation,text-path` | ✅ (most) | `text-letter-spacing`, `text-word-spacing`, `text-paragraph-spacing`, `text-direction`, `text-scale`, `text-max-lines`, `text-ellipsis`, `text-hyphens`, `text-palette`, `text-strut`, `text-variations`, `font-features`, `text-decoration`, `-style`, `-mode`, `-thickness`, `-offset`, `-thickness-multiplier`, `text-embolden`, `text-shadow: dx dy blur [#hex]`, `text-lcd: rgb\|bgr`, `text-rotation` (radians), `text-path: arc(R)`. | G04, G05, G06–G12 |
| 14 | **Transforms** | `transform,translate,rotate,scale,skew,transform-origin,transform-box,transform-style,perspective,offset-*` | ◐ | `translate-x`, `translate-y`, `scale-x`, `scale-y` (all repaint-only; translate accumulates down subtree, scale is node-local), `text-rotation` (glyph-local). 2D `rotate`/`skew`/origin/3D ❌. | G14–G22 |
| 15 | **Transitions & animations** | `transition*,animation*,@keyframes,@starting-style` | 🧭 | `animation` (resource id / SMIL ref), `animation-progress` (0..1 driver-fed), `animation-play-state`; `zephyra-style::anim` turns official easing tiers into **class names** `.enter-1`…`.enter-8`. No keyframes/transition declarations. | G53, G54 |
| 16 | **Masking** | `mask,mask-image,mask-mode,mask-clip,mask-composite,mask-size,mask-repeat,mask-origin,mask-position,shape-*` | ❌ | only `clip-rect` (axis-aligned rectangle) | G65 (mask), plus clip-path above |
| 17 | **Scroll behavior** | `scroll-behavior,scroll-snap-*,scroll-margin-*,scroll-padding-*,overscroll-behavior-*,scrollbar-*,scroll-timeline-*` | ◐ | `scroll-offset-x`, `scroll-offset-y` (repaint-only offsets consumed by `TextArea` / `.zypui` bindings). Behavior/snap/runtime ❌. | G62 |
| 18 | **Pseudo-classes / states** | `:hover,:active,:focus,:focus-visible,:disabled,:checked,:nth-child(),:not(),::before,…` | 🧭/❌ | State is settable as properties (`interactive`, `selected`, `disabled`; plus unexposed `focused`, `focusable`, `activatable`, `window-drag`) but **there is no state selector** — parser rejects `:` outright. | G46–G51 |
| 19 | **At-rules & custom properties** | `@media,@supports,@container,@layer,@font-face,@property,var(),calc()` | ❌ | All at-rules are rejected with targeted errors. Conditional/token substitution model differs (theme `@tokens` are resolved separately). | G52, (custom props: non-goal) |
| 20 | **SVG-ish / vector effects** | `fill-*,stroke-*,paint-order,stop-opacity,flood-opacity,color-interpolation-filters,shape-rendering` | ◐ | `image-src` (uv atlas), `path-data` (host-only Custom), `icon-name` + `icon-color`, `filter: drop-shadow`. No stroke/fill paint model in zstyle. | G09 (text-stroke), G66 |
| 21 | **Visibility & misc** | `visibility,content-visibility,will-change,contain,user-select,caret-*,image-rendering` | ◐ | `collapsed` (WinUI semantics: no slot, no paint) ≈ `display:none`/`visibility:collapse`. Others ❌. | (low priority, §3 "Deferred") |

**Inventory summary:** of 21 families, **4 fully covered** (Flexbox core, advanced typography, material/glass, opacity), **11 partial**, **6 absent or deliberately modeled differently**. 66 concrete gaps are enumerated below.

---

## 3. GAP LIST — every CSS effect with no zstyle equivalent

Columns: **ID**, effect, why it is a gap, **subsystem codes**, **flag**, owning work package.

### 3.1 WP1 — Typography values (G01–G13)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G01 | `font-family` | Key `FONT_FAMILY` exists in props.rs; **no map row, no parser branch**. | (b),(c) | 🟢 | WP1 |
| G02 | `font-weight` | Key `FONT_WEIGHT` exists; numeric values already parse generically; keyword `bold`/`normal` do not. | (b),(c) | 🟢 | WP1 |
| G03 | `font-style` (italic/oblique) | Key+parser landed in P2; renderer landed in PLAN #4: italic face selection via OS/2 `fsSelection`/name, synthetic shear fallback, atlas `ITALIC_FLAG` bit 30. | (a),(b),(c),(d) | 🟢 | WP1 |
| G04 | `font-variation-settings` | Same semantics as existing `Text.Variations` (`text-variations: wght=700`). Missing alias + keyword vocabulary. | (b),(c) | 🟢 | WP1 |
| G05 | `font-feature-settings` | Existing `font-features` key/parser; missing CSS alias + `on`/`off` keyword convenience. | (b),(c) | 🟢 | WP1 |
| G06 | `text-transform` | PLAN #4: grapheme-clustered `Cow<str>` transform in `TextStack::shape_impl` before BiDi/line-break; CJK no-op. | (a),(b),(c),(d) | 🟢 | WP1 |
| G07 | `white-space` | No key/value/parser; controls wrapping/collapse in layout. | (a),(b),(c),(d) | 🔴 | WP1 |
| G08 | `text-indent` | No key/value/parser; first-line offset in layout. | (a),(b),(c),(d) | 🔴 | WP1 |
| G09 | `text-stroke` / `-webkit-text-stroke` (width + color) | PLAN #4: SDF ring from the same outline (`text/text_stroke.rs`), `STROKE_FLAG` bit 29, stroke quad before body, mode 2, `GlyphQuad::color`. | (a),(b),(c),(d) | 🟢 | WP1 |
| G10 | `text-emphasis` | No key/value/parser. | (a),(b),(c),(d) | 🔴 | WP1 |
| G11 | `tab-size` | No key/value/parser; shaper work. | (a),(b),(c),(d) | 🔴 | WP1 |
| G12 | `text-decoration-color` / `text-decoration-line` | Decoration keys exist (bit flags/style/mode/thickness/offset) but no separate color or line-alias. | (a),(b),(c),(d) | 🟡 | WP1 |
| G13 | `font-optical-sizing`, `font-size-adjust` | PLAN #4: `opsz` axis = effective size (reuse C3 path); x-height-based size in `shape_impl`, same px in `ShapedText` for painting. | (a),(b),(c),(d) | 🟢 | WP1 |

### 3.2 WP2 — Transforms & geometry (G14–G22)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G14 | `translate: x y` shorthand | Only split `translate-x`/`translate-y` keys exist. | (c) | 🟢 | WP2 |
| G15 | `scale: x y` shorthand | Only split `scale-x`/`scale-y` keys exist. | (c) | 🟢 | WP2 |
| G16 | `rotate: <angle>` (element 2D) | No key; `Quad` has no transform matrix (only `GlyphRun` has one). `text-rotation` is glyph-local, not element-wide. | (a),(b),(c),(d) | 🔴 | WP2 |
| G17 | `skew-x` / `skew-y` | Same as G16. | (a),(b),(c),(d) | 🔴 | WP2 |
| G18 | `transform-origin` | No key; scale currently hard-pivots on rect center. | (a),(b),(c),(d) | 🔴 | WP2 |
| G19 | `transform: matrix()/compose` | No matrix type or command field. | (a),(b),(c),(d) | 🔴 | WP2 |
| G20 | `perspective`, `perspective-origin` | No 3D concept in DisplayList. | (a),(b),(c),(d) | 🔴 | WP2 |
| G21 | `offset-path`, `offset-distance` | No motion-path type/command. | (a),(b),(c),(d) | 🔴 | WP2 |
| G22 | `transform-box`, `transform-style`, `backface-visibility` | No 3D/box model for transforms. | (a),(b),(c),(d) | 🔴 | WP2 |

### 3.3 WP3 — Backgrounds & gradients (G23–G32)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G23 | `linear-gradient()` | No gradient value type; `Quad` carries one fill color. | (a),(b),(c),(d) | 🔴 | WP3 |
| G24 | `radial-gradient()` | Same. | (a),(b),(c),(d) | 🔴 | WP3 |
| G25 | `conic-gradient()`, `repeating-*` | Same. | (a),(b),(c),(d) | 🔴 | WP3 |
| G26 | `background-image: url(...)` | `image-texture` is a host handle; no URL/@brush resolution in stylesheet; `@token` resolves to `Color`, not texture. | (b),(c),(d) | 🔴 | WP3 |
| G27 | `background-position` | No key; image drawn centered/fill by host. | (a),(b),(c),(d) | 🔴 | WP3 |
| G28 | `background-size` | `image-size` exists (square DIP, `-1`=fill) but no stylesheet alias or cover/contain keywords. | (b),(c),(d) | 🔴 | WP3 |
| G29 | `background-repeat` | No key; no tiling in command set. | (a),(b),(c),(d) | 🔴 | WP3 |
| G30 | `background-clip`, `background-origin`, `background-attachment` | No key; no separate fill geometry. | (a),(b),(c),(d) | 🔴 | WP3 |
| G31 | `background-blend-mode` | `BlendMode` core type exists but only one blend per command; no per-layer blend. | (a),(b),(c),(d) | 🔴 | WP3 |
| G32 | Multiple background layers | `Quad` is single-fill; no layer stack. | (a),(b),(c),(d) | 🔴 | WP3 |

### 3.4 WP4 — Filters, blend & glass (G33–G45)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G33 | `mix-blend-mode` keywords | `BLEND_MODE` key, `PropertyValue::BlendMode`, **29 core values**, and `paint.rs` consumption all exist — **only the parser keyword table is missing**. | (c) | 🟢 | WP4 |
| G34 | `filter: backdrop-blur(σ)` | Core `Filter::BackdropBlur` exists (via `material: frosted`) but no function name in `filter_by_name`. | (c) | 🟢 | WP4 |
| G35 | `filter: lens(h, amount)` | Core `Filter::Lens` exists (ALG `lens()`) but unreachable from stylesheet. | (c) | 🟢 | WP4 |
| G36 | `filter: pixel-offset(amount, bezel)` | Core `Filter::PixelOffset` exists (default `glass` material) but unreachable from stylesheet. | (c) | 🟢 | WP4 |
| G37 | `filter: brightness(n)` | No color-filter variant in core `Filter`. | (a),(b),(c),(d) | 🔴 | WP4 |
| G38 | `filter: contrast(n)` | Same. | (a),(b),(c),(d) | 🔴 | WP4 |
| G39 | `filter: saturate(n)` | Same. | (a),(b),(c),(d) | 🔴 | WP4 |
| G40 | `filter: hue-rotate(angle)` | Same. | (a),(b),(c),(d) | 🔴 | WP4 |
| G41 | `filter: grayscale()/sepia()/invert()` | Same. | (a),(b),(c),(d) | 🔴 | WP4 |
| G42 | `box-shadow` | No key/type. Approximable with existing `drop-shadow` filter sugar (opaque box ⇒ alpha silhouette = box shape). | (b),(c) [sugar] / (a),(d) [true] | 🟢 (sugar) | WP4 |
| G43 | `filter: opacity(n)` | No color-filter variant; overlaps `opacity` property (pre-composite vs post). | (a),(b),(c),(d) | 🔴 | WP4 |
| G44 | `text-shadow` with `@token` color | Current parser accepts only `#hex`; the general `Resource` path is bypassed. | (c) | 🟢 | WP4 |
| G45 | `isolation: isolate\|auto` | No stacking-context control in DisplayList. | (a),(b),(c),(d) | 🔴 | WP4 |

### 3.5 WP5 — Pseudo-state selectors & grammar (G46–G54)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G46 | `:disabled`, `:selected`, `:focused`, `:focusable`, `:activatable` | Keys exist (4 unexposed); **IR `Selector` has no state field**, parser rejects `:`. | (b),(e) + IR | 🟢 | WP5 |
| G47 | `:hover`, `:active` | No `HOVERED`/`PRESSED` keys; input/hit layer must write them per frame. | (a),(b),(e) + input | 🟡 | WP5 |
| G48 | `:checked`, structural `:first-child`, `:nth-child()` | No state keys, no tree-position matcher in `apply`. | (a),(b),(e) | 🟡 | WP5 |
| G49 | `::before`, `::after` | No synthetic child nodes. | (a),(d),(e) | 🔴 | WP5 |
| G50 | Descendant/child/sibling combinators | `Selector` = flat tag+names; `matches` takes no tree context. | (e) + IR/apply | 🟢 | WP5 |
| G51 | `:not()`, `:is()`, `:where()` | No selector logic AST. | (e) + IR | 🟢 | WP5 |
| G52 | `@media`, `@supports`, `@container` | At-rule parser rejects all; no environment query source. | (e) + runtime | 🟡 | WP5 |
| G53 | `@keyframes`, `@starting-style` | Deliberately replaced by quantized step classes (`.enter-1`…). Need a zstyle-native named-motion declaration. | (e) + anim bridge | 🟢 (syntax) | WP5 |
| G54 | `transition`, `animation-*` (`duration/delay/easing/iteration/fill`) | No declarations; progress is driver-fed. Need zstyle-native `motion-*` properties. | (a),(b),(c) | 🟢 | WP5 |

### 3.6 WP6 — Layout gaps (G55–G66)

| ID | CSS effect | Gap reason | Codes | Flag | WP |
|---|---|---|---|---|---|
| G55 | Grid (all `grid-*`) | Layout engine has Stack + Flex only. | (a),(b),(c),(d) | 🔴 | WP6 |
| G56 | `margin` (all sides) | No margin key; layout consumes padding/spacing only. | (a),(b),(c),(d) | 🔴 | WP6 |
| G57 | `padding-top/right/bottom/left` | `PADDING` is one uniform float by explicit design. | (a),(b),(c),(d) | 🔴 | WP6 |
| G58 | `z-index` | No key. `DisplayList` sort key already has `z: i32`; renderer ready. | (a),(b),(c),(d) | 🟡 | WP6 |
| G59 | `overflow-x`/`overflow-y`, `overflow-clip-margin` | Single `OVERFLOW` key for both axes; clip margin absent. | (a),(b),(c),(d) | 🔴 | WP6 |
| G60 | `aspect-ratio`, `box-sizing` | No keys; layout measurement assumes content-box. | (a),(b),(c),(d) | 🔴 | WP6 |
| G61 | `position: sticky` | zstyle `position` is intentionally the closed set `flow\|parent\|root`. | (a),(b),(c),(d) | 🔴 | WP6 |
| G62 | `scroll-behavior`, `scroll-snap-*`, `overscroll-behavior-*`, `scrollbar-*` | Only offset keys exist; behavior belongs to input/driver. | (a),(b),(c),(d) | 🔴 | WP6 |
| G63 | `outline-*` | No key; could reuse border paint with outset offset. | (a),(b),(c),(d) | 🟡 | WP6 |
| G64 | `object-fit`, `object-position`, `image-rendering` | `image-size` is square DIP; no fit modes. | (a),(b),(c),(d) | 🔴 | WP6 |
| G65 | `mask*` (image/luminance/alpha masks) | No mask command; only `PushClip(Rect)`. | (a),(b),(c),(d) | 🔴 | WP6 |
| G66 | SVG `stroke-*`, `fill-*`, `paint-order` | No paint-model for generic geometry in zstyle. | (a),(b),(c),(d) | 🔴 | WP6 |

**Gap totals:** WP1 13, WP2 9, WP3 10, WP4 13, WP5 9, WP6 12 = **66**.

**Flag totals (counted from the tables above):** 🟢 **17** — G01, G02, G04, G05, G14, G15, G33, G34, G35, G36, G42 (sugar), G44, G46, G50, G51, G53, G54. 🟡 **6** — G12, G47, G48, G52, G58, G63. 🔴 **43** — the remainder. The per-gap flag in each table is authoritative; 17 + 6 + 43 = 66.

---

## 4. MAPPING SPEC — proposed zstyle-native spelling for every gap

**Design rule recap:** keep CSS *semantics*; use zstyle *grammar*. Kebab-case names, key-scoped lowercase keywords, `@snake_case` tokens, `px`/`deg` explicit units, function calls only in `filter:`/shape contexts, positional lists elsewhere.

### 4.1 WP1 — Typography

| ID | Proposed zstyle syntax | Core model | Notes |
|---|---|---|---|
| G01 | `text-font: @body_font;` **or** `font-family: "Segoe UI";` | map existing `FONT_FAMILY` | Prefer `font-family` for CSS familiarity; quoted string → `PropertyValue::Str`. Empty string = font fallback chain. |
| G02 | `font-weight: 700;` / `font-weight: bold;` | map `FONT_WEIGHT`; `bold`→700, `normal`→400 | Numeric already works once map row exists. |
| G03 | `font-style: italic;` / `oblique` / `normal` | `FontStyle` (canonical in vector) | 🟢 face selection + synthetic shear; see §8.5. |
| G04 | `font-variation-settings: wght=700 wdth=85;` | **alias → `TEXT_VARIATIONS`** | 🟢 zero core work; reuse parser. |
| G05 | `font-feature-settings: tnum=1, ss01=1;` | **alias → `FONT_FEATURES`** | 🟢 alias + `on/off` keywords only. |
| G06 | `text-transform: uppercase;` / `lowercase` / `capitalize` / `none` | `TextTransform` (canonical in vector) | 🟢 grapheme-safe pass before BiDi; see §8.5. |
| G07 | `white-space: normal\|nowrap\|pre\|pre-wrap` | new `WhiteSpace` enum | 🔴 layout wrap pass. |
| G08 | `text-indent: 24px;` | float key | 🔴 first-line layout. |
| G09 | `text-stroke: 1px @accent_fill;` (width + color, positional) | `TextStroke` + `TextStrokePaint` | 🟢 SDF ring + `STROKE_FLAG`; see §8.5. |
| G10 | `text-emphasis: filled circle @accent_fill;` | new `TextEmphasis` struct | 🔴 low priority. |
| G11 | `tab-size: 4;` | float key | 🔴 shaper. |
| G12 | `text-decoration-color: @accent_fill;` / `text-decoration-line: underline overline` | new color key + aliases to `TEXT_DECORATION` | 🟡 mostly mapping. |
| G13 | `font-optical-sizing: on;` / `font-size-adjust: 0.5;` | Bool/custom + float keys | 🟢 opsz + x-height sizing; see §8.5. |

### 4.2 WP2 — Transforms

| ID | Proposed zstyle syntax | Core model | Notes |
|---|---|---|---|
| G14 | `translate: 8px -4px;` | expand to `TRANSLATE_X`/`TRANSLATE_Y` in parser | 🟢 sugar; keep existing split keys authoritative. |
| G15 | `scale: 1.1 0.9;` | expand to `SCALE_X`/`SCALE_Y` | 🟢 sugar; sanitize ≤0 →1.0 per existing rule. |
| G16 | `rotate: 30deg;` | new `ROTATE` float (radians) key | 🔴 needs `Quad` transform. |
| G17 | `skew-x: 10deg;` / `skew-y: 10deg;` | new keys | 🔴 same. |
| G18 | `transform-origin: center;` / `top-left` / `50% 20%` | new `TransformOrigin` value; 9-point keywords reuse `Anchor` vocabulary | 🔴 pivot for scale/rotate. |
| G19 | `transform: translate(8px) rotate(30deg) scale(1.1);` | new `Transform` composed value | 🔴 function-list syntax **only** for `transform:` (second allowed function context, alongside `filter:`). |
| G20 | `perspective: 800px;` / `perspective-origin: center;` | new keys | 🔴 3D; defer. |
| G21 | `offset-path: arc(120px);` / `offset-distance: 50%;` | reuse `TextPath`-like geometry | 🔴 defer. |
| G22 | `transform-box: fill-box\|view-box;` / `transform-style: flat\|preserve-3d;` | new enums | 🔴 defer. |

### 4.3 WP3 — Backgrounds & gradients

| ID | Proposed zstyle syntax | Core model | Notes |
|---|---|---|---|
| G23 | `background: linear-gradient(90deg, @accent_fill 0%, transparent 100%);` | new `Gradient { Linear { angle, stops } }` | 🔴 stops are `(Color\|@token, position)`; angle uses `deg`; token resolution deferred to theme like other colors. |
| G24 | `background: radial-gradient(circle at center, #fff 0%, @card 100%);` | `Gradient::Radial` | 🔴 `at <anchor>` reuses `anchor` keywords. |
| G25 | `background: conic-gradient(@a 0turn, @b 0.5turn);` / `repeating-linear-gradient(...)` | `Gradient::Conic` / `repeating` flag | 🔴 `turn` unit = 360deg; parse explicitly. |
| G26 | `background-image: @hero_texture;` / `url("hero.png")` | `IMAGE_TEXTURE` via `Resource` | 🔴 host must resolve texture tokens; `@token` currently color-only. |
| G27 | `background-position: center;` / `10px 20px;` | new `BackgroundPosition` | 🔴 reuses `anchor` vocab + numeric pair. |
| G28 | `background-size: cover;` / `contain;` / `64px 64px;` | alias/extend `IMAGE_SIZE` | 🔴 keywords need raster sizing. |
| G29 | `background-repeat: repeat\|repeat-x\|no-repeat;` | new enum | 🔴 tiling. |
| G30 | `background-clip: padding-box\|content-box;` / `background-origin: …` / `background-attachment: local\|fixed` | new enums | 🔴 fill geometry. |
| G31 | `background-blend-mode: multiply;` | `BlendMode` value | 🔴 per-layer blend needs layer stack. |
| G32 | `background: @a, linear-gradient(...);` (comma = layers) | `Vec<BackgroundLayer>` | 🔴 largest renderer change in this WP. |

### 4.4 WP4 — Filters, blend & glass

| ID | Proposed zstyle syntax | Core model | Notes |
|---|---|---|---|
| G33 | `blend-mode: multiply;` (also `screen`, `overlay`, `color-dodge`, `luminosity`, `src-over`, … all 29) | existing `BlendMode` | 🟢 **add keyword table to `enum_value` for `BlendMode`**, key-scoped; accept CSS spellings plus `src-over` alias for default. |
| G34 | `filter: backdrop-blur(8px);` | `Filter::BackdropBlur{sigma}` | 🟢 add function to `filter_by_name`. Equivalent to `material: frosted` with `material-params: 8`. |
| G35 | `filter: lens(24px, 12px);` | `Filter::Lens{refraction_height, refraction_amount}` | 🟢 add function. |
| G36 | `filter: pixel-offset(6px, 14px);` | `Filter::PixelOffset{amount, bezel}` | 🟢 add function. (Cheap glass, no offscreen pass.) |
| G37 | `filter: brightness(1.2);` | needs `Filter::ColorMatrix` | 🔴 land syntax first; pixels after upstream core adds variant. |
| G38 | `filter: contrast(1.1);` | same | 🔴 |
| G39 | `filter: saturate(1.5);` | same | 🔴 |
| G40 | `filter: hue-rotate(30deg);` | same (angle → matrix) | 🔴 `deg` explicit. |
| G41 | `filter: grayscale(1);` / `sepia(1);` / `invert(0.5);` | same | 🔴 |
| G42 | `box-shadow: 0 4px 8px #00000080;` | **sugar → `filter: drop-shadow(0px 4px 8px #00000080)`** | 🟢 implement at compiler level; document that it shadows the element alpha silhouette (exact for opaque boxes). True separate shadow key can follow later. |
| G43 | `filter: opacity(0.5);` | needs color matrix or premultiply stage | 🔴 prefer `opacity` property (which is inherited + already multiplies). |
| G44 | `text-shadow: 0 2px 4px @accent_fill;` | existing `TextShadow` color field | 🟢 extend the 4th-token parser to accept `@token` → `PropertyValue::Resource` and resolve during theme pass. |
| G45 | `isolation: isolate\|auto;` | stacking context | 🔴 defer. |

### 4.5 WP5 — Pseudo-state selectors & grammar

**Design decision:** zstyle keeps its flat `Type.class` selectors and adds **state qualifiers as trailing class-like tokens with `:`**, because the project already has state *properties* — the selector just needs to read them. This is smaller than a full CSS selector AST and matches WinUI `VisualState` thinking.

| ID | Proposed zstyle syntax | Core/IR model | Notes |
|---|---|---|---|
| G46 | `control.button:focused { border-color: @focus_ring; }`<br>`:disabled`, `:selected`, `:focusable`, `:activatable` | extend `Selector.states: u16` bitflags; `matches(tag, names, state)` | 🟢 read existing keys via `Node`. |
| G47 | `control.button:hover { ... }` / `:active` | add `HOVERED`/`PRESSED` keys; input layer writes them | 🟡 needs input wiring; the *syntax* is compiler-only. |
| G48 | `:checked`, `:first-child`, `:nth-child(2n)` | state bits + tree position in `apply` | 🟡 tree-context matching is new. |
| G49 | `control.card::before { ... }` | synthetic child node | 🔴 defer (needs tree synthesis). |
| G50 | `box.card > text.title { ... }`, `box.card text { ... }` | extend IR to a selector list with combinators | 🟢 compiler+`apply`; match cache key must include combinator path. |
| G51 | `control:not(:disabled)`, `:is(.a,.b)` | small selector logic AST | 🟢 compiler+IR. |
| G52 | `@media (min-width: 600px) { … }` | new at-rule IR + env query | 🟡 runtime environment source needed. |
| G53 | `motion: enter;` on a rule + optional `motion-step: 3;` | use `zephyra-style::anim` tiers/class names | 🟢 **zstyle-native keyframes replacement**: named preset resolves to official easing/duration; driver still supplies `.enter-N` classes. `@keyframes` stays unsupported with an error that points here. |
| G54 | `motion-duration: 333ms;` / `motion-easing: ease-out;` / `motion-delay: 100ms;` / `motion-iterations: infinite;` | new keys + value parser | 🟢 maps onto existing `ANIMATION_PROGRESS` / `ANIMATION_PLAY_STATE` driver model. |

### 4.6 WP6 — Layout

| ID | Proposed zstyle syntax | Core model | Notes |
|---|---|---|---|
| G55 | `grid-template-columns: 1fr 2fr;` / `grid-auto-flow: row;` / `grid-area: 1 / 2 / 3 / 4;` | new grid layout path | 🔴 largest single item; consider splitting into its own later round. |
| G56 | `margin: 8px;` / `margin: 8px 12px;` / `margin-left: 4px;` | 1/2/4-value expansion to per-side floats | 🔴 layout changes. |
| G57 | `padding-top: 4px;` etc. | 4 keys + layout read | 🔴 uniform `PADDING` stays authoritative; per-side overrides layer on top. |
| G58 | `z-index: 5;` | new key → `SortKey.z` | 🟡 renderer ready; just key + getter + `paint.rs` read. |
| G59 | `overflow-x: scroll;` / `overflow-clip-margin: 4px;` | axis-split overflow | 🔴 layout measurement change. |
| G60 | `aspect-ratio: 16/9;` / `box-sizing: border-box;` | new keys | 🔴 measurement. |
| G61 | `position: sticky;` + `sticky-top: 8px;` | new position variant | 🔴 keep `flow\|parent\|root` clean-break; add explicit variant. |
| G62 | `scroll-behavior: smooth;` / `scroll-snap-type: y mandatory;` / `scrollbar-width: thin;` | driver/input | 🔴 runtime work. |
| G63 | `outline: 2px @focus_ring;` (+ `outline-offset`) | border paint with outset | 🟡 map to shadow/decoration if no new command. |
| G64 | `object-fit: cover;` / `object-position: center;` | image sizing | 🔴 sampler change. |
| G65 | `mask-image: @fade_mask;` / `mask-mode: alpha\|luminance;` / `mask-composite: intersect` | new mask command | 🔴 renderer-heavy (Skia `MaskFilter` class of work). |
| G66 | `stroke-color: @accent_fill;` / `stroke-width: 2px;` / `fill-rule: nonzero` | path paint model | 🔴 extend `Command::Path` paint fields. |

### 4.7 Deferred / non-goals (documented, not gaps to implement now)

- **Named CSS colors** (`red`, `tomato`) — deliberately unsupported; use `@token` (see `value.rs` comment).
- **`calc()`, `var()`, custom properties** — token system is the zstyle substitute; adding a CSS expression language would break the "declarative, no expressions" model.
- **`!important`** — zstyle already has a deterministic answer: add a class to raise specificity or write the rule later. Parser keeps rejecting it with that hint.
- **`float`/`clear`, table layout, columns, multi-column** — flex/stack cover the UI cases; no plan.
- **`RENDER_SOURCE`, `PATH_DATA`, cursor/selection/scroll-content keys** — host/Custom values, intentionally not stylesheet-settable.

---

## 5. PRIORITIZATION & WORK PACKAGES

### 5.1 Ordering rationale

Priority = (user-visible impact) / (implementation cost), with **renderer independence** as the first tie-breaker. A gap that is 🟢/🟡 and high-impact ships before any 🔴 gap, even if the 🔴 gap is more "famous" in CSS.

| Priority | Work package | Impact | Cost | Why here |
|---|---|---|---|---|
| **P0** | WP4 compiler subset (G33–G36, G42, G44) | High | Very low | Core/renderer already done — pure missing parser rows. `blend-mode`, `box-shadow`, backdrop/lens/pixel-offset unlock immediately. |
| **P1** | WP5 state selectors (G46, G50, G51, G53, G54) | Very high | Medium | `:hover`/`:focus`/`:disabled` styling is the #1 thing stylesheet authors miss; pure compiler+IR work. |
| **P2** | WP1 typography (G01, G02, G04, G05, G12 compiler part) | Medium-high | Low | Two existing keys are literally unusable today; aliases are one-liners. |
| **P3** | WP6 layout quick wins (G58 z-index, G63 outline) | Medium | Low | Sort key already exists for z-index. |
| **P4** | WP2 transforms (G14, G15 sugar first; G16–G22 renderer-gated) | High visual | Medium→high | Ship sugar now; rotate/skew/origin land as data + syntax, pixels after renderer. |
| **P5** | WP3 backgrounds/gradients, WP1 shaper gaps, WP6 grid/mask, WP4 color filters | High visual | High | 🔴 renderer/shader work; separate track, not blocking compiler agents. |

### 5.2 The 6 disjoint work packages — exact file ownership

> **Shared files are owned by the INTEGRATOR only (§6.2). No agent may edit them.** Each agent's patch is confined to the "Files you own" column. Agent outputs are merged by applying a short **integration manifest** (§6.3).

| WP | Files you own (create/edit freely) | Files you may only *request* from integrator | Deliverable |
|---|---|---|---|
| **WP1 — Typography values** | `zephyra-core/src/text_extra.rs` **(new)** — `FontStyle`, `TextTransform`, `WhiteSpace`, `TextStroke`, `TextEmphasis`, decoration-color value types.<br>`zstyle-compile/src/value_ext_typography.rs` **(new)**<br>`zstyle-compile/tests/typography_tests.rs` **(new)** | `props.rs` (13 new keys), `props_map.rs` (13 rows), `value.rs` (1 dispatch line), `lib.rs` (`mod`), core `lib.rs` (`mod`), `style.rs` (text getters), `property.rs` (if new `PropertyValue` variant needed) | Parser module + new core value types + manifest for G01–G13. |
| **WP2 — Transforms & geometry** | `zephyra-core/src/transform_values.rs` **(new)** — `Rotate`, `Skew`, `TransformOrigin`, composed `Transform` + angle helper.<br>`zstyle-compile/src/value_ext_transform.rs` **(new)**<br>`zstyle-compile/tests/transform_tests.rs` **(new)** | keys/map/dispatch/getters for G14–G22; `paint.rs`/`visual.rs`/`zephyra-vector` for the 🔴 subset | `translate:`/`scale:` sugar + angle parsing + transform value data. 🔴 items land as "declared, renderer-pending". |
| **WP3 — Backgrounds & gradients** | `zephyra-core/src/gradient.rs` **(new)** — `Gradient`, `ColorStop`, `BackgroundLayer`, fit/repeat enums.<br>`zstyle-compile/src/value_ext_background.rs` **(new)**<br>`zstyle-compile/tests/background_tests.rs` **(new)** | keys/map/dispatch/getters for G23–G32; raster/shader work (🔴) | Gradient/layer value data + parser. No paint changes in agent patch. |
| **WP4 — Filters, blend, glass** | `zstyle-compile/src/value_ext_filter.rs` **(new)** — `parse_blend_mode`, extra `filter_by_name` functions, `box-shadow` sugar, `@token` text-shadow color.<br>`zstyle-compile/tests/filter_ext_tests.rs` **(new)** | `value.rs` dispatch line for blend-mode; `filter.rs` re-export **only if** core adds `ColorMatrix` (not in round 1) | All 13 gaps' syntax. G37–G41, G43, G45 land as "parser accepts, renderer-pending" **or** are explicitly gated behind a capability flag — integrator decides; no core edits by agent. |
| **WP5 — Pseudo-state selectors & grammar** | `zephyra-style/src/state.rs` **(new)** — `StateFlags` bitflags + `matches` helper.<br>`zstyle-compile/src/selector_ext.rs` **(new)** — pseudo-class / combinator / at-rule prelude helpers.<br>`zstyle-compile/tests/state_selector_tests.rs` **(new)**<br>`zephyra-style/tests/state_tests.rs` **(new)** | `ir.rs` (`Selector.states`, combinators), `parse.rs`, `check.rs`, `fmt.rs`, `apply.rs`, `props.rs` (HOVERED/PRESSED), input layer | Grammar + state matching data. No renderer work. |
| **WP6 — Layout gaps** | `zephyra-core/src/layout_extra.rs` **(new)** — `Margin`, `GridTrack`, `ZIndex`, `OverflowAxis`, fit enums.<br>`zstyle-compile/src/value_ext_layout.rs` **(new)**<br>`zstyle-compile/tests/layout_ext_tests.rs` **(new)** | keys/map/dispatch/getters for G55–G66; `layout.rs`/`paint.rs` (🔴) | Layout value data + parser; z-index getter request is small and 🟡. |

**Disjointness check:** the six "Files you own" sets are pairwise disjoint. All contention is pushed into the integrator's append-only edits on 11 shared files. No two agents touch the same file.

### 5.3 Example end-to-end zstyle after all packages land

```zstyle
/* P0 + P5 + P4 + P1, all in zstyle's own conventions */
control.button.primary:focused {
    background: @accent_fill;
    text-color: @on_accent_fill;
    font-family: "Segoe UI";          /* G01 */
    font-weight: bold;                 /* G02 */
    corner-radius: 12px;
    corner-shape: squircle;
    border-color: @focus_ring;
    box-shadow: 0 4px 8px #00000080;   /* G42 sugar; own key, survives the filter below */
    blend-mode: screen;                /* G33 */
    filter: blur(2px) pixel-offset(6px, 14px); /* G36; no longer clobbers box-shadow */
    translate: 8px -4px;               /* G14 */
    scale: 1.05 1.05;                  /* G15 */
    motion: enter;                     /* G53 */
    motion-easing: ease-out;           /* G54 */
    z-index: 5;                        /* G58 */
}

box.hero {
    background: linear-gradient(90deg, @accent_fill 0%, transparent 100%); /* G23, renderer-gated */
    mask-image: @fade_mask;            /* G65, renderer-gated */
}
```

---

## 6. PARALLELIZATION PLAN — split `value.rs`, integrate, gate

### 6.1 The `value.rs` hotspot: split before parallel work

`value.rs` is 1477 lines and every new value parser currently wants to edit its top dispatch (`if std::ptr::eq(key, &props::X)`) and its bottom `enum_value`. Six agents doing that concurrently = guaranteed conflicts. Fix with **one integrator-only refactor (Round 0)** before agents start:

1. **Leave behavior unchanged.** Move existing code into:
   - `value_core.rs` — generic scalar/color/token/string branch, `parse_hex_color`, `enum_value` (layout/material/layer keywords), `unexpected`.
   - `value_filter.rs` — `parse_filter_chain`, `filter_by_name`, `parse_material_params`, `parse_decorations`, `parse_clip_rect`, `parse_corner_shape`.
   - `value_text.rs` — `is_advanced_text_key`, `parse_advanced_text`, helpers `next_number`/`next_word`/`next_word_list`.
   - `value.rs` becomes a **thin dispatcher** (~60 lines) whose only job is key→module routing + fallback to `value_core`.
2. **Define one extension contract** in `value.rs` (all new modules implement exactly this):

```rust
// Contract every value_ext_<domain>.rs must satisfy.
// Returning None = "this key isn't mine"; Some(..) = handled (Ok or recorded error).
pub(crate) fn parse_<domain>(
    input: &mut cssparser::Parser,
    p: &mut ZstyleParser<'_>,
    line: u32,
    key: &'static PropertyKey,
) -> Option<Result<PropertyValue, ()>>;
```

   Rules for extension authors:
   - Check **your own keys only**; `None` for everything else.
   - Do **not** call `input.next()` until your branch has claimed the key (function/list values must be parsed from the un-advanced parser — the existing `filter` comment explains the borrow/position trap).
   - Report errors with `unexpected(p, line, msg, &[...])` (expose it `pub(crate)` from `value_core`) so diagnostics stay uniform.
   - No `Box::leak`, no global registries, no edits to `props_map.rs`.
3. Integrator adds one dispatch call per new module in `value.rs`. Agents never see `value.rs`.

> If Round 0 is skipped, the fallback rule is: agents append their function to a brand-new `value_ext_<domain>.rs` using the contract above **without touching `value.rs` at all**; the dispatcher calls every `value_ext_*` in a fixed order. This works from day one because `None` is harmless.

### 6.2 Integrator-owned shared files (read-only to all agents)

`zstyle-compile/src/props_map.rs`, `value.rs`, `value_core.rs`, `lib.rs`, `parse.rs`, `check.rs`, `fmt.rs`;
`zephyra-core/src/props.rs`, `property.rs`, `lib.rs`, `style.rs`, `paint.rs`, `visual.rs`, `layout.rs`, `filter.rs`;
`zephyra-style/src/ir.rs`, `apply.rs`, `lib.rs`;
all existing test files (`tests.rs`, `tests/*.rs`).

Integrator edits are additive only: one `mod`/`pub use` line, one `Prop { … }` row, one dispatch line, one getter, one IR field + match arm. Each edit is traceable to a manifest entry.

### 6.3 Agent deliverable — the integration manifest

Every agent returns, alongside its patch, a fenced block like this (plain text in the PR description):

```text
MANIFEST WP1
NEW_CORE_TYPES: FontStyle, TextTransform, ... (in text_extra.rs)
NEW_KEYS:
  FONT_STYLE       = PropertyKey::inheritable("Font.Style", PropertyValue::float(NAN));
  TEXT_TRANSFORM   = PropertyKey::inheritable_layout("Text.Transform", PropertyValue::float(NAN));
MAP_ROWS:
  ("font-style",    &props::FONT_STYLE)
  ("text-transform",&props::TEXT_TRANSFORM)
DISPATCH: value_ext_typography::parse_typography
STYLE_GETTERS: fn font_style(&self, ctx) -> Option<FontStyle> { ... }
FLAGS: G03,G06..=G11 = RENDERER_PENDING (syntax works, pixels need shaper)
GATES_ADDED: 6 parser tests + 3 core type tests
```

No manifest entry may reference a file the agent edited — only shared files the integrator will edit.

### 6.4 Merge order and gates

| Step | Actor | Action | Gate |
|---|---|---|---|
| 0 | Integrator | Round-0 `value.rs` split + contract; run full existing test suite | Zero behavior change; all existing tests green |
| 1 | 6 agents | Parallel patches on disjoint new files + manifests | Each agent runs its own new tests locally; no shared-file edits |
| 2 | Integrator | Apply P0 WP4 manifest first, then P1 WP5, then P2 WP1, P3 WP6, P4 WP2, P5 WP3 | `cargo test -p zstyle-compile -p zephyra-core -p zephyra-style` after each |
| 3 | Integrator | Extend `props_map.rs` gate test: mapped names = 84 + Σ manifest rows; keys unique; aliases still `ptr::eq` to the same key | `all_css_names()` count matches manifest; no duplicate CSS names |
| 4 | Integrator | Extend `check.rs` duplicate-declaration and "unknown property" tests to cover every newly mapped name | One error for unknown, one warning for duplicate |
| 5 | Integrator | `fmt.rs` regression: formatter is whitespace-only, so new function syntax must survive `format_style` round-trip unchanged | `is_formatted()` idempotent on new samples |
| 6 | Renderer track (separate) | 🔴 items: zephyra-vector upstream `ColorMatrix`, gradient shader, `Quad` transform, mask command, outline path, shaper fields | Compiler lands data first; paint degrades to no-op **with a diagnostic**, never a silent wrong image |
| 7 | Docs | Update `supported_props()` consumers / CLI `props` listing | CLI list matches `props_map.rs` |

### 6.5 Conflict-avoidance rules for agents

1. **Never edit a shared file.** If you need a key, put the exact `PropertyKey::…` initializer in your manifest.
2. **Never invent a second key for an alias.** `font-variation-settings` and `text-variations` must produce the *same* `&'static PropertyKey` — integrator adds a second `Prop` row pointing at the existing key.
3. **Flags fixed at definition time.** Choose `PropertyKey::new` for repaint-only effects (filters, blend, shadows, transforms); `layout(...)` only if the layout box genuinely changes. Wrong choice = silent stale layout.
4. **Angle units are explicit.** `deg`/`turn` must be consumed by *your* parser and converted to radians; never let them fall into the generic `Dimension` branch (which currently discards units).
5. **Renderer-pending values must be honest.** If pixels aren't ready, keep the syntax parser and core value type, but do not claim visual coverage in docs/tests; emit a clear "renderer support pending" note in the manifest and let the integrator decide whether to gate the property behind a feature flag.
6. **One domain per module.** A new CSS effect that doesn't fit your family goes into the "Deferred" section of your manifest, not into someone else's module.

---

## 7. Final checklist for reviewers

- [ ] Every mapped name is in `props_map.rs` exactly once; aliases are `ptr::eq`-identical to their canonical key.
- [ ] Every new key's `inherits`/`affects_layout` flags are argued in its doc comment.
- [ ] Every new enum keyword is key-scoped (`enum_value` style), never global.
- [ ] Unknown/malformed values produce one precise error with nearest-name hints (no silent ignore).
- [ ] `fmt` round-trip is byte-identical for new syntax.
- [ ] 🔴 gaps are labeled renderer-dependent in code comments and in the CLI `props` documentation — compiler support is not advertised as visual support.
- [x] `blend-mode` gains its parser table (G33) — the cheapest high-impact fix in the whole spec.
- [x] `font-family`/`font-weight` gain map rows (G01/G02) — the only two existing-but-unreachable keys.

---

## 8. Integration status (2026-11-23)

This section is the **honest** record of what the six domain manifests actually landed.
It is authoritative over the earlier "proposed" tables wherever a gap is flagged here.

### 8.1 What landed (by package)

| Pkg | Manifest applied | Shared-file wiring | Gate |
|---|---|---|---|
| **P0** WP4 | `value_ext_filter.rs` + `filter_ext_tests.rs` | `value.rs`: `parse_filter_ext` dispatched **first** (superset of old `FILTER`/`TEXT_SHADOW`); `props_map`: `box-shadow → FILTER`; `TextShadowToken` **relocated to core** (`text/mod.rs`) and resolved in `Node::text_style` via the current theme | G33–G36, G42, G44 green; G37–G41/G43/G45 **rejected by design** |
| **P1** WP5 | `state.rs`, `selector_ext.rs`, `state_selector_tests.rs`, `state_tests.rs` | `pub mod state` + `pub mod selector_ext`; `ir::StyleRule` gains `require`/`exclude`/`structural`/`chain`; `apply` matches with `StateSelector` + `TreeContext` + ancestor chain (cache key includes state/position/ancestors); `parse` folds extended selectors; `HOVERED`/`PRESSED` keys; 5 `motion*` keys + syntax validation | G46/G50/green subset, G51 state-`not` green; G47/G48 state matching green (host writes pending); G49/G52 explicit errors |
| **P2** WP1 | `value_ext_typography.rs`, `text_extra.rs`, `typography_tests.rs` | dispatch **before** `value_text`; 12 new keys (FONT_STYLE/STRETCH/OPTICAL_SIZING/SIZE_ADJUST, TEXT_TRANSFORM/WHITE_SPACE/INDENT/STROKE/EMPHASIS, TAB_SIZE, TEXT_DECORATION_COLOR, TEXT_ALIGN_LAST), 20 map rows (incl. 6 aliases) | G01/G02/G04/G05 and the CSS-alias spellings green |
| **P3** WP6 | `layout_extra.rs`, `value_ext_layout.rs`, `layout_ext_tests.rs` | value types **relocated to `zephyra-core/src/layout_extra.rs`** (public module), parser import switched to `zephyra_core::layout_extra::*`; 37 keys + 37 map rows; dispatch before core fallback; `ZIndex` getter + all 8 `SortKey.z` reads in `paint.rs` | G58 green (paint sort), G63 🟡 (data only, outset pixels pending); rest syntax-only |
| **P4** WP2 | `transform_values.rs`, `value_ext_transform.rs`, `transform_tests.rs` | types relocated to `zephyra-core/src/transform_values.rs`; dispatch before core fallback; 7 keys + 7 map rows; `Translate2D`/`Scale2D` expanded in the existing `translate_x/y`, `scale_x/y` getters | G14/G15 green (real pixels through existing split keys) |
| **P5** WP3 | `gradient.rs`, `value_ext_background.rs`, `background_tests.rs` | `gradient` module at crate root; 9 keys + 9 map rows (`background` itself already mapped); dispatch before core fallback | **all 🔴 syntax + value data only** |

### 8.2 Honest flag handling — no visual support claimed

The following are accepted by the parser, produce typed values, and are covered by tests,
but **no visual support is claimed**: pixels need renderer/shader/shaper/tree work that is
out of scope for this integration. Where a style getter exists it either degrades to a
no-op or is not consumed; it never silently produces a wrong image.

- 🔴 **Filters**: `brightness()`, `contrast()`, `saturate()`, `hue-rotate()`, `grayscale()`,
  `sepia()`, `invert()`, `opacity()` — deliberately **not accepted** (reported as errors)
  because core has no `ColorMatrix` filter variant. `isolation` likewise rejected.
- 🔴 **Backgrounds/gradients (all of G23–G32)**: `linear-gradient`, `radial-gradient`,
  `conic-gradient`, `repeating-*`, multi-layer `background`, `background-image: url(...)`,
  `background-position/size/repeat/clip/origin/attachment/blend-mode` — syntax + data only.
- 🔴 **Layout (G55–G66 except G58/G63)**: grid tracks/areas/auto-flow, `margin*`,
  per-side `padding-*`, `overflow-x/y`/`overflow-clip-margin`, `aspect-ratio`,
  `box-sizing`, `position: sticky`/`sticky-top`, `scroll-behavior`/`scroll-snap-*`/
  `scrollbar-width`, `object-fit`/`object-position`/`image-rendering`, `mask-*` and SVG
  `stroke-*`/`fill-*`/`fill-rule` — syntax + data only; layout/paint/input do not consume them.
- 🔴 **Transforms (G16–G22)**: `rotate`, `skew-x`, `skew-y`, `transform-origin`,
  composed `transform()` — exact data parsed (angles in radians), but `Quad` has no
  transform matrix/pivot, so nothing is drawn differently.
- 🟢 **Typography delivered in PLAN #4** (2026-11-28): `font-style` (G03),
  `text-transform` (G06), `text-stroke` (G09), `font-optical-sizing` and
  `font-size-adjust` (G13). Data flows compiler → `PropertyValue::custom` →
  `Node::text_style` → `TextStyle` → `TextStack` → quads; see §8.5.
  Gallery pixels: `frontend/formats/style.zstyle` P5 demo block (real MCP capture
  to be taken after the build freeze is released).
- 🔴 **Typography still pending**: `white-space`, `text-indent`, `text-emphasis`,
  `tab-size`, `text-decoration-color` — syntax + data only; layout/shaper work pending.
  `font-family`/`font-weight` (G01/G02) *are* live: the existing getters consume them.
- 🔴 **Pseudo-elements (G49)**: `::before`/`::after` stay hard errors (no synthetic nodes).
- 🟡 **Core/data, pixels pending**: `outline*` (values stored; outset paint path pending),
  `z-index` (live: `SortKey.z` is now read), `HOVERED`/`PRESSED` keys and state matching
  (live; per-frame writes belong to the host/input layer), `:checked` (folded onto the
  existing `SELECTED` bit), structural pseudo-classes (live via `TreeContext`),
  `text-shadow: @token` (live via theme resolution).
- 🟡 **At-rules (G52)**: `selector_ext::parse_at_rule_prelude` parses `@media` preludes,
  but the rule-level `@media`/`@layer`/`@keyframes` are still **rejected** by the
  existing gate — no environment query runtime exists yet.
- **Motion (G53/G54)**: the five `motion*` declarations are validated and stored as
  strings/ints; no driver consumes them yet. `@keyframes` stays rejected with the
  pointer to the quantized `.enter-N` model. `:is()`/`:where()` have a complete syntax
  AST in `selector_ext` but rule folding currently emits an explicit error rather than
  an incorrect approximation (G51's `:not(:state)` folds correctly).

### 8.3 Collisions / dedup decisions

- No duplicate property **key names or values** were found across the six manifests;
  every new `PropertyKey::name()` is unique.
- Aliases intentionally share one key (verified with `ptr::eq` in `props_map.rs` tests):
  `box-shadow → FILTER`; `font-variation-settings → TEXT_VARIATIONS`;
  `font-feature-settings → FONT_FEATURES`; `line-height/letter-spacing/word-spacing →`
  the existing `text-*` keys; `text-decoration-line → TEXT_DECORATION`.
- Parser claim precedence: **P0 filter (superset) → P2 typography (superset) →
  value_text → value_filter → P4 transform → P3 layout → P5 background → motion →
  value_core fallback**. Every extension returns `None` for foreign keys, so there is
  no double-claim. `TRANSLATE_X/Y` and `SCALE_X/Y` are deliberately *not* claimed.
- `background-color` was previously in the "must be unknown" test list; that entry was
  replaced with the misspelling `backgrund-color` now that P5 legitimately maps it.

### 8.4 Ownership after integration

Shared files remained integrator-owned; only the manifest-directed edits were made to
agent files (P3's import change, P0's `TextShadowToken` relocation, P4's type relocation
via a re-export so the agent file itself stayed untouched). New core modules:
`zephyra-core/src/layout_extra.rs`, `zephyra-core/src/transform_values.rs`.
All six agent test modules are wired and green; no renderer crate was modified.

### 8.5 PLAN #4 / #2 renderer wiring (2026-11-28)

Five 🟢 typography gaps now have pixels, all inside the renderer-owned files:

| Gap | Implementation | Evidence |
|---|---|---|
| G03 `font-style` | `zephyra-vector/src/text/fontset.rs` italic face detection (OS/2 `fsSelection` + name ID 2/4/6) and `select()` scoring; `synthetic_bold::{shear_contours, shear_sdf}` fallback; atlas `ITALIC_FLAG = 1<<30` | `tests/unit/text/italic_tests.rs` |
| G06 `text-transform` | `TextStack::shape_impl` transforms to `Cow<str>` **before** BiDi/line-break, grapheme-aligned, CJK no-op | `tests/unit/text/transform_tests.rs` |
| G09 `text-stroke` | `src/text/text_stroke.rs` ring SDF from the same outline; `STROKE_FLAG = 1<<29`; stroke quad emitted before body, mode 2, `GlyphQuad::color` | `tests/unit/text/stroke_tests.rs` |
| G13 `font-optical-sizing` | `effective_variations()` writes `opsz = effective_size()`; shared by measurement and painting (C3 path) | `tests/unit/text/optical_tests.rs` |
| G13 `font-size-adjust` | x-height ratio from `FontMetrics::x_height`; adjusted px stored in `ShapedText::px_size` so both passes agree | `tests/unit/text/optical_tests.rs` |

`@font-face` stays **out of scope** (needs an at-rule + host `GlyphSource` seam).

Also landed in the same files: #2.2 `LCD_MAX_PX = 48` — `effective_lcd()` forces
grayscale above 48px (48 inclusive, 49 off) in `stack.rs` quad emission; #2.3
`Text.LcdAuto` key — host writes it on DPI/display change, `Node::text_style`
fills RGB when `Text.Lcd` is not explicit. Vertical LCD remains out of scope.

**Gate status (after build release):** `cargo test -p zstyle-compile` 242/0,
`cargo test -p zephyra-core` green incl. `fingerprint_tracks_every_advanced_field`,
`cargo test -p zephyra-vector` 1316 passed / 1 ignored,
`cargo clippy -p zephyra-vector --all-targets -- -D warnings` green.

**Real MCP verification (window#6, `formats-gallery --route fmt_richtext_markdown`,
`screenshot(repaint=true)`):** `zephyra-gallery/docs/text-css/fmt_typography_verified.png`
(1400x800), header crop `fmt_header_verified-000.png`. Title shows the accent
stroke fringe (`Text.Stroke = <custom>` read back); subtitle is visibly slanted
(12.27% pixel delta vs the `font-style: normal` A/B crop, which is legible while
the pre-fix shear was mangled — the shear/ring code had treated the 4-byte
RGBA/alpha SDF buffer as 1 byte per pixel; fixed in `synthetic_bold::shear_sdf`
and `text_stroke::ring_sdf`); facts render uppercase from lowercase source;
status renders capitalized and enlarged (`Font.OpticalSizing = true`,
`Font.SizeAdjust = 0.75`, `Text.Transform = <custom>`, rect height 16→24px).
`text.fmt-btn-label` also carries capitalize, but the source labels are already
Title Case, so that particular rule has no pixel delta — the visible capitalize
evidence is the status line.
